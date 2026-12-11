//! Durable, content-addressed archive for explicit per-security market evidence.
//!
//! This store is intentionally separate from the frozen screening snapshot store:
//! a failed refresh remains an observation about access, not an empty price/split
//! history or a replacement for an earlier successful receipt.

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    error::{Error, Result},
    model::{MAX_PAYLOAD_BYTES, MAX_SNAPSHOT_PAYLOAD_BYTES, sha256},
    sources::{DurableRequestControl, MarketProvider},
};

const RESERVATION_SECONDS: i64 = 120;
static RESERVATION_NONCE: AtomicU64 = AtomicU64::new(0);
type RequestState = (Option<String>, i64, Option<String>, Option<String>);
type ReplayVerified = (StoredCapture, Vec<u8>, (usize, usize, usize));
type RosterDbRow = (
    i64,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketCapture {
    pub symbol: String,
    pub from_date: String,
    pub as_of: String,
    pub captured_at: String,
    pub providers: Vec<ProviderCapture>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderCapture {
    pub provider: String,
    pub state: ProviderState,
    pub detail: Option<String>,
    pub close_date_validation: CloseDateValidation,
    pub coverage: CoverageState,
    pub payloads: Vec<RawEvidence>,
    pub prices: Vec<PriceRow>,
    pub splits: Vec<SplitRow>,
    pub gaps: Vec<EvidenceGap>,
    pub conflicts: Vec<EvidenceConflict>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderState {
    Success,
    Unavailable,
    Throttled,
    NotConfigured,
    Skipped,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CloseDateValidation {
    Matched {
        requested_date: String,
        observed_date: String,
    },
    Unavailable {
        requested_date: String,
        reason: String,
    },
    NotRequested {
        reason: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CoverageState {
    Complete {
        from_date: String,
        through_date: String,
    },
    Partial {
        from_date: Option<String>,
        through_date: Option<String>,
        reason: String,
    },
    Unknown {
        reason: String,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawEvidence {
    pub source: String,
    pub retrieved_at: String,
    pub bytes: Vec<u8>,
}

impl RawEvidence {
    pub fn sha256(&self) -> String {
        sha256(&self.bytes)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PriceRow {
    pub date: String,
    pub request_symbol: String,
    pub response_symbol: Option<String>,
    pub currency: Option<String>,
    pub currency_basis: CurrencyBasis,
    pub exchange: Option<String>,
    pub basis: PriceBasis,
    pub adjustment_request: AdjustmentRequest,
    pub adjusted_close_basis: Option<PriceBasis>,
    pub volume_basis: PriceBasis,
    pub raw_usd_close_usable: bool,
    pub open: Option<Decimal>,
    pub high: Option<Decimal>,
    pub low: Option<Decimal>,
    pub close: Option<Decimal>,
    pub adjusted_close: Option<Decimal>,
    pub volume: Option<u64>,
    pub payload_sha256: String,
    pub location: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PriceBasis {
    Raw,
    SplitAdjusted,
    DividendAdjusted,
    TotalReturnAdjusted,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CurrencyBasis {
    ProviderReported,
    ExplicitUsMarketSuffix,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdjustmentRequest {
    RawRequested,
    RawProviderField,
    AdjustedRequested,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SplitRow {
    pub date: String,
    pub numerator: Decimal,
    pub denominator: Decimal,
    pub payload_sha256: String,
    pub event_location: String,
    pub numerator_location: String,
    pub denominator_location: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct EvidenceGap {
    pub code: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct EvidenceConflict {
    pub date: String,
    pub field: String,
    pub values: Vec<String>,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCapture {
    pub id: String,
    pub capture: MarketCapture,
    pub payload_hashes: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifyReport {
    pub id: String,
    pub provider_count: usize,
    pub payload_count: usize,
    pub price_row_count: usize,
    pub split_row_count: usize,
}

#[derive(Clone, Debug)]
pub struct RosterDefinition {
    pub from_date: String,
    pub as_of: String,
    pub captured_at: String,
    pub providers: Vec<String>,
    pub source: RawEvidence,
    /// Original ordered roster rows; duplicates remain distinct by ordinal.
    pub members: Vec<RosterMemberInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RosterMemberInput {
    pub symbol: String,
    pub name: Option<String>,
    pub classification: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RosterRowState {
    Pending,
    Captured,
    Excluded,
    Failed,
    Blocked,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RosterRow {
    pub ordinal: u32,
    pub symbol: String,
    pub name: Option<String>,
    pub classification: Option<String>,
    pub state: RosterRowState,
    pub receipt_id: Option<String>,
    pub reason: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RosterStatus {
    Incomplete,
    Complete,
    CompleteWithGaps,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredRoster {
    pub id: String,
    pub from_date: String,
    pub as_of: String,
    pub captured_at: String,
    pub source_hash: String,
    pub source: String,
    pub source_bytes: Vec<u8>,
    pub providers: Vec<String>,
    pub rows: Vec<RosterRow>,
    pub status: RosterStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RosterReport {
    pub id: String,
    pub status: RosterStatus,
    pub expected: usize,
    pub processed: usize,
    pub captured: usize,
    pub excluded: usize,
    pub failed: usize,
    pub blocked: usize,
    pub pending: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct RosterManifest {
    schema_version: u32,
    from_date: String,
    as_of: String,
    captured_at: String,
    providers: Vec<String>,
    source: PayloadManifest,
    members: Vec<RosterMemberInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaptureComparison {
    pub symbol: String,
    pub left_window: (String, String),
    pub right_window: (String, String),
    pub price_differences: Vec<PriceDifference>,
    pub split_differences: Vec<SplitDifference>,
    pub provider_state_differences: Vec<String>,
    pub provider_evidence_differences: Vec<String>,
    pub provider_payload_differences: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PriceDifference {
    pub provider: String,
    pub date: String,
    pub left: Option<PriceRow>,
    pub right: Option<PriceRow>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SplitDifference {
    pub provider: String,
    pub date: String,
    pub left: Option<SplitRow>,
    pub right: Option<SplitRow>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct PayloadManifest {
    hash: String,
    source: String,
    retrieved_at: String,
    bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ProviderManifest {
    provider: String,
    state: ProviderState,
    detail: Option<String>,
    close_date_validation: CloseDateValidation,
    coverage: CoverageState,
    payloads: Vec<PayloadManifest>,
    prices: Vec<PriceRow>,
    splits: Vec<SplitRow>,
    gaps: Vec<EvidenceGap>,
    conflicts: Vec<EvidenceConflict>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct CaptureManifest {
    schema_version: u32,
    symbol: String,
    from_date: String,
    as_of: String,
    captured_at: String,
    providers: Vec<ProviderManifest>,
}

pub struct MarketEvidenceStore {
    root: PathBuf,
    connection: Connection,
    active_reservations: BTreeMap<MarketProvider, String>,
    read_only: bool,
}

impl MarketEvidenceStore {
    /// Store at `<root>/market-evidence`; the main snapshot/index database is untouched.
    pub fn open(root: &Path) -> Result<Self> {
        let root = root.join("market-evidence");
        secure_dir(&root)?;
        secure_dir(&root.join("payloads"))?;
        let connection = Connection::open(root.join("index.sqlite3"))?;
        connection.busy_timeout(std::time::Duration::from_secs(10))?;
        connection.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA cache_size=-65536; PRAGMA temp_store=MEMORY; PRAGMA mmap_size=268435456;",
        )?;
        connection.execute_batch(
            "
             CREATE TABLE IF NOT EXISTS captures(
               id TEXT PRIMARY KEY,
               symbol TEXT NOT NULL,
               from_date TEXT NOT NULL,
               as_of TEXT NOT NULL,
               captured_at TEXT NOT NULL,
               manifest BLOB NOT NULL
             );
             CREATE TABLE IF NOT EXISTS capture_providers(
               capture_id TEXT NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
               provider TEXT NOT NULL,
               state TEXT NOT NULL,
               detail TEXT,
               close_validation_json TEXT NOT NULL,
               coverage_json TEXT NOT NULL,
               PRIMARY KEY(capture_id, provider)
             );
             CREATE TABLE IF NOT EXISTS capture_payloads(
               capture_id TEXT NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
               provider TEXT NOT NULL,
               ordinal INTEGER NOT NULL,
               hash TEXT NOT NULL,
               source TEXT NOT NULL,
               retrieved_at TEXT NOT NULL,
               byte_count INTEGER NOT NULL,
               PRIMARY KEY(capture_id, provider, ordinal)
             );
             CREATE TABLE IF NOT EXISTS prices(
               capture_id TEXT NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
               provider TEXT NOT NULL,
               date TEXT NOT NULL,
               row_json TEXT NOT NULL,
               PRIMARY KEY(capture_id, provider, date)
             );
             CREATE TABLE IF NOT EXISTS splits(
               capture_id TEXT NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
               provider TEXT NOT NULL,
               date TEXT NOT NULL,
               row_json TEXT NOT NULL,
               PRIMARY KEY(capture_id, provider, date)
             );
             CREATE TABLE IF NOT EXISTS evidence_gaps(
               capture_id TEXT NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
               provider TEXT NOT NULL,
               code TEXT NOT NULL,
               detail TEXT NOT NULL,
               PRIMARY KEY(capture_id, provider, code, detail)
             );
             CREATE TABLE IF NOT EXISTS evidence_conflicts(
               capture_id TEXT NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
               provider TEXT NOT NULL,
               date TEXT NOT NULL,
               field TEXT NOT NULL,
               row_json TEXT NOT NULL,
               PRIMARY KEY(capture_id, provider, date, field)
             );
             CREATE TABLE IF NOT EXISTS rosters(
               id TEXT PRIMARY KEY,
               from_date TEXT NOT NULL,
               as_of TEXT NOT NULL,
               captured_at TEXT NOT NULL,
               source_hash TEXT NOT NULL,
               source TEXT NOT NULL,
               expected_rows INTEGER NOT NULL,
               status TEXT NOT NULL,
               manifest BLOB NOT NULL
             );
             CREATE TABLE IF NOT EXISTS roster_rows(
               roster_id TEXT NOT NULL REFERENCES rosters(id) ON DELETE CASCADE,
               ordinal INTEGER NOT NULL,
               symbol TEXT NOT NULL,
               name TEXT,
               classification TEXT,
               state TEXT NOT NULL,
               receipt_id TEXT,
               reason TEXT,
               updated_at TEXT,
               PRIMARY KEY(roster_id, ordinal)
             );
             CREATE TABLE IF NOT EXISTS roster_history(
               roster_id TEXT NOT NULL REFERENCES rosters(id) ON DELETE CASCADE,
               ordinal INTEGER NOT NULL,
               sequence INTEGER NOT NULL,
               previous_state TEXT NOT NULL,
               new_state TEXT NOT NULL,
               receipt_id TEXT,
               reason TEXT,
               updated_at TEXT NOT NULL,
               PRIMARY KEY(roster_id, ordinal, sequence)
             );
             CREATE TABLE IF NOT EXISTS request_control(
               provider TEXT PRIMARY KEY,
               cooldown_until TEXT,
               cooldown_indefinite INTEGER NOT NULL DEFAULT 0,
               reservation_until TEXT,
               reservation_token TEXT,
               next_allowed_at TEXT
             );
             CREATE TABLE IF NOT EXISTS request_waiters(
               provider TEXT NOT NULL,
               ticket INTEGER NOT NULL,
               expires_at TEXT NOT NULL,
               PRIMARY KEY(provider, ticket)
             );
             CREATE INDEX IF NOT EXISTS idx_captures_symbol_asof ON captures(symbol, as_of);
             CREATE INDEX IF NOT EXISTS idx_roster_rows_state ON roster_rows(roster_id, state);",
        )?;
        secure_file(&root.join("index.sqlite3"))?;
        Ok(Self {
            root,
            connection,
            active_reservations: BTreeMap::new(),
            read_only: false,
        })
    }

    /// Opens an existing archive without creating files or requiring write access.
    pub fn open_read_only(root: &Path) -> Result<Self> {
        let root = root.join("market-evidence");
        let database = root.join("index.sqlite3");
        if !database.is_file() {
            return Err(Error::NotFound("market evidence archive".into()));
        }
        // Writable managed stores use normal SQLite readonly mode so a reader
        // opened before a writer still sees committed WAL frames. Immutable
        // mode is reserved for explicitly read-only cold backup directories.
        let wal = sidecar_path(&database, "-wal");
        let shm = sidecar_path(&database, "-shm");
        let cold_backup = fs::metadata(&root)?.permissions().readonly();
        let connection = if cold_backup && !wal.exists() && !shm.exists() {
            let uri = format!("file:{}?immutable=1", sqlite_uri_path(&database)?);
            Connection::open_with_flags(
                uri,
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?
        } else {
            Connection::open_with_flags(
                &database,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?
        };
        connection.busy_timeout(std::time::Duration::from_secs(10))?;
        connection.execute_batch("PRAGMA query_only=ON; PRAGMA foreign_keys=ON;")?;
        Ok(Self {
            root,
            connection,
            active_reservations: BTreeMap::new(),
            read_only: true,
        })
    }

    fn require_writable(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::Invalid(
                "market evidence archive is read-only".into(),
            ));
        }
        Ok(())
    }

    /// Atomically stores immutable raw objects and a deterministic receipt manifest.
    pub fn archive_capture(&mut self, capture: &MarketCapture) -> Result<String> {
        self.require_writable()?;
        let manifest = make_manifest(capture)?;
        let manifest_bytes = serde_json::to_vec(&manifest)?;
        let id = sha256(&manifest_bytes);
        let payloads_dir = self.root.join("payloads");
        for provider_capture in &capture.providers {
            for payload in &provider_capture.payloads {
                let hash = sha256(&payload.bytes);
                write_object(&payloads_dir, &hash, &payload.bytes)?;
            }
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = transaction
            .query_row("SELECT manifest FROM captures WHERE id=?1", [&id], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .optional()?;
        if let Some(existing) = existing {
            if existing != manifest_bytes {
                return Err(Error::Integrity(
                    "receipt ID collision or manifest mutation".into(),
                ));
            }
            transaction.commit()?;
            self.verify(&id)?;
            return Ok(id);
        }

        transaction.execute(
            "INSERT INTO captures(id,symbol,from_date,as_of,captured_at,manifest) VALUES(?1,?2,?3,?4,?5,?6)",
            params![id,manifest.symbol,manifest.from_date,manifest.as_of,manifest.captured_at,manifest_bytes],
        )?;
        {
            let mut stmt_provider = transaction.prepare(
                "INSERT INTO capture_providers(capture_id,provider,state,detail,close_validation_json,coverage_json) VALUES(?1,?2,?3,?4,?5,?6)",
            )?;
            let mut stmt_payload = transaction.prepare(
                "INSERT INTO capture_payloads(capture_id,provider,ordinal,hash,source,retrieved_at,byte_count) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            )?;
            let mut stmt_price = transaction.prepare(
                "INSERT INTO prices(capture_id,provider,date,row_json) VALUES(?1,?2,?3,?4)",
            )?;
            let mut stmt_split = transaction.prepare(
                "INSERT INTO splits(capture_id,provider,date,row_json) VALUES(?1,?2,?3,?4)",
            )?;
            let mut stmt_gap = transaction.prepare(
                "INSERT INTO evidence_gaps(capture_id,provider,code,detail) VALUES(?1,?2,?3,?4)",
            )?;
            let mut stmt_conflict = transaction.prepare(
                "INSERT INTO evidence_conflicts(capture_id,provider,date,field,row_json) VALUES(?1,?2,?3,?4,?5)",
            )?;
            for provider in &manifest.providers {
                stmt_provider.execute(params![
                    id,
                    provider.provider,
                    state_id(&provider.state),
                    provider.detail,
                    serde_json::to_string(&provider.close_date_validation)?,
                    serde_json::to_string(&provider.coverage)?
                ])?;
                for (ordinal, payload) in provider.payloads.iter().enumerate() {
                    let ordinal = i64::try_from(ordinal)
                        .map_err(|_| Error::Limit("payload ordinal".into()))?;
                    let bytes = i64::try_from(payload.bytes)
                        .map_err(|_| Error::Limit("payload bytes".into()))?;
                    stmt_payload.execute(params![
                        id,
                        provider.provider,
                        ordinal,
                        payload.hash,
                        payload.source,
                        payload.retrieved_at,
                        bytes
                    ])?;
                }
                for row in &provider.prices {
                    stmt_price.execute(params![
                        id,
                        provider.provider,
                        row.date,
                        serde_json::to_string(row)?
                    ])?;
                }
                for row in &provider.splits {
                    stmt_split.execute(params![
                        id,
                        provider.provider,
                        row.date,
                        serde_json::to_string(row)?
                    ])?;
                }
                for gap in &provider.gaps {
                    stmt_gap.execute(params![id, provider.provider, gap.code, gap.detail])?;
                }
                for conflict in &provider.conflicts {
                    stmt_conflict.execute(params![
                        id,
                        provider.provider,
                        conflict.date,
                        conflict.field,
                        serde_json::to_string(conflict)?
                    ])?;
                }
            }
        }
        transaction.commit()?;
        Ok(id)
    }

    /// Begins a resumable roster journal. Source bytes and ordered rows are immutable;
    /// member state is advanced only through `record_roster_row`.
    pub fn begin_roster(&mut self, definition: &RosterDefinition) -> Result<String> {
        self.require_writable()?;
        validate_date(&definition.from_date)?;
        validate_date(&definition.as_of)?;
        if definition.from_date > definition.as_of {
            return Err(Error::Invalid("roster request starts after as-of".into()));
        }
        parse_utc(&definition.captured_at)?;
        if definition.members.is_empty() {
            return Err(Error::Invalid("roster has no members".into()));
        }
        let mut providers = definition.providers.clone();
        providers.sort();
        providers.dedup();
        if providers.is_empty() || providers.len() != definition.providers.len() {
            return Err(Error::Invalid(
                "roster providers must be nonempty and unique".into(),
            ));
        }
        if providers.iter().any(|provider| provider.trim().is_empty()) {
            return Err(Error::Invalid("roster provider ID is empty".into()));
        }
        parse_utc(&definition.source.retrieved_at)?;
        if definition.source.source.trim().is_empty()
            || u64::try_from(definition.source.bytes.len())
                .ok()
                .is_none_or(|bytes| bytes > MAX_PAYLOAD_BYTES)
        {
            return Err(Error::Limit(
                "invalid or oversized roster raw source".into(),
            ));
        }
        let source = PayloadManifest {
            hash: sha256(&definition.source.bytes),
            source: definition.source.source.clone(),
            retrieved_at: definition.source.retrieved_at.clone(),
            bytes: u64::try_from(definition.source.bytes.len())
                .map_err(|_| Error::Limit("roster source length".into()))?,
        };
        let manifest = RosterManifest {
            schema_version: 1,
            from_date: definition.from_date.clone(),
            as_of: definition.as_of.clone(),
            captured_at: definition.captured_at.clone(),
            providers,
            source,
            members: definition.members.clone(),
        };
        let bytes = serde_json::to_vec(&manifest)?;
        let id = sha256(&bytes);
        write_object(
            &self.root.join("payloads"),
            &manifest.source.hash,
            &definition.source.bytes,
        )?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<Vec<u8>> = transaction
            .query_row("SELECT manifest FROM rosters WHERE id=?1", [&id], |row| {
                row.get(0)
            })
            .optional()?;
        if let Some(existing) = existing {
            if existing != bytes {
                return Err(Error::Integrity(
                    "roster ID collision or manifest mutation".into(),
                ));
            }
            transaction.commit()?;
            self.verify_roster(&id)?;
            return Ok(id);
        }
        let count = i64::try_from(manifest.members.len())
            .map_err(|_| Error::Limit("roster rows".into()))?;
        transaction.execute(
            "INSERT INTO rosters(id,from_date,as_of,captured_at,source_hash,source,expected_rows,status,manifest) VALUES(?1,?2,?3,?4,?5,?6,?7,'incomplete',?8)",
            params![id,manifest.from_date,manifest.as_of,manifest.captured_at,manifest.source.hash,manifest.source.source,count,bytes],
        )?;
        {
            let mut stmt_row = transaction.prepare(
                "INSERT INTO roster_rows(roster_id,ordinal,symbol,name,classification,state) VALUES(?1,?2,?3,?4,?5,'pending')",
            )?;
            for (ordinal, member) in manifest.members.iter().enumerate() {
                let ordinal =
                    i64::try_from(ordinal).map_err(|_| Error::Limit("roster ordinal".into()))?;
                stmt_row.execute(params![
                    id,
                    ordinal,
                    member.symbol,
                    member.name,
                    member.classification
                ])?;
            }
        }
        transaction.commit()?;
        Ok(id)
    }

    /// Returns the fully verified source roster and current row states for resume.
    pub fn roster(&self, id: &str) -> Result<StoredRoster> {
        self.verify_roster(id)?;
        let bytes: Vec<u8> =
            self.connection
                .query_row("SELECT manifest FROM rosters WHERE id=?1", [id], |row| {
                    row.get(0)
                })?;
        let manifest: RosterManifest = serde_json::from_slice(&bytes)?;
        let source_bytes = read_regular_object(
            &object_path(&self.root.join("payloads"), &manifest.source.hash)?,
            MAX_PAYLOAD_BYTES,
        )?;
        let mut statement=self.connection.prepare("SELECT ordinal,symbol,name,classification,state,receipt_id,reason,updated_at FROM roster_rows WHERE roster_id=?1 ORDER BY ordinal")?;
        let rows = statement
            .query_map([id], |row| {
                let ordinal: i64 = row.get(0)?;
                Ok((
                    ordinal,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let rows = rows
            .into_iter()
            .map(
                |(ordinal, symbol, name, classification, state, receipt_id, reason, updated_at)| {
                    Ok(RosterRow {
                        ordinal: u32::try_from(ordinal)
                            .map_err(|_| Error::Integrity("negative roster ordinal".into()))?,
                        symbol,
                        name,
                        classification,
                        state: parse_roster_row_state(&state)?,
                        receipt_id,
                        reason,
                        updated_at,
                    })
                },
            )
            .collect::<Result<Vec<_>>>()?;
        let report = self.roster_report_for_manifest(id, &manifest)?;
        Ok(StoredRoster {
            id: id.to_owned(),
            from_date: manifest.from_date,
            as_of: manifest.as_of,
            captured_at: manifest.captured_at,
            source_hash: manifest.source.hash,
            source: manifest.source.source,
            source_bytes,
            providers: manifest.providers,
            rows,
            status: report.status,
        })
    }

    pub fn roster_report(&self, id: &str) -> Result<RosterReport> {
        let bytes: Vec<u8> = self
            .connection
            .query_row("SELECT manifest FROM rosters WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("market roster {id}")))?;
        if sha256(&bytes) != id {
            return Err(Error::Integrity("roster manifest hash mismatch".into()));
        }
        let manifest: RosterManifest = serde_json::from_slice(&bytes)?;
        self.roster_report_for_manifest(id, &manifest)
    }

    fn roster_report_for_manifest(
        &self,
        id: &str,
        manifest: &RosterManifest,
    ) -> Result<RosterReport> {
        let mut statement=self.connection.prepare("SELECT ordinal,symbol,name,classification,state,receipt_id,reason,updated_at FROM roster_rows WHERE roster_id=?1 ORDER BY ordinal")?;
        let rows = statement
            .query_map([id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let expected = i64::try_from(manifest.members.len())
            .map_err(|_| Error::Limit("roster member count".into()))?;
        let actual: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM roster_rows WHERE roster_id=?1",
            [id],
            |row| row.get(0),
        )?;
        if actual != expected {
            return Err(Error::Integrity(
                "roster row count differs from expected count".into(),
            ));
        }
        let status = calculate_roster_status_from_rows(&rows)?;
        Ok(RosterReport {
            id: id.to_owned(),
            status,
            expected: rows.len(),
            processed: rows.iter().filter(|r| r.4 != "pending").count(),
            captured: rows.iter().filter(|r| r.4 == "captured").count(),
            excluded: rows.iter().filter(|r| r.4 == "excluded").count(),
            failed: rows.iter().filter(|r| r.4 == "failed").count(),
            blocked: rows.iter().filter(|r| r.4 == "blocked").count(),
            pending: rows.iter().filter(|r| r.4 == "pending").count(),
        })
    }

    /// Advances one ordered roster row. Failed/blocked rows may be retried; a
    /// successfully captured or explicitly excluded row is immutable.
    pub fn record_roster_row(
        &mut self,
        id: &str,
        ordinal: u32,
        state: RosterRowState,
        receipt_id: Option<&str>,
        reason: Option<&str>,
        updated_at: &str,
    ) -> Result<()> {
        self.require_writable()?;
        parse_utc(updated_at)?;
        if state == RosterRowState::Pending {
            return Err(Error::Invalid(
                "cannot record Pending as a row result".into(),
            ));
        }
        if state == RosterRowState::Captured && receipt_id.is_none() {
            return Err(Error::Invalid(
                "Captured roster row needs receipt ID".into(),
            ));
        }
        if state == RosterRowState::Excluded && receipt_id.is_some() {
            return Err(Error::Invalid(
                "excluded roster rows cannot reference a receipt".into(),
            ));
        }
        if matches!(
            state,
            RosterRowState::Excluded | RosterRowState::Failed | RosterRowState::Blocked
        ) && reason.is_none_or(str::is_empty)
        {
            return Err(Error::Invalid(
                "excluded/failed/blocked roster rows need a reason".into(),
            ));
        }
        let manifest_bytes: Vec<u8> = self
            .connection
            .query_row("SELECT manifest FROM rosters WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("market roster {id}")))?;
        if sha256(&manifest_bytes) != id {
            return Err(Error::Integrity("roster manifest hash mismatch".into()));
        }
        let manifest: RosterManifest = serde_json::from_slice(&manifest_bytes)?;
        let index =
            usize::try_from(ordinal).map_err(|_| Error::Invalid("roster ordinal".into()))?;
        let member = manifest
            .members
            .get(index)
            .ok_or_else(|| Error::NotFound(format!("roster row {ordinal}")))?;
        if let Some(receipt_id) = receipt_id {
            let child = self.read_manifest(receipt_id)?;
            let expected_symbol = member.symbol.trim().to_ascii_uppercase();
            let child_providers: Vec<String> = child
                .providers
                .iter()
                .map(|provider| provider.provider.clone())
                .collect();
            let child_capture_at = parse_utc(&child.captured_at)?;
            if child.symbol != expected_symbol
                || child.from_date != manifest.from_date
                || child.as_of != manifest.as_of
                || child_providers != manifest.providers
                || child_capture_at != parse_utc(&manifest.captured_at)?
                || parse_utc(updated_at)? < child_capture_at
            {
                return Err(Error::Integrity(
                    "roster receipt symbol/window/time/provider policy does not match row".into(),
                ));
            }
            let has_success = child
                .providers
                .iter()
                .any(|provider| provider.state == ProviderState::Success);
            if state == RosterRowState::Captured && !has_success {
                return Err(Error::Integrity(
                    "captured roster row has no successful provider response".into(),
                ));
            }
            if matches!(state, RosterRowState::Failed | RosterRowState::Blocked) && has_success {
                return Err(Error::Integrity(
                    "failed/blocked roster row has a successful provider response".into(),
                ));
            }
            self.verify(receipt_id)?;
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<(String, Option<String>, Option<String>)> = transaction
            .query_row(
                "SELECT state,receipt_id,reason FROM roster_rows WHERE roster_id=?1 AND ordinal=?2",
                params![id, i64::from(ordinal)],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((previous_state, previous_receipt, previous_reason)) = previous else {
            return Err(Error::NotFound(format!("roster row {ordinal}")));
        };
        let state_id = roster_row_state_id(&state);
        if previous_state == state_id
            && previous_receipt.as_deref() == receipt_id
            && previous_reason.as_deref() == reason
        {
            transaction.commit()?;
            return Ok(());
        }
        if previous_state == "captured" || previous_state == "excluded" {
            return Err(Error::Integrity(
                "terminal roster row cannot be replaced".into(),
            ));
        }
        let seq:i64=transaction.query_row("SELECT COALESCE(MAX(sequence),0)+1 FROM roster_history WHERE roster_id=?1 AND ordinal=?2",params![id,i64::from(ordinal)],|row|row.get(0))?;
        transaction.execute("INSERT INTO roster_history(roster_id,ordinal,sequence,previous_state,new_state,receipt_id,reason,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![id,i64::from(ordinal),seq,previous_state,state_id,receipt_id,reason,updated_at])?;
        transaction.execute("UPDATE roster_rows SET state=?3,receipt_id=?4,reason=?5,updated_at=?6 WHERE roster_id=?1 AND ordinal=?2",params![id,i64::from(ordinal),state_id,receipt_id,reason,updated_at])?;
        let status = calculate_roster_status(&transaction, id)?;
        transaction.execute(
            "UPDATE rosters SET status=?2 WHERE id=?1",
            params![id, roster_status_id(&status)],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Recomputes, but never fabricates, row outcomes. Pending rows leave the roster incomplete.
    pub fn finalize_roster(&mut self, id: &str) -> Result<RosterStatus> {
        self.require_writable()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status = calculate_roster_status(&transaction, id)?;
        transaction.execute(
            "UPDATE rosters SET status=?2 WHERE id=?1",
            params![id, roster_status_id(&status)],
        )?;
        transaction.commit()?;
        self.verify_roster(id)?;
        Ok(status)
    }

    pub fn verify_roster(&self, id: &str) -> Result<RosterReport> {
        let bytes: Vec<u8> = self
            .connection
            .query_row("SELECT manifest FROM rosters WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("market roster {id}")))?;
        if sha256(&bytes) != id {
            return Err(Error::Integrity("roster manifest hash mismatch".into()));
        }
        let manifest: RosterManifest = serde_json::from_slice(&bytes)?;
        let header: (String,String,String,String,String,i64,String)=self.connection.query_row("SELECT from_date,as_of,captured_at,source_hash,source,expected_rows,status FROM rosters WHERE id=?1",[id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?)))?;
        let expected_count = i64::try_from(manifest.members.len())
            .map_err(|_| Error::Limit("roster member count".into()))?;
        if header.0 != manifest.from_date
            || header.1 != manifest.as_of
            || header.2 != manifest.captured_at
            || header.3 != manifest.source.hash
            || header.4 != manifest.source.source
            || header.5 != expected_count
        {
            return Err(Error::Integrity(
                "roster index header differs from manifest".into(),
            ));
        }
        let source = read_regular_object(
            &object_path(&self.root.join("payloads"), &manifest.source.hash)?,
            MAX_PAYLOAD_BYTES,
        )?;
        if sha256(&source) != manifest.source.hash
            || u64::try_from(source.len()).ok() != Some(manifest.source.bytes)
        {
            return Err(Error::Integrity(
                "roster source object hash/length mismatch".into(),
            ));
        }
        let mut statement=self.connection.prepare("SELECT ordinal,symbol,name,classification,state,receipt_id,reason,updated_at FROM roster_rows WHERE roster_id=?1 ORDER BY ordinal")?;
        let actual = statement
            .query_map([id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if actual.len() != manifest.members.len() {
            return Err(Error::Integrity(
                "roster row count differs from expected count".into(),
            ));
        }
        type HistoryEntry = (i64, String, String, Option<String>, Option<String>, String);
        let mut history_by_ordinal: HashMap<i64, Vec<HistoryEntry>> = HashMap::new();
        {
            let mut history_stmt = self.connection.prepare(
                "SELECT ordinal,sequence,previous_state,new_state,receipt_id,reason,updated_at FROM roster_history WHERE roster_id=?1 ORDER BY ordinal, sequence",
            )?;
            let history_rows = history_stmt.query_map([id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    (
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, String>(6)?,
                    ),
                ))
            })?;
            for entry in history_rows {
                let (ordinal, item) = entry?;
                history_by_ordinal.entry(ordinal).or_default().push(item);
            }
        }
        let mut verified_receipts: HashSet<String> = HashSet::new();
        for (i, (ordinal, symbol, name, classification, state, receipt, reason, updated)) in
            actual.iter().enumerate()
        {
            let member = manifest
                .members
                .get(i)
                .ok_or_else(|| Error::Integrity("roster manifest member absent".into()))?;
            if *ordinal != i64::try_from(i).map_err(|_| Error::Limit("roster ordinal".into()))?
                || symbol != &member.symbol
                || name != &member.name
                || classification != &member.classification
            {
                return Err(Error::Integrity(format!(
                    "roster row identity mismatch at {i}"
                )));
            }
            let state_enum = parse_roster_row_state(state)?;
            if state_enum == RosterRowState::Pending
                && (receipt.is_some() || reason.is_some() || updated.is_some())
            {
                return Err(Error::Integrity("pending row has result metadata".into()));
            }
            if matches!(
                state_enum,
                RosterRowState::Excluded | RosterRowState::Failed | RosterRowState::Blocked
            ) && reason.as_deref().is_none_or(str::is_empty)
            {
                return Err(Error::Integrity("roster gap row lacks reason".into()));
            }
            if state_enum != RosterRowState::Pending && updated.as_deref().is_none_or(str::is_empty)
            {
                return Err(Error::Integrity(
                    "completed roster row lacks timestamp".into(),
                ));
            }
            if state_enum == RosterRowState::Captured && receipt.is_none() {
                return Err(Error::Integrity("captured row has no receipt".into()));
            }
            if state_enum == RosterRowState::Excluded && receipt.is_some() {
                return Err(Error::Integrity("excluded row has a receipt".into()));
            }
            if let Some(child) = receipt.as_deref() {
                let child_manifest = self.read_manifest(child)?;
                let child_providers: Vec<String> = child_manifest
                    .providers
                    .iter()
                    .map(|provider| provider.provider.clone())
                    .collect();
                if child_manifest.symbol != member.symbol.trim().to_ascii_uppercase()
                    || child_manifest.from_date != manifest.from_date
                    || child_manifest.as_of != manifest.as_of
                    || child_providers != manifest.providers
                    || parse_utc(&child_manifest.captured_at)? != parse_utc(&manifest.captured_at)?
                    || updated.as_deref().is_none_or(str::is_empty)
                    || parse_utc(updated.as_deref().unwrap_or_default())?
                        < parse_utc(&child_manifest.captured_at)?
                {
                    return Err(Error::Integrity(
                        "roster row receipt identity/window/time/provider policy mismatch".into(),
                    ));
                }
                let has_success = child_manifest
                    .providers
                    .iter()
                    .any(|provider| provider.state == ProviderState::Success);
                if state_enum == RosterRowState::Captured && !has_success {
                    return Err(Error::Integrity(
                        "captured row has no successful provider response".into(),
                    ));
                }
                if matches!(state_enum, RosterRowState::Failed | RosterRowState::Blocked)
                    && has_success
                {
                    return Err(Error::Integrity(
                        "failed/blocked row has a successful provider response".into(),
                    ));
                }
                if verified_receipts.insert(child.to_owned()) {
                    self.verify(child)?;
                }
            }
            if let Some(updated) = updated {
                parse_utc(updated)?;
            }
            let history = history_by_ordinal
                .get(ordinal)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut expected_state = "pending".to_owned();
            for (index, (sequence, previous, new, _, _, history_time)) in history.iter().enumerate()
            {
                let expected_sequence = i64::try_from(index)
                    .map_err(|_| Error::Limit("roster history sequence".into()))?
                    .checked_add(1)
                    .ok_or_else(|| Error::Limit("roster history sequence".into()))?;
                if *sequence != expected_sequence || previous != &expected_state {
                    return Err(Error::Integrity(
                        "roster transition history is not contiguous".into(),
                    ));
                }
                parse_roster_row_state(new)?;
                parse_utc(history_time)?;
                expected_state = new.clone();
            }
            if expected_state != *state || ((state == "pending") != history.is_empty()) {
                return Err(Error::Integrity(
                    "roster current row state differs from transition history".into(),
                ));
            }
            if let Some((_, _, last_state, last_receipt, last_reason, last_updated)) =
                history.last()
                && (last_state != state
                    || last_receipt != receipt
                    || last_reason != reason
                    || Some(last_updated) != updated.as_ref())
            {
                return Err(Error::Integrity(
                    "roster latest transition differs from row state".into(),
                ));
            }
        }
        let status = calculate_roster_status_from_rows(&actual)?;
        if header.6 != roster_status_id(&status) {
            return Err(Error::Integrity(
                "roster status differs from row accounting".into(),
            ));
        }
        let processed = actual.iter().filter(|r| r.4 != "pending").count();
        Ok(RosterReport {
            id: id.to_owned(),
            status,
            expected: actual.len(),
            processed,
            captured: actual.iter().filter(|r| r.4 == "captured").count(),
            excluded: actual.iter().filter(|r| r.4 == "excluded").count(),
            failed: actual.iter().filter(|r| r.4 == "failed").count(),
            blocked: actual.iter().filter(|r| r.4 == "blocked").count(),
            pending: actual.iter().filter(|r| r.4 == "pending").count(),
        })
    }

    fn replay_verified(&self, id: &str) -> Result<ReplayVerified> {
        let manifest_bytes = self.manifest_bytes(id)?;
        if sha256(&manifest_bytes) != id {
            return Err(Error::Integrity("receipt manifest hash mismatch".into()));
        }
        let manifest: CaptureManifest = serde_json::from_slice(&manifest_bytes)?;
        let counts = self.verify_index_rows(id, &manifest)?;
        let indexed_identity: (String, String, String, String) = self.connection.query_row(
            "SELECT symbol,from_date,as_of,captured_at FROM captures WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        if indexed_identity
            != (
                manifest.symbol.clone(),
                manifest.from_date.clone(),
                manifest.as_of.clone(),
                manifest.captured_at.clone(),
            )
        {
            return Err(Error::Integrity(
                "capture identity index differs from manifest".into(),
            ));
        }
        let mut capture = MarketCapture {
            symbol: manifest.symbol.clone(),
            from_date: manifest.from_date.clone(),
            as_of: manifest.as_of.clone(),
            captured_at: manifest.captured_at.clone(),
            providers: Vec::new(),
        };
        let payloads_dir = self.root.join("payloads");
        let mut all_hashes = BTreeMap::new();
        for provider in manifest.providers {
            let mut payloads = Vec::new();
            let mut hashes = Vec::new();
            for payload in provider.payloads {
                let bytes = read_regular_object(
                    &object_path(&payloads_dir, &payload.hash)?,
                    MAX_PAYLOAD_BYTES,
                )?;
                if sha256(&bytes) != payload.hash
                    || u64::try_from(bytes.len()).ok() != Some(payload.bytes)
                {
                    return Err(Error::Integrity(format!(
                        "raw object hash/size mismatch: {}",
                        payload.hash
                    )));
                }
                hashes.push(payload.hash.clone());
                payloads.push(RawEvidence {
                    source: payload.source,
                    retrieved_at: payload.retrieved_at,
                    bytes,
                });
            }
            all_hashes.insert(provider.provider.clone(), hashes);
            capture.providers.push(ProviderCapture {
                provider: provider.provider,
                state: provider.state,
                detail: provider.detail,
                close_date_validation: provider.close_date_validation,
                coverage: provider.coverage,
                payloads,
                prices: provider.prices,
                splits: provider.splits,
                gaps: provider.gaps,
                conflicts: provider.conflicts,
            });
        }
        Ok((
            StoredCapture {
                id: id.to_owned(),
                capture,
                payload_hashes: all_hashes,
            },
            manifest_bytes,
            counts,
        ))
    }

    pub fn replay(&self, id: &str) -> Result<StoredCapture> {
        let (stored, _, _) = self.replay_verified(id)?;
        Ok(stored)
    }

    pub fn verify(&self, id: &str) -> Result<VerifyReport> {
        let (stored, _, counts) = self.replay_verified(id)?;
        let provider_count = stored.capture.providers.len();
        Ok(VerifyReport {
            id: id.to_owned(),
            provider_count,
            payload_count: counts.0,
            price_row_count: counts.1,
            split_row_count: counts.2,
        })
    }

    pub fn export_by_id(&self, id: &str, destination: &Path) -> Result<()> {
        let (stored, manifest, _) = self.replay_verified(id)?;
        secure_dir(destination)?;
        let export_payloads = destination.join("payloads");
        secure_dir(&export_payloads)?;
        write_private_file(&destination.join("manifest.json"), &manifest)?;
        sync_dir(destination)?;
        for provider in &stored.capture.providers {
            let hashes = stored
                .payload_hashes
                .get(&provider.provider)
                .ok_or_else(|| Error::Integrity("missing verified payload hashes".into()))?;
            for (hash, payload) in hashes.iter().zip(&provider.payloads) {
                write_object(&export_payloads, hash, &payload.bytes)?;
            }
        }
        Ok(())
    }

    pub fn compare(&self, left_id: &str, right_id: &str) -> Result<CaptureComparison> {
        let left = self.replay(left_id)?.capture;
        let right = self.replay(right_id)?.capture;
        if left.symbol != right.symbol {
            return Err(Error::Invalid("cannot compare different symbols".into()));
        }
        let mut left_prices = BTreeMap::new();
        let mut right_prices = BTreeMap::new();
        let mut left_splits = BTreeMap::new();
        let mut right_splits = BTreeMap::new();
        index_capture(&left, &mut left_prices, &mut left_splits);
        index_capture(&right, &mut right_prices, &mut right_splits);
        let price_keys = union_keys(&left_prices, &right_prices);
        let split_keys = union_keys(&left_splits, &right_splits);
        let mut price_differences = Vec::new();
        let mut price_provenance_differences = Vec::new();
        for (provider, date) in price_keys {
            let a = left_prices.get(&(provider.clone(), date.clone())).cloned();
            let b = right_prices.get(&(provider.clone(), date.clone())).cloned();
            if !same_price_values(a.as_ref(), b.as_ref()) {
                price_differences.push(PriceDifference {
                    provider,
                    date,
                    left: a,
                    right: b,
                });
            } else if !same_price_provenance(a.as_ref(), b.as_ref()) {
                price_provenance_differences.push(format!("{provider} {date}: price source pointer/hash changed; normalized price fields did not"));
            }
        }
        let mut split_differences = Vec::new();
        let mut split_provenance_differences = Vec::new();
        for (provider, date) in split_keys {
            let a = left_splits.get(&(provider.clone(), date.clone())).cloned();
            let b = right_splits.get(&(provider.clone(), date.clone())).cloned();
            if !same_split_values(a.as_ref(), b.as_ref()) {
                split_differences.push(SplitDifference {
                    provider,
                    date,
                    left: a,
                    right: b,
                });
            } else if !same_split_provenance(a.as_ref(), b.as_ref()) {
                split_provenance_differences.push(format!(
                    "{provider} {date}: split source pointer/hash changed; ratio did not"
                ));
            }
        }
        let left_providers: BTreeMap<String, &ProviderCapture> = left
            .providers
            .iter()
            .map(|p| (p.provider.clone(), p))
            .collect();
        let right_providers: BTreeMap<String, &ProviderCapture> = right
            .providers
            .iter()
            .map(|p| (p.provider.clone(), p))
            .collect();
        let provider_union: BTreeSet<String> = left_providers
            .keys()
            .chain(right_providers.keys())
            .cloned()
            .collect();
        let provider_state_differences = provider_union
            .iter()
            .filter_map(|provider| {
                let a = left_providers.get(provider).map(|p| &p.state);
                let b = right_providers.get(provider).map(|p| &p.state);
                (a != b).then(|| format!("{provider}: left={a:?}, right={b:?}"))
            })
            .collect();
        let mut provider_evidence_differences:Vec<String>=provider_union.iter().filter_map(|provider|{
            let a=left_providers.get(provider).map(|p|(&p.detail,&p.close_date_validation,&p.coverage,&p.gaps,&p.conflicts));
            let b=right_providers.get(provider).map(|p|(&p.detail,&p.close_date_validation,&p.coverage,&p.gaps,&p.conflicts));
            (a!=b).then(||format!("{provider}: outcome detail, close validation, coverage, gaps, or conflict evidence changed"))
        }).collect();
        provider_evidence_differences.extend(price_provenance_differences);
        provider_evidence_differences.extend(split_provenance_differences);
        let provider_payload_differences=provider_union.iter().filter_map(|provider|{
            let fingerprint=|p:Option<&&ProviderCapture>|p.map(|p|p.payloads.iter().map(|raw|(raw.sha256(),raw.source.clone(),raw.retrieved_at.clone())).collect::<Vec<_>>());
            let a=fingerprint(left_providers.get(provider)); let b=fingerprint(right_providers.get(provider));
            (a!=b).then(||format!("{provider}: raw payload set changed (numerical drift is reported separately)"))
        }).collect();
        Ok(CaptureComparison {
            symbol: left.symbol,
            left_window: (left.from_date, left.as_of),
            right_window: (right.from_date, right.as_of),
            price_differences,
            split_differences,
            provider_state_differences,
            provider_evidence_differences,
            provider_payload_differences,
        })
    }

    fn read_manifest(&self, id: &str) -> Result<CaptureManifest> {
        let bytes = self.manifest_bytes(id)?;
        if sha256(&bytes) != id {
            return Err(Error::Integrity("receipt manifest hash mismatch".into()));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn manifest_bytes(&self, id: &str) -> Result<Vec<u8>> {
        self.connection
            .query_row("SELECT manifest FROM captures WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("market evidence receipt {id}")))
    }

    fn verify_index_rows(
        &self,
        id: &str,
        manifest: &CaptureManifest,
    ) -> Result<(usize, usize, usize)> {
        let mut provider_stmt = self.connection.prepare(
            "SELECT provider FROM capture_providers WHERE capture_id=?1 ORDER BY provider",
        )?;
        let actual_providers: Vec<String> = provider_stmt
            .query_map([id], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let mut expected_providers: Vec<String> = manifest
            .providers
            .iter()
            .map(|p| p.provider.clone())
            .collect();
        expected_providers.sort();
        if actual_providers != expected_providers {
            return Err(Error::Integrity(
                "provider index rows differ from manifest".into(),
            ));
        }
        let mut payload_count = 0usize;
        let mut price_count = 0usize;
        let mut split_count = 0usize;
        for provider in &manifest.providers {
            let indexed_provider: Option<(String,Option<String>,String,String)> = self.connection.query_row(
                "SELECT state,detail,close_validation_json,coverage_json FROM capture_providers WHERE capture_id=?1 AND provider=?2",
                params![id,provider.provider], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
            let expected_state = state_id(&provider.state);
            let expected_detail = provider.detail.clone();
            let expected_close_validation = serde_json::to_string(&provider.close_date_validation)?;
            let expected_coverage = serde_json::to_string(&provider.coverage)?;
            if indexed_provider
                != Some((
                    expected_state.to_owned(),
                    expected_detail,
                    expected_close_validation,
                    expected_coverage,
                ))
            {
                return Err(Error::Integrity(format!(
                    "provider row mismatch: {}",
                    provider.provider
                )));
            }
            let mut stmt = self.connection.prepare("SELECT ordinal,hash,source,retrieved_at,byte_count FROM capture_payloads WHERE capture_id=?1 AND provider=?2 ORDER BY ordinal")?;
            let actual: Vec<(i64, String, String, String, i64)> = stmt
                .query_map(params![id, provider.provider], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })?
                .collect::<std::result::Result<_, _>>()?;
            let mut expected: Vec<(i64, String, String, String, i64)> = Vec::new();
            expected
                .try_reserve(provider.payloads.len())
                .map_err(|_| Error::Limit("payload verification allocation".into()))?;
            for (i, p) in provider.payloads.iter().enumerate() {
                expected.push((
                    i64::try_from(i).map_err(|_| Error::Limit("payload index ordinal".into()))?,
                    p.hash.clone(),
                    p.source.clone(),
                    p.retrieved_at.clone(),
                    i64::try_from(p.bytes)
                        .map_err(|_| Error::Limit("payload index byte count".into()))?,
                ));
            }
            if actual != expected {
                return Err(Error::Integrity(format!(
                    "payload index mismatch: {}",
                    provider.provider
                )));
            }
            payload_count = payload_count
                .checked_add(expected.len())
                .ok_or_else(|| Error::Limit("payload verification count".into()))?;
            for (table, rows) in [
                (
                    "prices",
                    provider
                        .prices
                        .iter()
                        .map(|r| Ok((r.date.clone(), serde_json::to_string(r)?)))
                        .collect::<Result<Vec<_>>>()?,
                ),
                (
                    "splits",
                    provider
                        .splits
                        .iter()
                        .map(|r| Ok((r.date.clone(), serde_json::to_string(r)?)))
                        .collect::<Result<Vec<_>>>()?,
                ),
            ] {
                let mut stmt = self.connection.prepare(&format!("SELECT date,row_json FROM {table} WHERE capture_id=?1 AND provider=?2 ORDER BY date"))?;
                let actual: Vec<(String, String)> = stmt
                    .query_map(params![id, provider.provider], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?
                    .collect::<std::result::Result<_, _>>()?;
                let mut expected = rows;
                expected.sort_by(|a, b| a.0.cmp(&b.0));
                if actual != expected {
                    return Err(Error::Integrity(format!(
                        "{table} index mismatch: {}",
                        provider.provider
                    )));
                }
                if table == "prices" {
                    price_count = price_count
                        .checked_add(expected.len())
                        .ok_or_else(|| Error::Limit("price verification count".into()))?;
                } else {
                    split_count = split_count
                        .checked_add(expected.len())
                        .ok_or_else(|| Error::Limit("split verification count".into()))?;
                }
            }
            self.verify_gaps(id, provider)?;
            self.verify_conflicts(id, provider)?;
        }
        Ok((payload_count, price_count, split_count))
    }

    fn verify_gaps(&self, id: &str, provider: &ProviderManifest) -> Result<()> {
        let mut stmt=self.connection.prepare("SELECT code,detail FROM evidence_gaps WHERE capture_id=?1 AND provider=?2 ORDER BY code,detail")?;
        let actual: Vec<(String, String)> = stmt
            .query_map(params![id, provider.provider], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut expected: Vec<(String, String)> = provider
            .gaps
            .iter()
            .map(|g| (g.code.clone(), g.detail.clone()))
            .collect();
        expected.sort();
        if actual != expected {
            return Err(Error::Integrity(format!(
                "gap index mismatch: {}",
                provider.provider
            )));
        }
        Ok(())
    }

    fn verify_conflicts(&self, id: &str, provider: &ProviderManifest) -> Result<()> {
        let mut stmt=self.connection.prepare("SELECT date,field,row_json FROM evidence_conflicts WHERE capture_id=?1 AND provider=?2 ORDER BY date,field")?;
        let actual: Vec<(String, String, String)> = stmt
            .query_map(params![id, provider.provider], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut expected: Vec<(String, String, String)> = provider
            .conflicts
            .iter()
            .map(|c| Ok((c.date.clone(), c.field.clone(), serde_json::to_string(c)?)))
            .collect::<Result<_>>()?;
        expected.sort();
        if actual != expected {
            return Err(Error::Integrity(format!(
                "conflict index mismatch: {}",
                provider.provider
            )));
        }
        Ok(())
    }

    /// Clears a timed or indefinite provider hold after operator review.
    pub fn clear_cooldown(&mut self, provider: MarketProvider) -> Result<()> {
        self.require_writable()?;
        self.connection.execute(
            "UPDATE request_control SET cooldown_until=NULL,cooldown_indefinite=0,reservation_until=NULL,reservation_token=NULL WHERE provider=?1",
            [provider.id()],
        )?;
        self.active_reservations.remove(&provider);
        Ok(())
    }

    /// Releases the cross-process reservation immediately after the network attempt.
    pub fn finish_request(&mut self, provider: MarketProvider) -> Result<()> {
        self.require_writable()?;
        if let Some(token) = self.active_reservations.remove(&provider) {
            self.connection.execute(
                "UPDATE request_control SET reservation_until=NULL,reservation_token=NULL WHERE provider=?1 AND reservation_token=?2",
                params![provider.id(),token],
            )?;
        }
        Ok(())
    }

    fn delete_waiter_ticket(&self, provider: MarketProvider, ticket: Option<i64>) {
        if let Some(ticket) = ticket {
            drop(self.connection.execute(
                "DELETE FROM request_waiters WHERE provider=?1 AND ticket=?2",
                params![provider.id(), ticket],
            ));
        }
    }
}

const MAX_RESERVE_ATTEMPTS: usize = 64;
const MAX_WAITERS_PER_PROVIDER: i64 = 1024;
const MAX_SPACING_WAIT_SECONDS: i64 = 30;

struct WaiterTicketGuard<'a> {
    store: &'a mut MarketEvidenceStore,
    provider: MarketProvider,
    ticket: Option<i64>,
}

impl Drop for WaiterTicketGuard<'_> {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            self.store.delete_waiter_ticket(self.provider, Some(ticket));
        }
    }
}

fn format_utc_fixed(dt: OffsetDateTime) -> String {
    let utc = dt.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
        utc.nanosecond()
    )
}

impl DurableRequestControl for MarketEvidenceStore {
    fn reserve_request(&mut self, provider: MarketProvider, now_utc: &str) -> Result<bool> {
        self.require_writable()?;
        let start = parse_utc(now_utc)?;
        let started = std::time::Instant::now();
        let mut guard = WaiterTicketGuard {
            store: self,
            provider,
            ticket: None,
        };
        for _attempt in 0..MAX_RESERVE_ATTEMPTS {
            let elapsed = Duration::try_from(started.elapsed())
                .map_err(|_| Error::Invalid("request spacing elapsed time overflow".into()))?;
            let now = start
                .checked_add(elapsed)
                .ok_or_else(|| Error::Invalid("request timestamp overflow".into()))?;
            let now_text = format_utc_fixed(now);
            let transaction = guard
                .store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute(
                "DELETE FROM request_waiters WHERE provider=?1 AND expires_at<=?2",
                params![provider.id(), now_text],
            )?;
            let state: Option<RequestState> = transaction.query_row(
                "SELECT cooldown_until,cooldown_indefinite,reservation_until,next_allowed_at FROM request_control WHERE provider=?1",
                [provider.id()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            ).optional()?;
            if let Some((cooldown, indefinite, reservation, next_allowed)) = state {
                let cooldown_active = indefinite != 0
                    || cooldown
                        .as_deref()
                        .map(parse_utc)
                        .transpose()?
                        .is_some_and(|deadline| deadline > now);
                let reservation_active = reservation
                    .as_deref()
                    .map(parse_utc)
                    .transpose()?
                    .is_some_and(|deadline| deadline > now);
                if cooldown_active || reservation_active {
                    if let Some(ticket) = guard.ticket.take() {
                        transaction.execute(
                            "DELETE FROM request_waiters WHERE provider=?1 AND ticket=?2",
                            params![provider.id(), ticket],
                        )?;
                    }
                    transaction.commit()?;
                    return Ok(false);
                }
                let waiter_expiry = format_utc_fixed(
                    now.checked_add(provider_spacing(provider))
                        .and_then(|t| t.checked_add(Duration::seconds(5)))
                        .ok_or_else(|| Error::Invalid("waiter expiry overflow".into()))?,
                );
                let refreshed = if let Some(existing) = guard.ticket {
                    let updated = transaction.execute(
                        "UPDATE request_waiters SET expires_at=?3 WHERE provider=?1 AND ticket=?2",
                        params![provider.id(), existing, waiter_expiry],
                    )?;
                    if updated > 0 {
                        Some(existing)
                    } else {
                        guard.ticket = None;
                        None
                    }
                } else {
                    None
                };
                let ticket = if let Some(existing) = refreshed {
                    existing
                } else {
                    let waiter_count: i64 = transaction.query_row(
                        "SELECT COUNT(*) FROM request_waiters WHERE provider=?1",
                        [provider.id()],
                        |row| row.get(0),
                    )?;
                    if waiter_count >= MAX_WAITERS_PER_PROVIDER {
                        transaction.commit()?;
                        return Ok(false);
                    }
                    let next_ticket: i64 = transaction.query_row(
                        "SELECT COALESCE(MAX(ticket), 0) + 1 FROM request_waiters WHERE provider=?1",
                        [provider.id()],
                        |row| row.get(0),
                    )?;
                    transaction.execute(
                        "INSERT INTO request_waiters(provider,ticket,expires_at) VALUES(?1,?2,?3)",
                        params![provider.id(), next_ticket, waiter_expiry],
                    )?;
                    guard.ticket = Some(next_ticket);
                    next_ticket
                };
                let head_ticket: Option<i64> = transaction.query_row(
                    "SELECT MIN(ticket) FROM request_waiters WHERE provider=?1",
                    [provider.id()],
                    |row| row.get(0),
                )?;
                let spacing_pending = next_allowed
                    .as_deref()
                    .map(parse_utc)
                    .transpose()?
                    .filter(|next| *next > now);
                if head_ticket != Some(ticket) || spacing_pending.is_some() {
                    let delay = if let Some(next_allowed) = spacing_pending {
                        let delay_nanos = next_allowed
                            .unix_timestamp_nanos()
                            .checked_sub(now.unix_timestamp_nanos())
                            .filter(|nanos| *nanos > 0)
                            .ok_or_else(|| {
                                Error::Invalid("provider spacing delay is invalid".into())
                            })?;
                        let delay_secs = delay_nanos / 1_000_000_000;
                        if delay_secs > i128::from(MAX_SPACING_WAIT_SECONDS) {
                            if let Some(t) = guard.ticket.take() {
                                transaction.execute(
                                    "DELETE FROM request_waiters WHERE provider=?1 AND ticket=?2",
                                    params![provider.id(), t],
                                )?;
                            }
                            transaction.commit()?;
                            return Ok(false);
                        }
                        let full =
                            std::time::Duration::from_nanos(u64::try_from(delay_nanos).map_err(
                                |_| Error::Invalid("provider spacing delay is too large".into()),
                            )?);
                        if head_ticket == Some(ticket) {
                            full
                        } else {
                            full.min(std::time::Duration::from_millis(250))
                        }
                    } else {
                        std::time::Duration::from_millis(50)
                    };
                    transaction.commit()?;
                    std::thread::sleep(delay);
                    continue;
                }
            }

            if let Some(ticket) = guard.ticket.take() {
                transaction.execute(
                    "DELETE FROM request_waiters WHERE provider=?1 AND ticket=?2",
                    params![provider.id(), ticket],
                )?;
            }
            let deadline = format_utc_fixed(
                now.checked_add(Duration::seconds(RESERVATION_SECONDS))
                    .ok_or_else(|| Error::Invalid("reservation deadline overflow".into()))?,
            );
            let next_allowed = format_utc_fixed(
                now.checked_add(provider_spacing(provider))
                    .ok_or_else(|| Error::Invalid("provider spacing deadline overflow".into()))?,
            );
            let nonce = RESERVATION_NONCE.fetch_add(1, Ordering::Relaxed);
            let token = sha256(
                format!(
                    "{}|{}|{}|{}",
                    provider.id(),
                    now_text,
                    std::process::id(),
                    nonce
                )
                .as_bytes(),
            );
            transaction.execute("INSERT INTO request_control(provider,reservation_until,reservation_token,next_allowed_at) VALUES(?1,?2,?3,?4) ON CONFLICT(provider) DO UPDATE SET reservation_until=excluded.reservation_until,reservation_token=excluded.reservation_token,next_allowed_at=excluded.next_allowed_at",params![provider.id(),deadline,token,next_allowed])?;
            transaction.commit()?;
            guard.store.active_reservations.insert(provider, token);
            return Ok(true);
        }
        Ok(false)
    }

    fn confirm_request(&mut self, provider: MarketProvider, now_utc: &str) -> Result<bool> {
        self.require_writable()?;
        let now = parse_utc(now_utc)?;
        let Some(token) = self.active_reservations.get(&provider).cloned() else {
            return Ok(false);
        };
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: Option<RequestState> = transaction
            .query_row(
                "SELECT cooldown_until,cooldown_indefinite,reservation_until,reservation_token FROM request_control WHERE provider=?1",
                [provider.id()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let valid = if let Some((cooldown, indefinite, reservation_until, reservation_token)) =
            state
        {
            let cooldown_active = indefinite != 0
                || cooldown
                    .as_deref()
                    .map(parse_utc)
                    .transpose()?
                    .is_some_and(|deadline| deadline > now);
            let owns_token = reservation_token.as_deref() == Some(token.as_str());
            let still_fresh = reservation_until
                .as_deref()
                .map(parse_utc)
                .transpose()?
                .is_some_and(|deadline| deadline > now);
            if !cooldown_active && owns_token && still_fresh {
                true
            } else {
                if owns_token {
                    transaction.execute(
                        "UPDATE request_control SET reservation_until=NULL,reservation_token=NULL WHERE provider=?1 AND reservation_token=?2",
                        params![provider.id(), token],
                    )?;
                }
                false
            }
        } else {
            false
        };
        transaction.commit()?;
        if !valid {
            self.active_reservations.remove(&provider);
        }
        Ok(valid)
    }

    fn register_cooldown(
        &mut self,
        provider: MarketProvider,
        until_utc: Option<&str>,
    ) -> Result<()> {
        self.require_writable()?;
        let new_until = until_utc.map(parse_utc).transpose()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<(Option<String>, i64)> = transaction
            .query_row(
                "SELECT cooldown_until,cooldown_indefinite FROM request_control WHERE provider=?1",
                [provider.id()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let old_until = prior
            .as_ref()
            .and_then(|(value, _)| value.as_deref())
            .map(parse_utc)
            .transpose()?;
        let already_indefinite = prior
            .as_ref()
            .is_some_and(|(_, indefinite)| *indefinite != 0);
        let is_indefinite = until_utc.is_none() || already_indefinite;
        let effective_until = if is_indefinite {
            None
        } else {
            match (old_until, new_until) {
                (Some(old), Some(new)) => Some(old.max(new)),
                (old, new) => old.or(new),
            }
        };
        let effective_until = effective_until
            .map(|v| {
                v.format(&Rfc3339)
                    .map_err(|e| Error::Invalid(format!("cooldown timestamp: {e}")))
            })
            .transpose()?;
        transaction.execute(
            "INSERT INTO request_control(provider,cooldown_until,cooldown_indefinite,reservation_until,reservation_token) VALUES(?1,?2,?3,NULL,NULL) ON CONFLICT(provider) DO UPDATE SET cooldown_until=excluded.cooldown_until,cooldown_indefinite=excluded.cooldown_indefinite,reservation_until=NULL,reservation_token=NULL",
            params![provider.id(),effective_until,i64::from(is_indefinite)],
        )?;
        transaction.commit()?;
        self.active_reservations.remove(&provider);
        Ok(())
    }

    fn finish_request(&mut self, provider: MarketProvider) -> Result<()> {
        MarketEvidenceStore::finish_request(self, provider)
    }
}

fn calculate_roster_status(
    transaction: &rusqlite::Transaction<'_>,
    id: &str,
) -> Result<RosterStatus> {
    let mut statement = transaction
        .prepare("SELECT state, COUNT(*) FROM roster_rows WHERE roster_id=?1 GROUP BY state")?;
    let mut has_rows = false;
    let mut has_pending = false;
    let mut has_gap = false;
    let rows = statement.query_map([id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (state, count) = row?;
        if count <= 0 {
            continue;
        }
        has_rows = true;
        match state.as_str() {
            "pending" => has_pending = true,
            "failed" | "blocked" => has_gap = true,
            "captured" | "excluded" => {}
            _ => return Err(Error::Integrity("unknown roster row state".into())),
        }
    }
    if !has_rows || has_pending {
        Ok(RosterStatus::Incomplete)
    } else if has_gap {
        Ok(RosterStatus::CompleteWithGaps)
    } else {
        Ok(RosterStatus::Complete)
    }
}

fn calculate_roster_status_from_rows(rows: &[RosterDbRow]) -> Result<RosterStatus> {
    roster_status_from_states(&rows.iter().map(|r| r.4.clone()).collect::<Vec<_>>())
}

fn roster_status_from_states(states: &[String]) -> Result<RosterStatus> {
    if states.is_empty() {
        return Ok(RosterStatus::Incomplete);
    }
    if states.iter().any(|state| state == "pending") {
        return Ok(RosterStatus::Incomplete);
    }
    if states
        .iter()
        .any(|state| state == "failed" || state == "blocked")
    {
        return Ok(RosterStatus::CompleteWithGaps);
    }
    if states
        .iter()
        .all(|state| state == "captured" || state == "excluded")
    {
        return Ok(RosterStatus::Complete);
    }
    Err(Error::Integrity("unknown roster row state".into()))
}

fn roster_row_state_id(state: &RosterRowState) -> &'static str {
    match state {
        RosterRowState::Pending => "pending",
        RosterRowState::Captured => "captured",
        RosterRowState::Excluded => "excluded",
        RosterRowState::Failed => "failed",
        RosterRowState::Blocked => "blocked",
    }
}
fn parse_roster_row_state(state: &str) -> Result<RosterRowState> {
    match state {
        "pending" => Ok(RosterRowState::Pending),
        "captured" => Ok(RosterRowState::Captured),
        "excluded" => Ok(RosterRowState::Excluded),
        "failed" => Ok(RosterRowState::Failed),
        "blocked" => Ok(RosterRowState::Blocked),
        _ => Err(Error::Integrity(format!(
            "unknown roster row state {state}"
        ))),
    }
}
fn roster_status_id(status: &RosterStatus) -> &'static str {
    match status {
        RosterStatus::Incomplete => "incomplete",
        RosterStatus::Complete => "complete",
        RosterStatus::CompleteWithGaps => "complete_with_gaps",
    }
}

fn provider_spacing(provider: MarketProvider) -> Duration {
    match provider {
        MarketProvider::Fmp => Duration::seconds(1),
        MarketProvider::TwelveData => Duration::seconds(8),
        MarketProvider::Eodhd => Duration::seconds(3),
    }
}

fn make_manifest(capture: &MarketCapture) -> Result<CaptureManifest> {
    if capture.symbol.trim().is_empty() {
        return Err(Error::Invalid("market evidence symbol is empty".into()));
    }
    validate_date(&capture.from_date)?;
    validate_date(&capture.as_of)?;
    if capture.from_date > capture.as_of {
        return Err(Error::Invalid(
            "market request starts after its as-of date".into(),
        ));
    }
    parse_utc(&capture.captured_at)?;
    let mut providers: Vec<&ProviderCapture> = capture.providers.iter().collect();
    providers.sort_by(|a, b| a.provider.cmp(&b.provider));
    let mut seen = BTreeSet::new();
    let mut manifests = Vec::new();
    let mut total_bytes = 0_u64;
    for provider in providers {
        if provider.provider.trim().is_empty() || !seen.insert(provider.provider.as_str()) {
            return Err(Error::Invalid(
                "empty or duplicate provider in market capture".into(),
            ));
        }
        let mut prices = provider.prices.clone();
        prices.sort_by(|a, b| a.date.cmp(&b.date));
        let mut splits = provider.splits.clone();
        splits.sort_by(|a, b| a.date.cmp(&b.date));
        let mut gaps = provider.gaps.clone();
        gaps.sort();
        gaps.dedup();
        let mut conflicts = provider.conflicts.clone();
        conflicts.sort();
        match &provider.close_date_validation {
            CloseDateValidation::Matched {
                requested_date,
                observed_date,
            } => {
                validate_date(requested_date)?;
                validate_date(observed_date)?;
                if requested_date != &capture.as_of || observed_date != requested_date {
                    return Err(Error::Invalid(
                        "matched close date does not equal requested as-of date".into(),
                    ));
                }
            }
            CloseDateValidation::Unavailable { requested_date, .. } => {
                validate_date(requested_date)?;
                if requested_date != &capture.as_of {
                    return Err(Error::Invalid(
                        "unavailable close date differs from requested as-of".into(),
                    ));
                }
            }
            CloseDateValidation::NotRequested { .. } => {}
        }
        if let CoverageState::Complete {
            from_date,
            through_date,
        } = &provider.coverage
        {
            validate_date(from_date)?;
            validate_date(through_date)?;
            if from_date > through_date || through_date > &capture.as_of {
                return Err(Error::Invalid(
                    "complete split coverage window is invalid".into(),
                ));
            }
        }
        let payloads = provider
            .payloads
            .iter()
            .map(|p| {
                parse_utc(&p.retrieved_at)?;
                let bytes = u64::try_from(p.bytes.len())
                    .map_err(|_| Error::Limit("raw evidence payload length".into()))?;
                if bytes > MAX_PAYLOAD_BYTES {
                    return Err(Error::Limit("market raw payload exceeds 32 MiB".into()));
                }
                let hash = sha256(&p.bytes);
                Ok(PayloadManifest {
                    hash,
                    source: p.source.clone(),
                    retrieved_at: p.retrieved_at.clone(),
                    bytes,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        for payload in &payloads {
            total_bytes = total_bytes
                .checked_add(payload.bytes)
                .ok_or_else(|| Error::Limit("market payload total overflow".into()))?;
        }
        if total_bytes > MAX_SNAPSHOT_PAYLOAD_BYTES {
            return Err(Error::Limit(format!(
                "market capture payloads exceed {MAX_SNAPSHOT_PAYLOAD_BYTES} bytes"
            )));
        }
        let hashes: BTreeSet<&str> = payloads.iter().map(|p| p.hash.as_str()).collect();
        let mut seen_price_dates = BTreeSet::new();
        for row in &prices {
            validate_date(&row.date)?;
            if !seen_price_dates.insert(row.date.as_str()) {
                return Err(Error::Invalid(format!(
                    "duplicate price date {} for provider {}",
                    row.date, provider.provider
                )));
            }
            validate_row_payload(&row.payload_sha256, &hashes)?;
            if !row.request_symbol.eq_ignore_ascii_case(&capture.symbol) {
                return Err(Error::Invalid(format!(
                    "price request symbol {} differs from capture {}",
                    row.request_symbol, capture.symbol
                )));
            }
            if row.raw_usd_close_usable
                && (row.basis != PriceBasis::Raw
                    || row.currency.as_deref() != Some("USD")
                    || row.currency_basis == CurrencyBasis::Unknown
                    || row.close.is_none()
                    || row.response_symbol.as_deref().is_some_and(|symbol| {
                        canonical_class_symbol(symbol)
                            != canonical_class_symbol(&row.request_symbol)
                    }))
            {
                return Err(Error::Invalid(
                    "raw USD close marked usable without raw USD basis".into(),
                ));
            }
        }
        let mut seen_split_dates = BTreeSet::new();
        for row in &splits {
            validate_date(&row.date)?;
            if !seen_split_dates.insert(row.date.as_str()) {
                return Err(Error::Invalid(format!(
                    "duplicate split date {} for provider {}",
                    row.date, provider.provider
                )));
            }
            if row.numerator <= Decimal::ZERO || row.denominator <= Decimal::ZERO {
                return Err(Error::Invalid("split ratio must be positive".into()));
            }
            validate_row_payload(&row.payload_sha256, &hashes)?;
        }
        let mut seen_conflicts = BTreeSet::new();
        for conflict in &conflicts {
            if !seen_conflicts.insert((conflict.date.as_str(), conflict.field.as_str())) {
                return Err(Error::Invalid(format!(
                    "duplicate conflict ({}, {}) for provider {}",
                    conflict.date, conflict.field, provider.provider
                )));
            }
        }
        manifests.push(ProviderManifest {
            provider: provider.provider.clone(),
            state: provider.state.clone(),
            detail: provider.detail.clone(),
            close_date_validation: provider.close_date_validation.clone(),
            coverage: provider.coverage.clone(),
            payloads,
            prices,
            splits,
            gaps,
            conflicts,
        });
    }
    Ok(CaptureManifest {
        schema_version: 1,
        symbol: capture.symbol.trim().to_ascii_uppercase(),
        from_date: capture.from_date.clone(),
        as_of: capture.as_of.clone(),
        captured_at: capture.captured_at.clone(),
        providers: manifests,
    })
}

fn canonical_class_symbol(symbol: &str) -> String {
    symbol
        .trim()
        .chars()
        .map(|ch| match ch {
            '/' | '-' | ' ' => '.',
            other => other.to_ascii_uppercase(),
        })
        .collect()
}

fn validate_row_payload(hash: &str, hashes: &BTreeSet<&str>) -> Result<()> {
    if hashes.contains(hash) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "market row points to absent raw payload {hash}"
        )))
    }
}
fn state_id(state: &ProviderState) -> &'static str {
    match state {
        ProviderState::Success => "success",
        ProviderState::Unavailable => "unavailable",
        ProviderState::Throttled => "throttled",
        ProviderState::NotConfigured => "not_configured",
        ProviderState::Skipped => "skipped",
        ProviderState::Error => "error",
    }
}
fn object_path(root: &Path, hash: &str) -> Result<PathBuf> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(Error::Integrity(
            "malformed content hash in evidence index".into(),
        ));
    }
    let prefix = hash
        .get(..2)
        .ok_or_else(|| Error::Integrity("invalid content hash prefix".into()))?;
    Ok(root.join(prefix).join(hash))
}

fn write_object(root: &Path, hash: &str, bytes: &[u8]) -> Result<()> {
    if sha256(bytes) != hash {
        return Err(Error::Integrity("object hash differs before write".into()));
    }
    let path = object_path(root, hash)?;
    let parent = path
        .parent()
        .ok_or_else(|| Error::Invalid("payload object path has no parent".into()))?;
    secure_dir(parent)?;
    if fs::symlink_metadata(&path).is_ok() {
        let old = read_regular_object(&path, MAX_PAYLOAD_BYTES)?;
        if old != bytes {
            return Err(Error::Integrity(format!(
                "content-addressed object collision: {hash}"
            )));
        }
        return Ok(());
    }
    let nonce = RESERVATION_NONCE.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{hash}.{}.{}.tmp", std::process::id(), nonce));
    if let Err(error) = write_private_file(&temp, bytes) {
        drop(fs::remove_file(&temp));
        return Err(error);
    }
    let link_result = fs::hard_link(&temp, &path);
    drop(fs::remove_file(&temp));
    match link_result {
        Ok(()) => sync_dir(parent),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let old = read_regular_object(&path, MAX_PAYLOAD_BYTES)?;
            if old == bytes {
                Ok(())
            } else {
                Err(Error::Integrity(format!(
                    "object changed during write: {hash}"
                )))
            }
        }
        Err(error) => Err(Error::Io(error)),
    }
}

fn read_regular_object(path: &Path, limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(Error::Integrity(format!(
            "market evidence object is not a regular file: {}",
            path.display()
        )));
    }
    if meta.len() > limit {
        return Err(Error::Limit(format!(
            "market evidence object exceeds size bound: {}",
            path.display()
        )));
    }
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    let max_read = limit
        .checked_add(1)
        .ok_or_else(|| Error::Limit("object size bound overflow".into()))?;
    file.take(max_read).read_to_end(&mut bytes)?;
    if !u64::try_from(bytes.len()).is_ok_and(|len| len <= limit) {
        return Err(Error::Limit(format!(
            "market evidence object exceeds size bound: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let limit = u64::try_from(bytes.len())
                .map_err(|_| Error::Limit("private file length".into()))?;
            if read_regular_object(path, limit).is_ok_and(|existing| existing == bytes) {
                return Ok(());
            }
            return Err(Error::Integrity(format!(
                "refusing to overwrite existing file {}",
                path.display()
            )));
        }
        Err(error) => return Err(Error::Io(error)),
    };
    std::io::Write::write_all(&mut file, bytes)?;
    file.sync_all()?;
    secure_file(path)?;
    Ok(())
}

fn secure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn secure_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn sidecar_path(database: &Path, suffix: &str) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn sqlite_uri_path(path: &Path) -> Result<String> {
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    #[cfg(unix)]
    let bytes = path.as_os_str().as_bytes();
    #[cfg(not(unix))]
    let bytes = path
        .to_str()
        .ok_or_else(|| Error::Invalid("database path is not valid UTF-8".into()))?
        .as_bytes();

    let mut encoded = String::with_capacity(bytes.len());
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/-_.:".contains(byte) {
            encoded.push(char::from(*byte));
        } else {
            use std::fmt::Write as _;
            write!(&mut encoded, "%{byte:02X}")
                .map_err(|_| Error::Invalid("could not encode database URI".into()))?;
        }
    }
    Ok(encoded)
}

fn sync_dir(path: &Path) -> Result<()> {
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

fn parse_utc(value: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|e| Error::Invalid(format!("invalid UTC RFC3339 timestamp: {e}")))
        .and_then(|t| {
            if t.offset().is_utc() {
                Ok(t)
            } else {
                Err(Error::Invalid("timestamp must use UTC offset".into()))
            }
        })
}
fn validate_date(value: &str) -> Result<()> {
    let description = time::format_description::parse_borrowed::<3>("[year]-[month]-[day]")
        .map_err(|e| Error::Invalid(format!("date format definition: {e}")))?;
    time::Date::parse(value, &description)
        .map(|_| ())
        .map_err(|e| Error::Invalid(format!("invalid date {value}: {e}")))
}

fn index_capture(
    capture: &MarketCapture,
    prices: &mut BTreeMap<(String, String), PriceRow>,
    splits: &mut BTreeMap<(String, String), SplitRow>,
) {
    for provider in &capture.providers {
        for row in &provider.prices {
            prices.insert((provider.provider.clone(), row.date.clone()), row.clone());
        }
        for row in &provider.splits {
            splits.insert((provider.provider.clone(), row.date.clone()), row.clone());
        }
    }
}

fn same_price_values(left: Option<&PriceRow>, right: Option<&PriceRow>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.date == b.date
                && a.request_symbol == b.request_symbol
                && a.response_symbol == b.response_symbol
                && a.currency == b.currency
                && a.currency_basis == b.currency_basis
                && a.exchange == b.exchange
                && a.basis == b.basis
                && a.adjustment_request == b.adjustment_request
                && a.adjusted_close_basis == b.adjusted_close_basis
                && a.volume_basis == b.volume_basis
                && a.raw_usd_close_usable == b.raw_usd_close_usable
                && a.open == b.open
                && a.high == b.high
                && a.low == b.low
                && a.close == b.close
                && a.adjusted_close == b.adjusted_close
                && a.volume == b.volume
        }
        _ => false,
    }
}

fn same_price_provenance(left: Option<&PriceRow>, right: Option<&PriceRow>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => a.payload_sha256 == b.payload_sha256 && a.location == b.location,
        _ => false,
    }
}

fn same_split_values(left: Option<&SplitRow>, right: Option<&SplitRow>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.date == b.date && a.numerator == b.numerator && a.denominator == b.denominator
        }
        _ => false,
    }
}

fn same_split_provenance(left: Option<&SplitRow>, right: Option<&SplitRow>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.payload_sha256 == b.payload_sha256
                && a.event_location == b.event_location
                && a.numerator_location == b.numerator_location
                && a.denominator_location == b.denominator_location
        }
        _ => false,
    }
}

fn union_keys<T>(
    a: &BTreeMap<(String, String), T>,
    b: &BTreeMap<(String, String), T>,
) -> Vec<(String, String)> {
    a.keys()
        .chain(b.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_capture(now: &str) -> MarketCapture {
        let body = br#"{"bars":[],"splits":[]}"#.to_vec();
        let hash = sha256(&body);
        MarketCapture {
            symbol: "AAPL".into(),
            from_date: "2020-08-28".into(),
            as_of: "2020-08-31".into(),
            captured_at: now.into(),
            providers: vec![ProviderCapture {
                provider: "sample".into(),
                state: ProviderState::Success,
                detail: None,
                close_date_validation: CloseDateValidation::Matched {
                    requested_date: "2020-08-31".into(),
                    observed_date: "2020-08-31".into(),
                },
                coverage: CoverageState::Unknown {
                    reason: "provider did not certify full event history".into(),
                },
                payloads: vec![RawEvidence {
                    source: "test fixture".into(),
                    retrieved_at: now.into(),
                    bytes: body,
                }],
                prices: vec![PriceRow {
                    date: "2020-08-28".into(),
                    request_symbol: "AAPL".into(),
                    response_symbol: Some("AAPL".into()),
                    currency: Some("USD".into()),
                    currency_basis: CurrencyBasis::ProviderReported,
                    exchange: Some("XNAS".into()),
                    basis: PriceBasis::Raw,
                    adjustment_request: AdjustmentRequest::RawRequested,
                    adjusted_close_basis: None,
                    volume_basis: PriceBasis::Raw,
                    raw_usd_close_usable: true,
                    open: None,
                    high: None,
                    low: None,
                    close: Some(Decimal::new(49923, 2)),
                    adjusted_close: None,
                    volume: Some(46_907_500),
                    payload_sha256: hash.clone(),
                    location: "/0".into(),
                }],
                splits: vec![SplitRow {
                    date: "2020-08-31".into(),
                    numerator: Decimal::from(4),
                    denominator: Decimal::ONE,
                    payload_sha256: hash,
                    event_location: "/splits/0".into(),
                    numerator_location: "/splits/0/from_factor".into(),
                    denominator_location: "/splits/0/to_factor".into(),
                }],
                gaps: vec![],
                conflicts: vec![],
            }],
        }
    }

    #[test]
    fn archives_reopens_verifies_and_exports_raw_content() -> Result<()> {
        let temp = tempdir()?;
        let capture = sample_capture("2026-12-07T12:00:00Z");
        let (id, expected_hash) = {
            let mut store = MarketEvidenceStore::open(temp.path())?;
            let id = store.archive_capture(&capture)?;
            let report = store.verify(&id)?;
            assert_eq!(report.provider_count, 1);
            assert_eq!(report.payload_count, 1);
            assert_eq!(report.price_row_count, 1);
            assert_eq!(report.split_row_count, 1);
            let hash = store.replay(&id)?.payload_hashes["sample"][0].clone();
            (id, hash)
        };
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let replay = store.replay(&id)?;
        assert_eq!(
            replay.capture.providers[0].coverage,
            capture.providers[0].coverage
        );
        assert_eq!(replay.payload_hashes["sample"][0], expected_hash);
        assert_eq!(store.archive_capture(&capture)?, id);
        let out = temp.path().join("export");
        store.export_by_id(&id, &out)?;
        let payload = fs::read(object_path(&out.join("payloads"), &expected_hash)?)?;
        assert_eq!(sha256(&payload), expected_hash);
        Ok(())
    }

    #[test]
    fn dataset_qualified_same_code_gaps_are_both_indexed() -> Result<()> {
        let temp = tempdir()?;
        let mut capture = sample_capture("2026-12-07T12:00:00Z");
        capture.providers[0].gaps = vec![
            EvidenceGap {
                code: "missing_credential".into(),
                detail: "[prices] EODHD_API_KEY is missing; no request sent".into(),
            },
            EvidenceGap {
                code: "missing_credential".into(),
                detail: "[splits] EODHD_API_KEY is missing; no request sent".into(),
            },
        ];
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let id = store.archive_capture(&capture)?;
        store.verify(&id)?;
        let replay = store.replay(&id)?;
        assert_eq!(replay.capture.providers[0].gaps, capture.providers[0].gaps);
        Ok(())
    }

    #[test]
    fn duplicate_provider_gaps_are_deduplicated_before_indexing() -> Result<()> {
        let temp = tempdir()?;
        let mut capture = sample_capture("2026-12-07T12:00:00Z");
        let gap = EvidenceGap {
            code: "provider_not_configured".into(),
            detail: "credential unavailable".into(),
        };
        capture.providers[0].gaps = vec![gap.clone(), gap];
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let id = store.archive_capture(&capture)?;
        store.verify(&id)?;
        let replay = store.replay(&id)?;
        assert_eq!(replay.capture.providers[0].gaps.len(), 1);
        Ok(())
    }

    #[test]
    fn cooldown_is_durable_and_no_events_are_not_complete_coverage() -> Result<()> {
        let temp = tempdir()?;
        let now = "2026-12-07T12:00:00Z";
        let future = "2026-12-07T12:05:00Z";
        {
            let mut store = MarketEvidenceStore::open(temp.path())?;
            assert!(store.reserve_request(MarketProvider::Fmp, now)?);
            store.register_cooldown(MarketProvider::Fmp, Some(future))?;
        }
        let mut store = MarketEvidenceStore::open(temp.path())?;
        assert!(!store.reserve_request(MarketProvider::Fmp, now)?);
        assert!(store.reserve_request(MarketProvider::Fmp, "2026-12-07T12:06:00Z")?);
        let capture = sample_capture(now);
        assert!(matches!(
            capture.providers[0].coverage,
            CoverageState::Unknown { .. }
        ));
        assert!(capture.providers[0].splits.len() > 0);
        Ok(())
    }

    #[test]
    fn equal_capture_is_deterministic_and_comparison_is_date_keyed() -> Result<()> {
        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let capture = sample_capture("2026-12-07T12:00:00Z");
        let a = store.archive_capture(&capture)?;
        let b = store.archive_capture(&capture)?;
        assert_eq!(a, b);
        let comparison = store.compare(&a, &b)?;
        assert!(comparison.price_differences.is_empty());
        assert!(comparison.split_differences.is_empty());
        Ok(())
    }

    #[test]
    fn comparison_separates_coverage_and_payload_drift_from_market_value_drift() -> Result<()> {
        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let left = sample_capture("2026-12-07T12:00:00Z");
        let left_id = store.archive_capture(&left)?;
        let mut right = sample_capture("2026-12-07T12:05:00Z");
        right.from_date = "2020-08-27".into();
        right.providers[0].coverage = CoverageState::Partial {
            from_date: Some("2020-08-28".into()),
            through_date: Some("2020-08-31".into()),
            reason: "coverage has a known gap".into(),
        };
        let replacement = b"{\"bars\":[],\"splits\":[],\"audit\":1}".to_vec();
        let new_hash = sha256(&replacement);
        right.providers[0].payloads[0].bytes = replacement;
        right.providers[0].prices[0].payload_sha256 = new_hash.clone();
        right.providers[0].splits[0].payload_sha256 = new_hash;
        let right_id = store.archive_capture(&right)?;
        let comparison = store.compare(&left_id, &right_id)?;
        assert!(comparison.price_differences.is_empty());
        assert!(comparison.split_differences.is_empty());
        assert!(!comparison.provider_evidence_differences.is_empty());
        assert!(!comparison.provider_payload_differences.is_empty());
        assert_ne!(comparison.left_window, comparison.right_window);
        Ok(())
    }

    #[test]
    fn skipped_roster_member_is_a_status_not_an_empty_history_claim() -> Result<()> {
        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let capture = MarketCapture {
            symbol: "BRK.B".into(),
            from_date: "2020-01-01".into(),
            as_of: "2020-01-02".into(),
            captured_at: "2026-12-07T12:00:00Z".into(),
            providers: vec![ProviderCapture {
                provider: "fmp".into(),
                state: ProviderState::Skipped,
                detail: Some("roster row excluded before market-data acquisition".into()),
                close_date_validation: CloseDateValidation::NotRequested {
                    reason: "provider was not called".into(),
                },
                coverage: CoverageState::Unknown {
                    reason: "no market request was made".into(),
                },
                payloads: vec![],
                prices: vec![],
                splits: vec![],
                gaps: vec![EvidenceGap {
                    code: "roster_excluded".into(),
                    detail: "not eligible for quote request".into(),
                }],
                conflicts: vec![],
            }],
        };
        let id = store.archive_capture(&capture)?;
        let replay = store.replay(&id)?;
        assert_eq!(replay.capture.providers[0].state, ProviderState::Skipped);
        assert!(matches!(
            replay.capture.providers[0].coverage,
            CoverageState::Unknown { .. }
        ));
        assert!(replay.capture.providers[0].splits.is_empty());
        assert!(matches!(
            replay.capture.providers[0].close_date_validation,
            CloseDateValidation::NotRequested { .. }
        ));
        store.verify(&id)?;
        Ok(())
    }

    #[test]
    fn raw_object_tampering_is_detected() -> Result<()> {
        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let id = store.archive_capture(&sample_capture("2026-12-07T12:00:00Z"))?;
        let hash = store.replay(&id)?.payload_hashes["sample"][0].clone();
        let path = object_path(&store.root.join("payloads"), &hash)?;
        fs::write(path, b"tampered")?;
        assert!(matches!(store.verify(&id), Err(Error::Integrity(_))));
        Ok(())
    }

    #[test]
    fn roster_progress_is_resumable_and_requires_every_member_state() -> Result<()> {
        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let roster = RosterDefinition {
            from_date: "2020-08-28".into(),
            as_of: "2020-08-31".into(),
            captured_at: "2026-12-07T12:00:00Z".into(),
            providers: vec!["sample".into()],
            source: RawEvidence {
                source: "local:roster.csv".into(),
                retrieved_at: "2026-12-07T11:59:00Z".into(),
                bytes: b"ticker,name,class\nAAPL,Apple,common\nBRK.B,Berkshire,common\n".to_vec(),
            },
            members: vec![
                RosterMemberInput {
                    symbol: "AAPL".into(),
                    name: Some("Apple".into()),
                    classification: Some("common".into()),
                },
                RosterMemberInput {
                    symbol: "BRK.B".into(),
                    name: Some("Berkshire".into()),
                    classification: Some("common".into()),
                },
            ],
        };
        let id = store.begin_roster(&roster)?;
        assert_eq!(store.verify_roster(&id)?.status, RosterStatus::Incomplete);
        let capture_id = store.archive_capture(&sample_capture("2026-12-07T12:00:00Z"))?;
        store.record_roster_row(
            &id,
            0,
            RosterRowState::Captured,
            Some(&capture_id),
            None,
            "2026-12-07T12:01:00Z",
        )?;
        assert_eq!(store.finalize_roster(&id)?, RosterStatus::Incomplete);
        store.record_roster_row(
            &id,
            1,
            RosterRowState::Excluded,
            None,
            Some("non-equity row"),
            "2026-12-07T12:02:00Z",
        )?;
        assert_eq!(store.finalize_roster(&id)?, RosterStatus::Complete);
        let report = store.verify_roster(&id)?;
        assert_eq!(report.expected, 2);
        assert_eq!(report.processed, 2);
        assert_eq!(report.captured, 1);
        assert_eq!(report.excluded, 1);
        let roster_replay = store.roster(&id)?;
        assert_eq!(roster_replay.source_bytes, roster.source.bytes);
        assert_eq!(roster_replay.rows.len(), 2);
        drop(store);
        let read = MarketEvidenceStore::open_read_only(temp.path())?;
        assert_eq!(read.verify_roster(&id)?.status, RosterStatus::Complete);
        Ok(())
    }

    #[test]
    fn roster_accounts_for_negative_receipts_duplicate_symbols_and_exclusions() -> Result<()> {
        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let captured_at = "2026-12-07T12:00:00Z";
        let roster = RosterDefinition {
            from_date: "2020-08-28".into(),
            as_of: "2020-08-31".into(),
            captured_at: captured_at.into(),
            providers: vec!["sample".into()],
            source: RawEvidence {
                source: "local:roster.csv".into(),
                retrieved_at: "2026-12-07T11:59:00Z".into(),
                bytes: b"ticker,name,class\nO,Realty Income,common\nO,Realty Income duplicate,common\nSPY,ETF,excluded\nAAPL,Apple,common\n".to_vec(),
            },
            members: vec![
                RosterMemberInput {
                    symbol: "O".into(),
                    name: Some("Realty Income".into()),
                    classification: Some("common".into()),
                },
                RosterMemberInput {
                    symbol: "O".into(),
                    name: Some("Realty Income duplicate".into()),
                    classification: Some("common".into()),
                },
                RosterMemberInput {
                    symbol: "SPY".into(),
                    name: Some("ETF".into()),
                    classification: Some("excluded".into()),
                },
                RosterMemberInput {
                    symbol: "AAPL".into(),
                    name: Some("Apple".into()),
                    classification: Some("common".into()),
                },
            ],
        };
        let roster_id = store.begin_roster(&roster)?;

        let mut missing_credentials = sample_capture(captured_at);
        missing_credentials.symbol = "O".into();
        let provider = &mut missing_credentials.providers[0];
        provider.state = ProviderState::NotConfigured;
        provider.detail = Some("required provider credentials are absent".into());
        provider.close_date_validation = CloseDateValidation::Unavailable {
            requested_date: roster.as_of.clone(),
            reason: "provider credentials are not configured".into(),
        };
        provider.payloads.clear();
        provider.prices.clear();
        provider.splits.clear();
        provider.gaps = vec![
            EvidenceGap {
                code: "missing_credential".into(),
                detail: "[prices] provider credentials are not configured".into(),
            },
            EvidenceGap {
                code: "missing_credential".into(),
                detail: "[splits] provider credentials are not configured".into(),
            },
        ];
        let missing_id = store.archive_capture(&missing_credentials)?;
        store.record_roster_row(
            &roster_id,
            0,
            RosterRowState::Blocked,
            Some(&missing_id),
            Some("provider credentials are not configured"),
            captured_at,
        )?;
        let success_id = store.archive_capture(&sample_capture(captured_at))?;
        assert!(matches!(
            store.record_roster_row(
                &roster_id,
                1,
                RosterRowState::Blocked,
                Some(&success_id),
                Some("blocked row must not have a successful provider"),
                captured_at,
            ),
            Err(Error::Integrity(_))
        ));
        store.record_roster_row(
            &roster_id,
            1,
            RosterRowState::Blocked,
            Some(&missing_id),
            Some("duplicate roster row; same receipt reused"),
            captured_at,
        )?;
        store.record_roster_row(
            &roster_id,
            2,
            RosterRowState::Excluded,
            None,
            Some("non-equity roster row"),
            captured_at,
        )?;
        store.record_roster_row(
            &roster_id,
            3,
            RosterRowState::Captured,
            Some(&success_id),
            None,
            captured_at,
        )?;

        assert_eq!(
            store.finalize_roster(&roster_id)?,
            RosterStatus::CompleteWithGaps
        );
        let report = store.verify_roster(&roster_id)?;
        assert_eq!((report.expected, report.processed), (4, 4));
        assert_eq!(
            (report.blocked, report.excluded, report.captured),
            (2, 1, 1)
        );
        let replay = store.roster(&roster_id)?;
        assert_eq!(
            replay.rows[0].receipt_id.as_deref(),
            Some(missing_id.as_str())
        );
        assert_eq!(
            replay.rows[1].receipt_id.as_deref(),
            Some(missing_id.as_str())
        );
        assert_eq!(replay.rows[2].receipt_id, None);
        Ok(())
    }

    #[test]
    fn raw_usd_usable_flag_rejects_adjusted_and_foreign_rows() -> Result<()> {
        let temp = tempdir()?;
        let mut capture = sample_capture("2026-12-07T12:00:00Z");
        capture.providers[0].prices[0].basis = PriceBasis::SplitAdjusted;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        assert!(matches!(
            store.archive_capture(&capture),
            Err(Error::Invalid(_))
        ));
        Ok(())
    }

    #[test]
    fn roster_rejects_same_symbol_window_receipts_with_wrong_time_or_provider_set() -> Result<()> {
        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let definition = RosterDefinition {
            from_date: "2020-08-28".into(),
            as_of: "2020-08-31".into(),
            captured_at: "2026-12-07T12:00:00Z".into(),
            providers: vec!["sample".into()],
            source: RawEvidence {
                source: "local:roster.csv".into(),
                retrieved_at: "2026-12-07T11:59:00Z".into(),
                bytes: b"ticker\nAAPL\n".to_vec(),
            },
            members: vec![RosterMemberInput {
                symbol: "AAPL".into(),
                name: None,
                classification: None,
            }],
        };
        let roster_id = store.begin_roster(&definition)?;
        let wrong_time = store.archive_capture(&sample_capture("2026-12-07T12:01:00Z"))?;
        assert!(matches!(
            store.record_roster_row(
                &roster_id,
                0,
                RosterRowState::Captured,
                Some(&wrong_time),
                None,
                "2026-12-07T12:02:00Z"
            ),
            Err(Error::Integrity(_))
        ));
        let mut wrong_provider = sample_capture("2026-12-07T12:00:00Z");
        wrong_provider.providers[0].provider = "other".into();
        let wrong_provider = store.archive_capture(&wrong_provider)?;
        assert!(matches!(
            store.record_roster_row(
                &roster_id,
                0,
                RosterRowState::Captured,
                Some(&wrong_provider),
                None,
                "2026-12-07T12:02:00Z"
            ),
            Err(Error::Integrity(_))
        ));
        assert_eq!(
            store.verify_roster(&roster_id)?.status,
            RosterStatus::Incomplete
        );
        Ok(())
    }

    #[test]
    fn stale_reservation_owner_cannot_clear_new_owner_and_cooldown_only_extends() -> Result<()> {
        let temp = tempdir()?;
        let mut first = MarketEvidenceStore::open(temp.path())?;
        assert!(first.reserve_request(MarketProvider::Fmp, "2026-12-07T12:00:00Z")?);
        let mut second = MarketEvidenceStore::open(temp.path())?;
        assert!(second.reserve_request(MarketProvider::Fmp, "2026-12-07T12:03:00Z")?);
        first.finish_request(MarketProvider::Fmp)?;
        let mut third = MarketEvidenceStore::open(temp.path())?;
        assert!(!third.reserve_request(MarketProvider::Fmp, "2026-12-07T12:03:01Z")?);
        second.finish_request(MarketProvider::Fmp)?;
        assert!(third.reserve_request(MarketProvider::Fmp, "2026-12-07T12:03:02Z")?);
        third.register_cooldown(MarketProvider::TwelveData, Some("2026-12-07T12:20:00Z"))?;
        third.register_cooldown(MarketProvider::TwelveData, Some("2026-12-07T12:10:00Z"))?;
        assert!(!third.reserve_request(MarketProvider::TwelveData, "2026-12-07T12:15:00Z")?);
        third.register_cooldown(MarketProvider::TwelveData, None)?;
        assert!(!third.reserve_request(MarketProvider::TwelveData, "2030-01-01T00:00:00Z")?);
        third.clear_cooldown(MarketProvider::TwelveData)?;
        assert!(third.reserve_request(MarketProvider::TwelveData, "2030-01-01T00:00:01Z")?);
        Ok(())
    }

    #[test]
    fn read_only_open_does_not_create_an_archive() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path().join("missing");
        assert!(matches!(
            MarketEvidenceStore::open_read_only(&root),
            Err(Error::NotFound(_))
        ));
        assert!(!root.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn cold_checkpointed_archive_opens_read_only_without_sidecars() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let id = store.archive_capture(&sample_capture("2026-12-07T12:00:00Z"))?;
        drop(store);

        let archive = temp.path().join("market-evidence");
        let database = archive.join("index.sqlite3");
        assert!(!sidecar_path(&database, "-wal").exists());
        assert!(!sidecar_path(&database, "-shm").exists());
        fs::set_permissions(&database, fs::Permissions::from_mode(0o400))?;
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o500))?;
        let result = MarketEvidenceStore::open_read_only(temp.path())?.verify(&id);
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&database, fs::Permissions::from_mode(0o600))?;
        assert!(result.is_ok());
        Ok(())
    }

    #[test]
    fn read_only_reader_in_writable_archive_sees_later_wal_commit() -> Result<()> {
        let temp = tempdir()?;
        let mut writer = MarketEvidenceStore::open(temp.path())?;
        writer.archive_capture(&sample_capture("2026-12-07T12:00:00Z"))?;
        let reader = MarketEvidenceStore::open_read_only(temp.path())?;
        let second = writer.archive_capture(&sample_capture("2026-12-07T12:01:00Z"))?;
        assert!(reader.verify(&second).is_ok());
        Ok(())
    }

    #[test]
    fn minimum_provider_spacing_persists_after_reservation_release() -> Result<()> {
        let temp = tempdir()?;
        let mut first = MarketEvidenceStore::open(temp.path())?;
        let requested_at = "2026-12-07T12:00:00Z";
        assert!(first.reserve_request(MarketProvider::Fmp, requested_at)?);
        first.finish_request(MarketProvider::Fmp)?;
        let mut second = MarketEvidenceStore::open(temp.path())?;
        let started = std::time::Instant::now();
        assert!(second.reserve_request(MarketProvider::Fmp, requested_at)?);
        assert!(started.elapsed() >= std::time::Duration::from_secs(1));
        second.finish_request(MarketProvider::Fmp)?;
        assert!(second.reserve_request(MarketProvider::Eodhd, "2026-12-07T12:00:00Z")?);
        second.finish_request(MarketProvider::Eodhd)?;
        Ok(())
    }

    #[test]
    fn clear_cooldown_clears_active_sqlite_reservation() -> Result<()> {
        let temp = tempdir()?;
        let mut store_a = MarketEvidenceStore::open(temp.path())?;
        let mut store_b = MarketEvidenceStore::open(temp.path())?;
        assert!(store_a.reserve_request(MarketProvider::Fmp, "2026-12-07T12:00:00Z")?);
        assert!(!store_b.reserve_request(MarketProvider::Fmp, "2026-12-07T12:00:05Z")?);
        store_a.clear_cooldown(MarketProvider::Fmp)?;
        assert!(store_b.reserve_request(MarketProvider::Fmp, "2026-12-07T12:00:06Z")?);
        store_b.finish_request(MarketProvider::Fmp)?;
        Ok(())
    }

    #[test]
    fn confirm_request_fences_expired_and_superseded_reservations() -> Result<()> {
        let temp = tempdir()?;
        let mut store_a = MarketEvidenceStore::open(temp.path())?;
        let mut store_b = MarketEvidenceStore::open(temp.path())?;
        assert!(store_a.reserve_request(MarketProvider::Fmp, "2026-12-07T12:00:00Z")?);
        assert!(store_a.confirm_request(MarketProvider::Fmp, "2026-12-07T12:00:10Z")?);
        // After 120s reservation expiry, confirm_request fences store_a and clears its token.
        assert!(!store_a.confirm_request(MarketProvider::Fmp, "2026-12-07T12:05:00Z")?);
        // Re-acquire and let store_b supersede after expiry.
        assert!(store_a.reserve_request(MarketProvider::Fmp, "2026-12-07T12:06:00Z")?);
        assert!(store_b.reserve_request(MarketProvider::Fmp, "2026-12-07T12:10:00Z")?);
        assert!(!store_a.confirm_request(MarketProvider::Fmp, "2026-12-07T12:10:05Z")?);
        // store_b's newer reservation must remain intact.
        assert!(store_b.confirm_request(MarketProvider::Fmp, "2026-12-07T12:10:06Z")?);
        store_b.finish_request(MarketProvider::Fmp)?;
        Ok(())
    }

    #[test]
    fn empty_roster_states_are_incomplete() -> Result<()> {
        assert_eq!(roster_status_from_states(&[])?, RosterStatus::Incomplete);
        assert_eq!(
            roster_status_from_states(&["captured".into()])?,
            RosterStatus::Complete
        );
        assert_eq!(
            roster_status_from_states(&["captured".into(), "failed".into()])?,
            RosterStatus::CompleteWithGaps
        );
        Ok(())
    }

    #[test]
    fn read_only_store_rejects_begin_roster_without_writing_payload_files() -> Result<()> {
        let temp = tempdir()?;
        let mut writer = MarketEvidenceStore::open(temp.path())?;
        writer.archive_capture(&sample_capture("2026-12-07T12:00:00Z"))?;
        drop(writer);

        let payload_bytes = b"symbol,name\nAAPL,Apple\n".to_vec();
        let hash = sha256(&payload_bytes);
        let obj = object_path(&temp.path().join("market-evidence/payloads"), &hash)?;
        assert!(!obj.exists());

        let mut reader = MarketEvidenceStore::open_read_only(temp.path())?;
        let def = RosterDefinition {
            from_date: "2020-01-01".into(),
            as_of: "2026-12-07".into(),
            captured_at: "2026-12-07T12:00:00Z".into(),
            providers: vec!["fmp".into()],
            source: RawEvidence {
                source: "roster.csv".into(),
                retrieved_at: "2026-12-07T12:00:00Z".into(),
                bytes: payload_bytes,
            },
            members: vec![RosterMemberInput {
                symbol: "AAPL".into(),
                name: Some("Apple".into()),
                classification: Some("equity".into()),
            }],
        };
        assert!(matches!(reader.begin_roster(&def), Err(Error::Invalid(_))));
        assert!(!obj.exists());
        Ok(())
    }

    #[test]
    fn archive_capture_accepts_class_share_symbol_separators() -> Result<()> {
        let temp = tempdir()?;
        let mut store = MarketEvidenceStore::open(temp.path())?;
        let mut capture = sample_capture("2026-12-07T12:00:00Z");
        capture.symbol = "BRK.B".into();
        for provider in &mut capture.providers {
            for price in &mut provider.prices {
                price.request_symbol = "BRK.B".into();
                price.response_symbol = Some("BRK/B".into());
                price.raw_usd_close_usable = true;
            }
        }
        let id = store.archive_capture(&capture)?;
        assert!(store.verify(&id).is_ok());
        Ok(())
    }
}
