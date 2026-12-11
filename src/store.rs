//! Bounded, content-addressed snapshots with a durable SQLite visibility boundary.
//!
//! The root directory is a trusted local workspace. Detected symbolic links are
//! rejected; this is not an isolation boundary against a hostile process that
//! can replace directories while this process is using them.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::model::{
    AnnualRecord, AttemptState, Dataset, FailedRefresh, FetchAttempt, Gap, Issuer, MAX_GAPS,
    MAX_ISSUERS, MAX_MANIFEST_BYTES, MAX_PAYLOAD_BYTES, MAX_PAYLOADS, MAX_SECURITIES,
    MAX_SNAPSHOT_PAYLOAD_BYTES, MAX_YEARS, Observation, PayloadRef, Provenance, RawPayload,
    SCHEMA_VERSION, SecFactState, Security, Snapshot, SnapshotDraft, SnapshotMode, sha256,
    validate_date, validate_hash, validate_timestamp,
};

const MAX_ATTEMPTS: usize = MAX_PAYLOADS * 3;
const MAX_FIELDS: usize = 128;
pub(crate) const MAX_FILINGS: usize = 2_000;
const MAX_TOTAL_FILINGS: usize = 1_000_000;
const MAX_SPLITS: usize = 1_000;
const MAX_SERIES: usize = 32;
const MAX_DATED_OBSERVATIONS: usize = 20_000;
const MAX_TRANSFORMATIONS: usize = 32;
const MAX_LIST: usize = 10_000;
const MAX_IDENTIFIER: usize = 128;
const MAX_TEXT: usize = 4_096;
const MAX_TEMP_ATTEMPTS: usize = 16;
const MAX_STAGED_PAYLOADS: usize = MAX_PAYLOADS;
const MAX_STAGED_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_PATH_COMPONENTS: usize = 128;
// Aligned with validate_bounds: MAX_SECURITIES × MAX_YEARS × MAX_FIELDS and MAX_SECURITIES × MAX_SPLITS.
const MAX_INDEXED_SEC_FACT_ROWS: usize = MAX_SECURITIES * MAX_YEARS * MAX_FIELDS;
const MAX_INDEXED_SPLIT_ROWS: usize = MAX_SECURITIES * MAX_SPLITS;
const DATABASE_VERSION: u32 = 3;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS snapshots (
    id TEXT PRIMARY KEY NOT NULL CHECK(length(id) = 64),
    as_of TEXT NOT NULL,
    captured_at TEXT NOT NULL,
    mode TEXT NOT NULL,
    policy_hash TEXT NOT NULL CHECK(length(policy_hash) = 64),
    manifest_bytes INTEGER NOT NULL CHECK(manifest_bytes > 0)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS snapshots_capture ON snapshots(captured_at DESC, id ASC);
CREATE TABLE IF NOT EXISTS sec_financial_facts (
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    issuer_id TEXT NOT NULL,
    ticker TEXT NOT NULL,
    fiscal_year INTEGER,
    period_end TEXT NOT NULL,
    field TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('value', 'missing', 'conflict')),
    amount TEXT,
    unit TEXT NOT NULL,
    accession TEXT NOT NULL,
    form TEXT NOT NULL,
    filing_date TEXT NOT NULL,
    report_date TEXT NOT NULL,
    source TEXT NOT NULL,
    payload_hash TEXT NOT NULL CHECK(length(payload_hash) = 64),
    concepts_json TEXT NOT NULL,
    locations_json TEXT NOT NULL,
    start_date TEXT,
    retrieved_at TEXT NOT NULL,
    reason TEXT,
    transformations_json TEXT NOT NULL,
    PRIMARY KEY(snapshot_id, issuer_id, ticker, period_end, field)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sec_facts_lookup ON sec_financial_facts(issuer_id, field, period_end);
CREATE TABLE IF NOT EXISTS security_observations (
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    ticker TEXT NOT NULL,
    issuer_id TEXT NOT NULL,
    price_state TEXT NOT NULL CHECK(price_state IN ('value', 'missing', 'not_applicable')),
    price_amount TEXT,
    price_unit TEXT,
    price_date TEXT,
    price_reason TEXT,
    price_provenance_json TEXT,
    issuer_status TEXT NOT NULL,
    issuer_reason TEXT NOT NULL,
    sec_annual_record_count INTEGER NOT NULL,
    sec_value_field_count INTEGER NOT NULL,
    sec_missing_field_count INTEGER NOT NULL,
    sec_conflict_field_count INTEGER NOT NULL,
    split_coverage_state TEXT NOT NULL CHECK(split_coverage_state IN ('unknown', 'complete', 'incomplete')),
    split_coverage_from TEXT,
    split_coverage_through TEXT,
    split_coverage_source TEXT,
    split_coverage_limitation TEXT,
    split_event_count INTEGER NOT NULL,
    selected_annual_count INTEGER NOT NULL,
    financial_basis TEXT NOT NULL,
    security_json TEXT NOT NULL,
    PRIMARY KEY(snapshot_id, ticker)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS security_splits (
    snapshot_id TEXT NOT NULL,
    ticker TEXT NOT NULL,
    split_date TEXT NOT NULL,
    numerator_amount TEXT,
    numerator_state TEXT NOT NULL,
    numerator_observation_json TEXT NOT NULL,
    denominator_amount TEXT,
    denominator_state TEXT NOT NULL,
    denominator_observation_json TEXT NOT NULL,
    split_json TEXT NOT NULL,
    PRIMARY KEY(snapshot_id, ticker, split_date),
    FOREIGN KEY(snapshot_id, ticker) REFERENCES security_observations(snapshot_id, ticker)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS snapshot_gaps (
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    subject TEXT NOT NULL,
    dataset TEXT NOT NULL,
    code TEXT NOT NULL,
    detail TEXT NOT NULL,
    PRIMARY KEY(snapshot_id, subject, dataset, code, detail)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS gaps_lookup ON snapshot_gaps(subject, dataset, code);
CREATE TABLE IF NOT EXISTS store_migrations (version INTEGER PRIMARY KEY);";

/// An opened snapshot store. Only `open` grants a private write capability.
pub struct Store {
    root: PathBuf,
    connection: Connection,
    access: Access,
}

/// Disk-backed payload staging used by refresh to avoid retaining the full
/// acquisition in memory. A staged payload is individually bounded and immutable.
pub struct StagingStore {
    root: PathBuf,
    archive: PathBuf,
    payloads: BTreeMap<String, Vec<PayloadRef>>,
    unique_bytes: u64,
    attribution_count: usize,
}

impl Drop for StagingStore {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.root));
    }
}

impl StagingStore {
    pub(crate) fn archive_root(&self) -> &Path {
        &self.archive
    }

    /// Writes a received payload to disk and returns its verified attribution.
    pub fn put_payload(&mut self, payload: &RawPayload) -> Result<PayloadRef> {
        validate_payload_ref(&payload.reference)?;
        if sha256(&payload.bytes) != payload.reference.hash
            || u64::try_from(payload.bytes.len())
                .map_err(|_| Error::Limit("staged payload length".into()))?
                != payload.reference.bytes
        {
            return Err(Error::Integrity(
                "staged payload bytes do not match reference".into(),
            ));
        }
        if !self.payloads.contains_key(&payload.reference.hash)
            && self.payloads.len() >= MAX_STAGED_PAYLOADS
        {
            return Err(Error::Limit("staged payload count exceeded".into()));
        }
        let is_new_hash = !self.payloads.contains_key(&payload.reference.hash);
        let hash = ContentHash::parse(&payload.reference.hash)?;
        if is_new_hash {
            let next = self
                .unique_bytes
                .checked_add(payload.reference.bytes)
                .ok_or_else(|| Error::Limit("staged byte total".into()))?;
            if next > MAX_STAGED_SNAPSHOT_BYTES {
                return Err(Error::Limit("staged acquisition exceeds 64 GiB".into()));
            }
            self.stage_object(&hash, &payload.bytes)?;
            self.unique_bytes = next;
        }
        let already_recorded = self
            .payloads
            .get(&payload.reference.hash)
            .is_some_and(|entries| entries.contains(&payload.reference));
        if !already_recorded && self.attribution_count >= MAX_PAYLOADS {
            return Err(Error::Limit(
                "staged payload attribution count exceeded".into(),
            ));
        }
        let entries = self
            .payloads
            .entry(payload.reference.hash.clone())
            .or_default();
        if !entries.contains(&payload.reference) {
            entries
                .try_reserve(1)
                .map_err(|_| Error::Limit("staged payload attribution allocation".into()))?;
            entries.push(payload.reference.clone());
            self.attribution_count = self
                .attribution_count
                .checked_add(1)
                .ok_or_else(|| Error::Limit("staged payload attribution count overflow".into()))?;
        }
        Ok(payload.reference.clone())
    }

    fn stage_object(&self, hash: &ContentHash, bytes: &[u8]) -> Result<()> {
        let objects = self.root.join("objects");
        let archived_objects = self.archive.join("payloads");
        let archived = archived_objects.join(hash.as_str());
        match fs::symlink_metadata(&archived) {
            Ok(metadata) if metadata.is_file() => {
                require_directory(&archived_objects)?;
                let limit = u64::try_from(bytes.len())
                    .map_err(|_| Error::Limit("staged payload length".into()))?;
                if read_regular_file(&archived, limit)? != bytes {
                    return Err(Error::Integrity(
                        "archived payload disagrees with staging input".into(),
                    ));
                }
                if metadata.permissions().readonly() {
                    match fs::hard_link(&archived, objects.join(hash.as_str())) {
                        Ok(()) => return Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {}
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            Ok(_) => {
                return Err(Error::Integrity(
                    "archived payload is not a regular file".into(),
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        write_staged_object(&objects, hash, bytes)
    }

    /// Associates a parsed symbol with a batch whose bytes are already staged.
    pub(crate) fn attribute_batch_subject(
        &mut self,
        batch: &PayloadRef,
        subject: &PayloadRef,
    ) -> Result<()> {
        validate_payload_ref(subject)?;
        let entries = self
            .payloads
            .get_mut(&batch.hash)
            .filter(|entries| entries.contains(batch))
            .ok_or_else(|| Error::Integrity("batch payload attribution is absent".into()))?;
        if batch.subject.is_some()
            || subject.subject.is_none()
            || subject.hash != batch.hash
            || subject.bytes != batch.bytes
            || subject.source != batch.source
            || subject.dataset != batch.dataset
            || subject.retrieved_at != batch.retrieved_at
        {
            return Err(Error::Integrity(
                "batch payload attribution mismatch".into(),
            ));
        }
        if !entries.contains(subject) {
            if self.attribution_count >= MAX_PAYLOADS {
                return Err(Error::Limit(
                    "staged payload attribution count exceeded".into(),
                ));
            }
            entries
                .try_reserve(1)
                .map_err(|_| Error::Limit("batch payload attribution allocation".into()))?;
            entries.push(subject.clone());
            self.attribution_count = self
                .attribution_count
                .checked_add(1)
                .ok_or_else(|| Error::Limit("staged payload attribution count overflow".into()))?;
        }
        Ok(())
    }

    /// Reads one staged payload after checking its content hash and size.
    pub fn read_payload(&self, hash: &str) -> Result<Vec<u8>> {
        let hash = ContentHash::parse(hash)?;
        let reference = self
            .payloads
            .get(hash.as_str())
            .and_then(|values| values.first())
            .ok_or_else(|| Error::NotFound(format!("staged payload {}", hash.as_str())))?;
        read_object(&self.root.join("objects"), &hash, MAX_PAYLOAD_BYTES).and_then(|bytes| {
            if u64::try_from(bytes.len())
                .map_err(|_| Error::Limit("staged payload length".into()))?
                != reference.bytes
            {
                return Err(Error::Integrity("staged payload length mismatch".into()));
            }
            Ok(bytes)
        })
    }

    /// Checks whether a verified payload attribution exists in this staging area.
    pub fn contains(&self, hash: &str) -> Result<bool> {
        let hash = ContentHash::parse(hash)?;
        Ok(self.payloads.contains_key(hash.as_str()))
    }

    /// Lists all distinct staged attributions in the canonical snapshot order.
    pub fn payload_refs(&self) -> Result<Vec<PayloadRef>> {
        let count = self.payloads.values().try_fold(0_usize, |total, entries| {
            total
                .checked_add(entries.len())
                .ok_or_else(|| Error::Limit("staged attribution count".into()))
        })?;
        bounded(count, MAX_PAYLOADS, "staged payload attributions")?;
        let mut references = Vec::with_capacity(count);
        for entries in self.payloads.values() {
            references.extend(entries.iter().cloned());
        }
        references.sort_unstable_by(compare_payload);
        Ok(references)
    }

    fn has_reference(&self, reference: &PayloadRef) -> bool {
        self.payloads
            .get(&reference.hash)
            .is_some_and(|values| values.contains(reference))
    }
}

enum Access {
    ReadOnly,
    ReadWrite(WriteCapability),
}

struct WriteCapability;

/// Only parsed or computed hashes can be used as object path components.
struct ContentHash(String);

impl ContentHash {
    fn parse(value: &str) -> Result<Self> {
        validate_hash(value)?;
        Ok(Self(value.to_owned()))
    }

    fn of(bytes: &[u8]) -> Self {
        Self(sha256(bytes))
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

struct PreparedPayload {
    hash: ContentHash,
    bytes: Vec<u8>,
}

/// Constructed once, without I/O, before publication can perform a mutation.
struct ValidatedDraft {
    snapshot: Snapshot,
    payloads: Vec<PreparedPayload>,
    manifest: Vec<u8>,
    id: ContentHash,
}

struct ValidatedStagedDraft {
    snapshot: Snapshot,
    manifest: Vec<u8>,
    id: ContentHash,
}

impl ValidatedStagedDraft {
    fn new(mut snapshot: Snapshot, stage: &StagingStore) -> Result<Self> {
        validate_bounds(&snapshot)?;
        canonicalize(&mut snapshot);
        validate_snapshot(&snapshot)?;
        let mut total = 0_u64;
        let mut previous: Option<&str> = None;
        for reference in &snapshot.payloads {
            if !stage.has_reference(reference) {
                return Err(Error::Integrity(
                    "snapshot payload reference is absent from stage".into(),
                ));
            }
            if previous != Some(reference.hash.as_str()) {
                total = total
                    .checked_add(reference.bytes)
                    .ok_or_else(|| Error::Limit("staged snapshot byte total".into()))?;
                if total > MAX_STAGED_SNAPSHOT_BYTES {
                    return Err(Error::Limit("staged snapshot exceeds 64 GiB".into()));
                }
                previous = Some(&reference.hash);
            }
        }
        let manifest = encode_manifest(&snapshot)?;
        validate_manifest_size(&manifest)?;
        let id = ContentHash::of(&manifest);
        Ok(Self {
            snapshot,
            manifest,
            id,
        })
    }
}

#[derive(Deserialize, Serialize)]
struct FailureRecord {
    schema_version: u32,
    producer_version: String,
    kind: String,
    as_of: String,
    captured_at: String,
    policy_hash: String,
    reason: String,
    payloads: Vec<PayloadRef>,
    attempts: Vec<FetchAttempt>,
    gaps: Vec<Gap>,
}

struct ValidatedFailure {
    payloads: Vec<RawPayload>,
    manifest: Vec<u8>,
    id: ContentHash,
}

impl ValidatedFailure {
    fn new(mut failure: FailedRefresh) -> Result<Self> {
        validate_raw_bounds(&failure.payloads)?;
        validate_fetch_metadata(&failure.attempts, &failure.gaps)?;
        date(&failure.as_of)?;
        timestamp(&failure.captured_at)?;
        validate_hash(&failure.policy_hash)?;
        text(&failure.reason, MAX_TEXT, false, "refresh failure reason")?;
        failure
            .payloads
            .sort_unstable_by(|a, b| compare_payload(&a.reference, &b.reference));
        failure.attempts.sort_unstable_by(compare_attempt);
        failure.gaps.sort_unstable();
        failure.gaps.dedup();
        let record = failure_record(&failure)?;
        validate_attribution_graph(&record.payloads, &record.attempts, &record.policy_hash)?;
        validate_unique_evidence(&record.payloads, &record.attempts, &record.gaps)?;
        for raw in &failure.payloads {
            if sha256(&raw.bytes) != raw.reference.hash {
                return Err(Error::Integrity("failure payload hash mismatch".into()));
            }
        }
        let manifest = encode_manifest(&record)?;
        validate_manifest_size(&manifest)?;
        Ok(Self {
            payloads: failure.payloads,
            id: ContentHash::of(&manifest),
            manifest,
        })
    }
}

fn failure_record(failure: &FailedRefresh) -> Result<FailureRecord> {
    let mut payloads = Vec::new();
    reserve(&mut payloads, failure.payloads.len())?;
    for payload in &failure.payloads {
        payloads.push(payload.reference.clone());
    }
    Ok(FailureRecord {
        schema_version: SCHEMA_VERSION,
        producer_version: crate::ENGINE_VERSION.into(),
        kind: "blocked_refresh".into(),
        as_of: failure.as_of.clone(),
        captured_at: failure.captured_at.clone(),
        policy_hash: failure.policy_hash.clone(),
        reason: failure.reason.clone(),
        payloads,
        attempts: failure.attempts.clone(),
        gaps: failure.gaps.clone(),
    })
}

impl ValidatedDraft {
    fn new(mut draft: SnapshotDraft) -> Result<Self> {
        validate_bounds(&draft.snapshot)?;
        validate_raw_bounds(&draft.payloads)?;
        canonicalize(&mut draft.snapshot);
        draft
            .payloads
            .sort_unstable_by(|a, b| compare_payload(&a.reference, &b.reference));
        validate_snapshot(&draft.snapshot)?;
        validate_raw_references(&draft.snapshot, &draft.payloads)?;
        let manifest = encode_manifest(&draft.snapshot)?;
        validate_manifest_size(&manifest)?;
        let id = ContentHash::of(&manifest);
        let mut payloads = Vec::new();
        reserve(&mut payloads, draft.payloads.len())?;
        for raw in draft.payloads {
            payloads.push(PreparedPayload {
                hash: ContentHash::parse(&raw.reference.hash)?,
                bytes: raw.bytes,
            });
        }
        Ok(Self {
            snapshot: draft.snapshot,
            payloads,
            manifest,
            id,
        })
    }
}

impl Store {
    /// Opens or creates a writable store with strict, synchronous publication.
    pub fn open(root: &Path) -> Result<Self> {
        let capability = WriteCapability;
        let root = prepare_root(root, &capability)?;
        let database = root.join("index.sqlite3");
        reject_existing_non_file(&database)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
        let mut connection = Connection::open_with_flags(database, flags)?;
        configure_writer(&mut connection, &capability)?;
        ensure_projection_migration(&root, &mut connection)?;
        sync_directory(&root, &capability)?;
        Ok(Self {
            root,
            connection,
            access: Access::ReadWrite(capability),
        })
    }

    /// Opens an existing rollback-journal store without creating files or schema.
    pub fn open_read_only(root: &Path) -> Result<Self> {
        require_directory(root)?;
        let root = fs::canonicalize(root)?;
        require_directory(&root.join("payloads"))?;
        require_directory(&root.join("manifests"))?;
        let database = root.join("index.sqlite3");
        validate_read_only_header(&database)?;
        let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "query_only", "ON")?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        validate_database_version(&connection)?;
        Ok(Self {
            root,
            connection,
            access: Access::ReadOnly,
        })
    }

    /// Creates a disk-backed staging area for one source capture.
    pub fn begin_stage(&self) -> Result<StagingStore> {
        let capability = match &self.access {
            Access::ReadWrite(capability) => capability,
            Access::ReadOnly => return Err(Error::Invalid("store is read-only".into())),
        };
        let staging = self.root.join("staging");
        match fs::create_dir(&staging) {
            Ok(()) => sync_directory(&self.root, capability)?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                require_directory(&staging)?
            }
            Err(error) => return Err(Error::Io(error)),
        }
        let mut stage_root = None;
        for _attempt in 0..MAX_TEMP_ATTEMPTS {
            let id = next_temporary_sequence()?;
            let candidate = staging.join(format!("{}-{id}", std::process::id()));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    stage_root = Some(candidate);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(Error::Io(error)),
            }
        }
        let stage_root =
            stage_root.ok_or_else(|| Error::Limit("staging directory attempts".into()))?;
        let objects = stage_root.join("objects");
        fs::create_dir(&objects)?;
        sync_directory(&objects, capability)?;
        sync_directory(&stage_root, capability)?;
        sync_directory(&staging, capability)?;
        Ok(StagingStore {
            root: stage_root,
            archive: self.root.clone(),
            payloads: BTreeMap::new(),
            unique_bytes: 0,
            attribution_count: 0,
        })
    }

    /// Publishes only after all evidence and the manifest are validated and synced.
    pub fn publish(&mut self, draft: SnapshotDraft) -> Result<String> {
        let capability = match &self.access {
            Access::ReadWrite(capability) => capability,
            Access::ReadOnly => return Err(Error::Invalid("store is read-only".into())),
        };
        let prepared = ValidatedDraft::new(draft)?;
        for payload in &prepared.payloads {
            write_object(
                &self.root.join("payloads"),
                &payload.hash,
                &payload.bytes,
                capability,
            )?;
        }
        write_object(
            &self.root.join("manifests"),
            &prepared.id,
            &prepared.manifest,
            capability,
        )?;
        index_snapshot(&mut self.connection, &prepared, capability)?;
        sync_directory(&self.root, capability)?;
        Ok(prepared.id.0)
    }

    /// Publishes a validated snapshot using payloads already captured in a stage.
    /// It reads and transfers one bounded payload at a time, then commits the index.
    pub fn publish_staged(&mut self, snapshot: Snapshot, stage: &StagingStore) -> Result<String> {
        let capability = match &self.access {
            Access::ReadWrite(capability) => capability,
            Access::ReadOnly => return Err(Error::Invalid("store is read-only".into())),
        };
        let prepared = ValidatedStagedDraft::new(snapshot, stage)?;
        let mut previous_hash: Option<&str> = None;
        let mut wrote_payloads = false;
        for reference in &prepared.snapshot.payloads {
            if previous_hash == Some(reference.hash.as_str()) {
                continue;
            }
            let hash = ContentHash::parse(&reference.hash)?;
            wrote_payloads |= store_staged_object(&self.root, stage, &hash, capability)?;
            previous_hash = Some(&reference.hash);
        }
        if wrote_payloads {
            sync_directory(&self.root.join("payloads"), capability)?;
        }
        write_object(
            &self.root.join("manifests"),
            &prepared.id,
            &prepared.manifest,
            capability,
        )?;
        index_staged_snapshot(&mut self.connection, &prepared, capability)?;
        sync_directory(&self.root, capability)?;
        Ok(prepared.id.0)
    }

    /// Publishes a local derived snapshot while reusing the exact parent's raw
    /// payload references. No payload bytes are copied or rewritten.
    pub fn publish_derived_from(
        &mut self,
        parent_id: &str,
        mut snapshot: Snapshot,
    ) -> Result<String> {
        let capability = match &self.access {
            Access::ReadWrite(capability) => capability,
            Access::ReadOnly => return Err(Error::Invalid("store is read-only".into())),
        };
        let parent = self.verify_manifest(parent_id)?;
        if snapshot.payloads != parent.payloads {
            return Err(Error::Integrity(
                "derived snapshot must reuse the parent's exact payload references".into(),
            ));
        }
        snapshot.derived_from_snapshot = Some(parent_id.into());
        validate_bounds(&snapshot)?;
        canonicalize(&mut snapshot);
        validate_snapshot(&snapshot)?;
        verify_payload_files(&self.root, &snapshot.payloads)?;
        let manifest = encode_manifest(&snapshot)?;
        validate_manifest_size(&manifest)?;
        let id = ContentHash::parse(&sha256(&manifest))?;
        write_object(&self.root.join("manifests"), &id, &manifest, capability)?;
        index_snapshot_parts(&mut self.connection, &snapshot, &manifest, &id)?;
        sync_directory(&self.root, capability)?;
        Ok(id.0)
    }

    /// Keeps all parent receipts and adds verified annual or quarterly primary documents.
    pub fn publish_sec_filing_supplement(
        &mut self,
        parent_id: &str,
        mut snapshot: Snapshot,
        stage: &StagingStore,
    ) -> Result<String> {
        let capability = match &self.access {
            Access::ReadWrite(capability) => capability,
            Access::ReadOnly => return Err(Error::Invalid("store is read-only".into())),
        };
        let parent = self.verify_manifest(parent_id)?;
        let original = parent.payloads.iter().collect::<BTreeSet<_>>();
        let current = snapshot.payloads.iter().collect::<BTreeSet<_>>();
        if !original.is_subset(&current)
            || snapshot.as_of != parent.as_of
            || snapshot.policy_hash != parent.policy_hash
            || snapshot.issuers != parent.issuers
            || snapshot.securities != parent.securities
            || snapshot.universe != parent.universe
            || snapshot.macro_series != parent.macro_series
            || snapshot.financial_basis != parent.financial_basis
            || snapshot.mode != parent.mode
            || !snapshot.attempts.starts_with(&parent.attempts)
            || !snapshot.gaps.starts_with(&parent.gaps)
        {
            return Err(Error::Integrity(
                "SEC filing supplement changed parent facts or receipts".into(),
            ));
        }
        let supplemental: Vec<_> = current.difference(&original).copied().collect();
        for reference in &supplemental {
            if !(filing_receipt_matches(reference, &parent)
                || xom_predecessor_receipt_matches(reference, &parent))
                || !stage.has_reference(reference)
            {
                return Err(Error::Integrity(
                    "unstaged or invalid SEC filing receipt".into(),
                ));
            }
        }
        let unique_new_hashes: BTreeSet<&str> = supplemental
            .iter()
            .map(|reference| reference.hash.as_str())
            .collect();
        let new_hashes = unique_new_hashes
            .into_iter()
            .map(ContentHash::parse)
            .collect::<Result<Vec<_>>>()?;
        snapshot.derived_from_snapshot = Some(parent_id.into());
        validate_bounds(&snapshot)?;
        canonicalize(&mut snapshot);
        validate_snapshot(&snapshot)?;
        let manifest = encode_manifest(&snapshot)?;
        validate_manifest_size(&manifest)?;
        verify_payload_files(&self.root, &parent.payloads)?;
        let mut wrote_payloads = false;
        for hash in &new_hashes {
            wrote_payloads |= store_staged_object(&self.root, stage, hash, capability)?;
        }
        if wrote_payloads {
            sync_directory(&self.root.join("payloads"), capability)?;
        }
        let id = ContentHash::parse(&sha256(&manifest))?;
        write_object(&self.root.join("manifests"), &id, &manifest, capability)?;
        index_snapshot_parts(&mut self.connection, &snapshot, &manifest, &id)?;
        sync_directory(&self.root, capability)?;
        Ok(id.0)
    }

    /// Archives a blocked refresh without adding it to the publication index.
    pub fn record_failure(&mut self, failure: FailedRefresh) -> Result<String> {
        let capability = match &self.access {
            Access::ReadWrite(capability) => capability,
            Access::ReadOnly => return Err(Error::Invalid("store is read-only".into())),
        };
        let prepared = ValidatedFailure::new(failure)?;
        for payload in &prepared.payloads {
            let hash = ContentHash::parse(&payload.reference.hash)?;
            write_object(
                &self.root.join("payloads"),
                &hash,
                &payload.bytes,
                capability,
            )?;
        }
        let directory = self.root.join("failures");
        let destination = directory.join(format!("{}.json", prepared.id.as_str()));
        write_immutable_at(
            &directory,
            &destination,
            &prepared.manifest,
            capability,
            true,
            true,
        )?;
        sync_directory(&self.root, capability)?;
        Ok(prepared.id.0)
    }

    /// Archives a blocked staged acquisition without loading all source bytes into memory.
    pub fn record_staged_failure(
        &mut self,
        failure: FailedRefresh,
        stage: &StagingStore,
    ) -> Result<String> {
        let capability = match &self.access {
            Access::ReadWrite(capability) => capability,
            Access::ReadOnly => return Err(Error::Invalid("store is read-only".into())),
        };
        if !failure.payloads.is_empty() {
            return Err(Error::Invalid(
                "staged failure metadata must not duplicate payload bytes".into(),
            ));
        }
        date(&failure.as_of)?;
        timestamp(&failure.captured_at)?;
        validate_hash(&failure.policy_hash)?;
        text(&failure.reason, MAX_TEXT, false, "refresh failure reason")?;
        validate_fetch_metadata(&failure.attempts, &failure.gaps)?;
        let mut record = failure_record(&failure)?;
        record.payloads = stage.payload_refs()?;
        record.attempts.sort_unstable_by(compare_attempt);
        record.gaps.sort_unstable();
        record.gaps.dedup();
        validate_attribution_graph(&record.payloads, &record.attempts, &record.policy_hash)?;
        validate_unique_evidence(&record.payloads, &record.attempts, &record.gaps)?;
        let manifest = encode_manifest(&record)?;
        validate_manifest_size(&manifest)?;
        let id = ContentHash::of(&manifest);
        let mut previous_hash: Option<&str> = None;
        for reference in &record.payloads {
            if previous_hash == Some(reference.hash.as_str()) {
                continue;
            }
            let bytes = stage.read_payload(&reference.hash)?;
            write_object(
                &self.root.join("payloads"),
                &ContentHash::parse(&reference.hash)?,
                &bytes,
                capability,
            )?;
            previous_hash = Some(&reference.hash);
        }
        let directory = self.root.join("failures");
        let destination = directory.join(format!("{}.json", id.as_str()));
        write_immutable_at(&directory, &destination, &manifest, capability, true, true)?;
        sync_directory(&self.root, capability)?;
        Ok(id.0)
    }

    /// Returns a verified snapshot; loading never bypasses integrity checks.
    pub fn load(&self, snapshot_id: &str) -> Result<Snapshot> {
        self.verify(snapshot_id)
    }

    /// Reads a raw payload by its validated content hash and verifies its bytes.
    pub fn payload_bytes(&self, hash: &str) -> Result<Vec<u8>> {
        read_archived_payload(&self.root, hash)
    }

    /// Checks publication, canonical identity, attribution, and every payload hash.
    pub fn verify(&self, snapshot_id: &str) -> Result<Snapshot> {
        let snapshot = self.verify_manifest(snapshot_id)?;
        verify_payload_files(&self.root, &snapshot.payloads)?;
        Ok(snapshot)
    }

    /// Checks the published manifest and its attributions without reading raw payloads.
    pub fn verify_manifest(&self, snapshot_id: &str) -> Result<Snapshot> {
        let id = ContentHash::parse(snapshot_id)?;
        let index = read_index(&self.connection, &id)?;
        let bytes = read_object(&self.root.join("manifests"), &id, MAX_MANIFEST_BYTES)?;
        let mut snapshot: Snapshot = serde_json::from_slice(&bytes)?;
        validate_bounds(&snapshot)?;
        canonicalize(&mut snapshot);
        validate_snapshot(&snapshot)?;
        if encode_manifest(&snapshot)? != bytes {
            return Err(Error::Integrity("manifest is not canonical".into()));
        }
        index.check(&snapshot, bytes.len())?;
        verify_sec_fact_index(&self.connection, &snapshot, &id)?;
        if database_version(&self.connection)? >= 3 {
            verify_security_observation_index(&self.connection, &snapshot, &id)?;
            verify_split_index(&self.connection, &snapshot, &id)?;
            verify_gap_index(&self.connection, &snapshot, &id)?;
        }
        Ok(snapshot)
    }

    /// Number of source-preserving SEC financial rows indexed for one snapshot.
    pub fn sec_financial_fact_count(&self, snapshot_id: &str) -> Result<u64> {
        let id = ContentHash::parse(snapshot_id)?;
        read_index(&self.connection, &id)?;
        if database_version(&self.connection)? == 1 {
            return Ok(0);
        }
        let count: i64 = self.connection.query_row(
            "SELECT count(*) FROM sec_financial_facts WHERE snapshot_id = ?1",
            [id.as_str()],
            |row| row.get(0),
        )?;
        u64::try_from(count).map_err(|_| Error::Integrity("negative SEC fact count".into()))
    }

    /// Number of per-security price, split coverage, and issuer status rows.
    pub fn security_observation_count(&self, snapshot_id: &str) -> Result<u64> {
        self.indexed_count(snapshot_id, "security_observations")
    }

    /// Number of issuer split events indexed with their raw observations.
    pub fn security_split_count(&self, snapshot_id: &str) -> Result<u64> {
        self.indexed_count(snapshot_id, "security_splits")
    }

    /// Number of typed missing/conflict gaps indexed for a snapshot.
    pub fn snapshot_gap_count(&self, snapshot_id: &str) -> Result<u64> {
        self.indexed_count(snapshot_id, "snapshot_gaps")
    }

    fn indexed_count(&self, snapshot_id: &str, table: &str) -> Result<u64> {
        let id = ContentHash::parse(snapshot_id)?;
        read_index(&self.connection, &id)?;
        if database_version(&self.connection)? < 3 {
            return Ok(0);
        }
        let sql = match table {
            "security_observations" | "security_splits" | "snapshot_gaps" => {
                format!("SELECT count(*) FROM {table} WHERE snapshot_id=?1")
            }
            _ => return Err(Error::Invalid("unsupported index table".into())),
        };
        let count: i64 = self
            .connection
            .query_row(&sql, [id.as_str()], |row| row.get(0))?;
        u64::try_from(count).map_err(|_| Error::Integrity("negative index count".into()))
    }

    pub(crate) fn latest_live_snapshot(&self) -> Result<Option<String>> {
        let mut statement = self.connection.prepare(
            "SELECT id FROM snapshots WHERE mode = 'live' ORDER BY captured_at DESC, id ASC LIMIT 1",
        )?;
        let mut rows = statement.query([])?;
        rows.next()?
            .map(|row| row.get(0).map_err(Error::from))
            .transpose()
    }

    /// Lists at most 10,000 IDs by capture timestamp, then ID, deterministically.
    pub fn list(&self, limit: usize) -> Result<Vec<String>> {
        bounded(limit, MAX_LIST, "snapshot listing")?;
        let sql_limit = i64::try_from(limit).map_err(|_| Error::Limit("listing limit".into()))?;
        let mut statement = self
            .connection
            .prepare("SELECT id FROM snapshots ORDER BY captured_at DESC, id ASC LIMIT ?1")?;
        let rows = statement.query_map([sql_limit], |row| row.get::<_, String>(0))?;
        let mut ids = Vec::new();
        reserve(&mut ids, limit)?;
        for row in rows.take(limit) {
            let id = row?;
            validate_hash(&id)?;
            ids.push(id);
        }
        Ok(ids)
    }
}

fn filing_receipt_matches(reference: &PayloadRef, parent: &Snapshot) -> bool {
    let Some(issuer) = parent
        .issuers
        .iter()
        .find(|issuer| reference.subject.as_deref() == Some(issuer.id.as_str()))
    else {
        return false;
    };
    let Some(cik) = issuer.cik.as_deref() else {
        return false;
    };
    issuer.filings.iter().any(|filing| {
        filing_matches_dataset(&filing.form, &reference.dataset)
            && filing.filing_date <= parent.as_of
            && reference.source
                == format!(
                    "sec/Archives/edgar/data/{}/{}/{}",
                    cik.trim_start_matches('0'),
                    filing.accession.replace('-', ""),
                    filing.primary_document,
                )
    })
}

fn xom_predecessor_receipt_matches(reference: &PayloadRef, snapshot: &Snapshot) -> bool {
    let cik = crate::sources::XOM_PREDECESSOR_CIK;
    if reference.subject.as_deref() != Some(format!("cik:{cik}").as_str()) {
        return false;
    }
    let path = match reference.dataset {
        Dataset::SecCompanyFacts => "api/xbrl/companyfacts",
        Dataset::SecSubmissions => "submissions",
        _ => return false,
    };
    reference.source == format!("sec/{path}/CIK{cik}.json")
        && crate::sources::has_xom_successor_quarter(snapshot)
}

fn filing_matches_dataset(form: &str, dataset: &Dataset) -> bool {
    match dataset {
        Dataset::AnnualReport => matches!(form, "10-K" | "20-F" | "40-F"),
        Dataset::AnnualReportAmendment => matches!(form, "10-K/A" | "20-F/A" | "40-F/A"),
        Dataset::QuarterlyReport => matches!(form, "10-Q" | "10-Q/A"),
        _ => false,
    }
}

fn store_staged_object(
    root: &Path,
    stage: &StagingStore,
    hash: &ContentHash,
    capability: &WriteCapability,
) -> Result<bool> {
    let bytes = stage.read_payload(hash.as_str())?;
    let directory = root.join("payloads");
    require_directory(&directory)?;
    let destination = directory.join(hash.as_str());
    let staged = stage.root.join("objects").join(hash.as_str());
    match fs::hard_link(staged, &destination) {
        Ok(()) => {
            File::open(&destination)?.sync_all()?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            existing_object_matches(&destination, &bytes)?;
            Ok(false)
        }
        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
            write_object_unsynced(&directory, hash, &bytes, capability)
        }
        Err(error) => Err(error.into()),
    }
}

fn reserve<T>(values: &mut Vec<T>, additional: usize) -> Result<()> {
    values
        .try_reserve_exact(additional)
        .map_err(|_| Error::Limit("allocation failed".into()))
}

fn bounded(length: usize, maximum: usize, label: &str) -> Result<()> {
    if length > maximum {
        return Err(Error::Limit(format!("{label} exceeds {maximum}")));
    }
    Ok(())
}

fn text(value: &str, maximum: usize, allow_empty: bool, label: &str) -> Result<()> {
    bounded(value.len(), maximum, label)?;
    if value.contains('\0') || (!allow_empty && value.trim().is_empty()) {
        return Err(Error::Invalid(format!("invalid {label}")));
    }
    Ok(())
}

fn identifier(value: &str) -> Result<()> {
    text(value, MAX_IDENTIFIER, false, "identifier")?;
    if matches!(value, "." | "..")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
    {
        return Err(Error::Invalid("invalid identifier characters".into()));
    }
    Ok(())
}

fn optional_identifier(value: Option<&str>) -> Result<()> {
    match value {
        Some(value) => identifier(value),
        None => Ok(()),
    }
}

fn date(value: &str) -> Result<()> {
    if value.len() != 10 {
        return Err(Error::Invalid("date must be YYYY-MM-DD".into()));
    }
    validate_date(value)
}

fn timestamp(value: &str) -> Result<()> {
    text(value, 40, false, "timestamp")?;
    validate_timestamp(value)
}

fn validate_bounds(snapshot: &Snapshot) -> Result<()> {
    bounded(snapshot.issuers.len(), MAX_ISSUERS, "issuers")?;
    bounded(snapshot.securities.len(), MAX_SECURITIES, "securities")?;
    bounded(snapshot.payloads.len(), MAX_PAYLOADS, "payloads")?;
    bounded(snapshot.attempts.len(), MAX_ATTEMPTS, "attempts")?;
    bounded(snapshot.gaps.len(), MAX_GAPS, "gaps")?;
    let filing_count = snapshot.issuers.iter().try_fold(0_usize, |total, issuer| {
        total
            .checked_add(issuer.filings.len())
            .ok_or_else(|| Error::Limit("filing evidence count".into()))
    })?;
    bounded(filing_count, MAX_TOTAL_FILINGS, "total filing evidence")?;
    bounded(snapshot.macro_series.len(), MAX_SERIES, "macro series")?;
    bounded(
        snapshot.universe.etf_only.len(),
        MAX_SECURITIES,
        "ETF-only tickers",
    )?;
    bounded(
        snapshot.universe.feed_only.len(),
        MAX_SECURITIES,
        "feed-only tickers",
    )?;
    bounded(
        snapshot.universe.non_equity_positions.len(),
        MAX_SECURITIES,
        "non-equity sponsor positions",
    )?;
    for issuer in &snapshot.issuers {
        identifier(&issuer.id)?;
        bounded(issuer.annuals.len(), MAX_YEARS, "annual records")?;
        bounded(issuer.sec_annuals.len(), MAX_YEARS, "SEC annual records")?;
        for annual in &issuer.annuals {
            bounded(annual.fields.len(), MAX_FIELDS, "annual fields")?;
            date(&annual.period_end)?;
        }
        for annual in &issuer.sec_annuals {
            bounded(annual.fields.len(), MAX_FIELDS, "SEC annual fields")?;
            date(&annual.period_end)?;
        }
    }
    for security in &snapshot.securities {
        identifier(&security.ticker)?;
        bounded(security.splits.len(), MAX_SPLITS, "splits")?;
        for split in &security.splits {
            date(&split.date)?;
        }
    }
    validate_series_bounds(snapshot)
}

fn validate_series_bounds(snapshot: &Snapshot) -> Result<()> {
    for series in &snapshot.macro_series {
        identifier(&series.series_id)?;
        bounded(
            series.observations.len(),
            MAX_DATED_OBSERVATIONS,
            "series observations",
        )?;
        for observation in &series.observations {
            date(&observation.date)?;
        }
    }
    for payload in &snapshot.payloads {
        validate_payload_ref(payload)?;
    }
    validate_fetch_metadata(&snapshot.attempts, &snapshot.gaps)?;
    validate_identifiers(&snapshot.universe.etf_only)?;
    validate_identifiers(&snapshot.universe.feed_only)
}

fn validate_fetch_metadata(attempts: &[FetchAttempt], gaps: &[Gap]) -> Result<()> {
    bounded(attempts.len(), MAX_ATTEMPTS, "attempts")?;
    bounded(gaps.len(), MAX_GAPS, "gaps")?;
    for attempt in attempts {
        text(&attempt.source, MAX_IDENTIFIER, false, "attempt source")?;
        optional_identifier(attempt.subject.as_deref())?;
        text(&attempt.detail, MAX_TEXT, true, "attempt detail")?;
        if let Some(hash) = &attempt.payload_hash {
            validate_hash(hash)?;
        }
    }
    for gap in gaps {
        optional_identifier(gap.subject.as_deref())?;
        identifier(&gap.code)?;
        text(&gap.detail, MAX_TEXT, false, "gap detail")?;
    }
    Ok(())
}

fn validate_identifiers(values: &[String]) -> Result<()> {
    for value in values {
        identifier(value)?;
    }
    Ok(())
}

fn canonicalize(snapshot: &mut Snapshot) {
    snapshot.issuers.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    snapshot
        .securities
        .sort_unstable_by(|a, b| (&a.ticker, &a.issuer_id).cmp(&(&b.ticker, &b.issuer_id)));
    snapshot
        .macro_series
        .sort_unstable_by(|a, b| a.series_id.cmp(&b.series_id));
    snapshot.payloads.sort_unstable_by(compare_payload);
    snapshot.attempts.sort_unstable_by(compare_attempt);
    snapshot.gaps.sort_unstable();
    snapshot.universe.etf_only.sort_unstable();
    snapshot.universe.feed_only.sort_unstable();
    for issuer in &mut snapshot.issuers {
        issuer.filings.sort_unstable_by(|a, b| {
            (&a.filing_date, &a.accession).cmp(&(&b.filing_date, &b.accession))
        });
        issuer.annuals.sort_unstable_by(|a, b| {
            (a.fiscal_year, &a.period_end).cmp(&(b.fiscal_year, &b.period_end))
        });
        for annual in &mut issuer.annuals {
            for observation in annual.fields.values_mut() {
                normalize(observation);
            }
        }
        issuer
            .sec_annuals
            .sort_unstable_by(|a, b| a.period_end.cmp(&b.period_end));
        for sec_annual in &mut issuer.sec_annuals {
            if let Some(balance) = &mut sec_annual.current_balance {
                balance
                    .cover_classes
                    .sort_unstable_by(|a, b| a.member.cmp(&b.member));
                if let Some(parity) = &mut balance.same_economic_claim {
                    parity.members.sort_unstable();
                }
            }
        }
    }
    for security in &mut snapshot.securities {
        normalize(&mut security.price);
        if let Some(history) = &mut security.price_history {
            history
                .daily_endpoints
                .sort_unstable_by(|a, b| a.date.cmp(&b.date));
        }
        security.splits.sort_unstable_by(|a, b| a.date.cmp(&b.date));
        for split in &mut security.splits {
            normalize(&mut split.numerator);
            normalize(&mut split.denominator);
        }
    }
    for series in &mut snapshot.macro_series {
        series
            .observations
            .sort_unstable_by(|a, b| a.date.cmp(&b.date));
        for observation in &mut series.observations {
            normalize(&mut observation.value);
        }
    }
}

fn normalize(observation: &mut Observation) {
    if let Observation::Value { amount, .. } = observation {
        *amount = amount.normalize();
    }
}

fn compare_payload(a: &PayloadRef, b: &PayloadRef) -> Ordering {
    (
        &a.hash,
        &a.source,
        &a.dataset,
        &a.subject,
        &a.retrieved_at,
        a.bytes,
    )
        .cmp(&(
            &b.hash,
            &b.source,
            &b.dataset,
            &b.subject,
            &b.retrieved_at,
            b.bytes,
        ))
}

fn attempt_rank(state: &AttemptState) -> u8 {
    match state {
        AttemptState::Success => 0,
        AttemptState::Failed => 1,
        AttemptState::NotConfigured => 2,
    }
}

fn compare_attempt(a: &FetchAttempt, b: &FetchAttempt) -> Ordering {
    (
        &a.payload_hash,
        &a.source,
        &a.dataset,
        &a.subject,
        attempt_rank(&a.state),
        &a.detail,
    )
        .cmp(&(
            &b.payload_hash,
            &b.source,
            &b.dataset,
            &b.subject,
            attempt_rank(&b.state),
            &b.detail,
        ))
}

fn unique_by<T, F>(items: &[T], equal: F, label: &str) -> Result<()>
where
    F: Fn(&T, &T) -> bool,
{
    for (left, right) in items.iter().zip(items.iter().skip(1)) {
        if equal(left, right) {
            return Err(Error::Invalid(format!("duplicate {label}")));
        }
    }
    Ok(())
}

fn validate_snapshot(snapshot: &Snapshot) -> Result<()> {
    if snapshot.schema_version != SCHEMA_VERSION {
        return Err(Error::Invalid("unsupported snapshot schema".into()));
    }
    if snapshot.securities.is_empty() || snapshot.issuers.is_empty() {
        return Err(Error::Invalid("snapshot universe must not be empty".into()));
    }
    date(&snapshot.as_of)?;
    timestamp(&snapshot.captured_at)?;
    text(
        &snapshot.producer_version,
        MAX_IDENTIFIER,
        false,
        "producer version",
    )?;
    validate_hash(&snapshot.policy_hash)?;
    text(
        &snapshot.universe.source,
        MAX_IDENTIFIER,
        false,
        "universe source",
    )?;
    text(
        &snapshot.universe.cross_check,
        MAX_TEXT,
        false,
        "universe cross-check",
    )?;
    if let Some(count) = snapshot.universe.sponsor_position_count {
        bounded(count, MAX_SECURITIES + MAX_GAPS, "sponsor position rows")?;
        if count < snapshot.universe.non_equity_positions.len() {
            return Err(Error::Integrity(
                "sponsor denominator is smaller than retained non-equity rows".into(),
            ));
        }
    }
    for row in &snapshot.universe.non_equity_positions {
        text(&row.row_id, 128, false, "sponsor row identifier")?;
        text(&row.name, 1_024, false, "sponsor row name")?;
        text(&row.reason, MAX_TEXT, false, "sponsor exclusion reason")?;
        if let Some(ticker) = &row.ticker {
            text(ticker, MAX_IDENTIFIER, false, "sponsor row ticker")?;
        }
    }
    if snapshot.financial_basis.is_none()
        && snapshot
            .issuers
            .iter()
            .any(|issuer| !issuer.sec_annuals.is_empty())
    {
        return Err(Error::Integrity(
            "SEC annual records require an explicit financial basis".into(),
        ));
    }
    if let Some(parent) = &snapshot.derived_from_snapshot {
        validate_hash(parent)?;
    }
    validate_unique_collections(snapshot)?;
    validate_attribution_graph(
        &snapshot.payloads,
        &snapshot.attempts,
        &snapshot.policy_hash,
    )?;
    let validation_index = SnapshotValidationIndex::new(snapshot);
    for issuer in &snapshot.issuers {
        validate_issuer(issuer, snapshot, &validation_index)?;
    }
    for security in &snapshot.securities {
        validate_security(security, snapshot)?;
    }
    validate_macro_series(snapshot)
}

fn validate_unique_collections(snapshot: &Snapshot) -> Result<()> {
    unique_by(&snapshot.issuers, |a, b| a.id == b.id, "issuer ID")?;
    unique_by(&snapshot.securities, |a, b| a.ticker == b.ticker, "ticker")?;
    unique_by(
        &snapshot.macro_series,
        |a, b| a.series_id == b.series_id,
        "macro series",
    )?;
    validate_unique_evidence(&snapshot.payloads, &snapshot.attempts, &snapshot.gaps)?;
    unique_by(
        &snapshot.universe.etf_only,
        |a, b| a == b,
        "ETF-only ticker",
    )?;
    unique_by(
        &snapshot.universe.feed_only,
        |a, b| a == b,
        "feed-only ticker",
    )
}

fn validate_unique_evidence(
    payloads: &[PayloadRef],
    attempts: &[FetchAttempt],
    gaps: &[Gap],
) -> Result<()> {
    unique_by(payloads, |a, b| a == b, "payload attribution")?;
    unique_by(attempts, |a, b| a == b, "fetch attempt")?;
    unique_by(gaps, |a, b| a == b, "gap")
}

fn validate_payload_ref(payload: &PayloadRef) -> Result<()> {
    validate_hash(&payload.hash)?;
    text(&payload.source, MAX_IDENTIFIER, false, "payload source")?;
    optional_identifier(payload.subject.as_deref())?;
    timestamp(&payload.retrieved_at)?;
    if payload.bytes > MAX_PAYLOAD_BYTES {
        return Err(Error::Limit("payload exceeds 32 MiB".into()));
    }
    Ok(())
}

fn add_payload_size(total: u64, bytes: u64) -> Result<u64> {
    let next = total
        .checked_add(bytes)
        .ok_or_else(|| Error::Limit("payload byte total".into()))?;
    if next > MAX_SNAPSHOT_PAYLOAD_BYTES {
        return Err(Error::Limit(format!(
            "snapshot payloads exceed {MAX_SNAPSHOT_PAYLOAD_BYTES} bytes"
        )));
    }
    Ok(next)
}

fn payload_group<'a>(payloads: &'a [PayloadRef], hash: &str) -> Result<&'a [PayloadRef]> {
    let start = payloads.partition_point(|payload| payload.hash.as_str() < hash);
    let end = payloads.partition_point(|payload| payload.hash.as_str() <= hash);
    payloads
        .get(start..end)
        .ok_or_else(|| Error::Integrity("payload range".into()))
}

fn attempt_group<'a>(attempts: &'a [FetchAttempt], hash: &str) -> Result<&'a [FetchAttempt]> {
    let target = Some(hash);
    let start = attempts.partition_point(|attempt| attempt.payload_hash.as_deref() < target);
    let end = attempts.partition_point(|attempt| attempt.payload_hash.as_deref() <= target);
    attempts
        .get(start..end)
        .ok_or_else(|| Error::Integrity("attempt range".into()))
}

struct SnapshotValidationIndex<'a> {
    provisional_gap_issuers: HashSet<&'a str>,
    incomplete_filing_gap_issuers: HashSet<&'a str>,
    issuers_with_securities: HashSet<&'a str>,
}

impl<'a> SnapshotValidationIndex<'a> {
    fn new(snapshot: &'a Snapshot) -> Self {
        let mut provisional_gap_issuers = HashSet::new();
        let mut incomplete_filing_gap_issuers = HashSet::new();
        for gap in &snapshot.gaps {
            if let Some(subject) = gap.subject.as_deref() {
                if gap.code == "provisional_issuer_identity" {
                    provisional_gap_issuers.insert(subject);
                } else if gap.code == "sec_filing_history_incomplete" {
                    incomplete_filing_gap_issuers.insert(subject);
                }
            }
        }
        let issuers_with_securities = snapshot
            .securities
            .iter()
            .map(|security| security.issuer_id.as_str())
            .collect();
        Self {
            provisional_gap_issuers,
            incomplete_filing_gap_issuers,
            issuers_with_securities,
        }
    }
}

fn validate_attribution_graph(
    payloads: &[PayloadRef],
    attempts: &[FetchAttempt],
    policy_hash: &str,
) -> Result<()> {
    let mut total = 0_u64;
    let mut previous_hash: Option<&str> = None;
    let mut policy_count = 0_usize;
    for payload in payloads {
        if previous_hash != Some(payload.hash.as_str()) {
            total = total
                .checked_add(payload.bytes)
                .ok_or_else(|| Error::Limit("staged payload byte total".into()))?;
            if total > MAX_STAGED_SNAPSHOT_BYTES {
                return Err(Error::Limit("snapshot payloads exceed 64 GiB".into()));
            }
            previous_hash = Some(&payload.hash);
        }
        validate_payload_attempt(payload, attempts)?;
        if payload.dataset == Dataset::Policy {
            policy_count = policy_count
                .checked_add(1)
                .ok_or_else(|| Error::Limit("policy count".into()))?;
            if payload.hash != policy_hash || payload.subject.is_some() {
                return Err(Error::Integrity("policy attribution mismatch".into()));
            }
        }
    }
    if policy_count != 1 {
        return Err(Error::Integrity(
            "exactly one policy payload is required".into(),
        ));
    }
    for attempt in attempts {
        validate_attempt(attempt, payloads)?;
    }
    unique_by(
        payloads,
        |a, b| a.hash == b.hash && a.bytes != b.bytes,
        "inconsistent payload size",
    )
}

fn same_attribution(attempt: &FetchAttempt, payload: &PayloadRef) -> bool {
    attempt.payload_hash.as_deref() == Some(payload.hash.as_str())
        && attempt.source == payload.source
        && attempt.dataset == payload.dataset
        && attempt.subject == payload.subject
}

fn validate_payload_attempt(payload: &PayloadRef, attempts: &[FetchAttempt]) -> Result<()> {
    let hash = Some(payload.hash.as_str());
    let start = attempts.partition_point(|attempt| attempt.payload_hash.as_deref() < hash);
    let candidates = attempts
        .get(start..)
        .ok_or_else(|| Error::Integrity("attempt range".into()))?;
    if !candidates
        .iter()
        .take_while(|attempt| attempt.payload_hash.as_deref() == hash)
        .any(|attempt| same_attribution(attempt, payload))
    {
        return Err(Error::Integrity(
            "payload has no matching fetch attribution".into(),
        ));
    }
    Ok(())
}

fn validate_attempt(attempt: &FetchAttempt, payloads: &[PayloadRef]) -> Result<()> {
    match (&attempt.state, &attempt.payload_hash) {
        (AttemptState::Success, None) | (AttemptState::NotConfigured, Some(_)) => {
            return Err(Error::Integrity(
                "fetch outcome and payload disagree".into(),
            ));
        }
        (AttemptState::Failed | AttemptState::NotConfigured, _)
            if attempt.detail.trim().is_empty() =>
        {
            return Err(Error::Invalid(
                "unsuccessful fetch requires a reason".into(),
            ));
        }
        _ => {}
    }
    if let Some(hash) = &attempt.payload_hash
        && !payload_group(payloads, hash)?
            .iter()
            .any(|payload| same_attribution(attempt, payload))
    {
        return Err(Error::Integrity(
            "fetch references an absent or differently attributed payload".into(),
        ));
    }
    Ok(())
}

fn validate_raw_bounds(payloads: &[RawPayload]) -> Result<()> {
    bounded(payloads.len(), MAX_PAYLOADS, "raw payloads")?;
    let mut total = 0_u64;
    for payload in payloads {
        validate_payload_ref(&payload.reference)?;
        let bytes = u64::try_from(payload.bytes.len())
            .map_err(|_| Error::Limit("raw payload length".into()))?;
        if bytes != payload.reference.bytes {
            return Err(Error::Integrity("raw payload length mismatch".into()));
        }
        total = add_payload_size(total, bytes)?;
    }
    Ok(())
}

fn validate_raw_references(snapshot: &Snapshot, raw: &[RawPayload]) -> Result<()> {
    if raw.len() != snapshot.payloads.len() {
        return Err(Error::Integrity(
            "raw payload and manifest attribution counts differ".into(),
        ));
    }
    for (reference, payload) in snapshot.payloads.iter().zip(raw) {
        if reference != &payload.reference || sha256(&payload.bytes) != reference.hash {
            return Err(Error::Integrity(
                "raw payload attribution or hash mismatch".into(),
            ));
        }
    }
    Ok(())
}

fn validate_issuer(
    issuer: &Issuer,
    snapshot: &Snapshot,
    validation_index: &SnapshotValidationIndex<'_>,
) -> Result<()> {
    identifier(&issuer.id)?;
    text(&issuer.name, 1_024, false, "issuer name")?;
    for value in [&issuer.sector, &issuer.industry].into_iter().flatten() {
        text(value, 1_024, false, "issuer classification")?;
    }
    validate_issuer_identity(issuer, snapshot, validation_index)?;
    bounded(issuer.filings.len(), MAX_FILINGS, "issuer filings")?;
    let mut seen_accessions = BTreeSet::new();
    let mut filing_by_accession = HashMap::with_capacity(issuer.filings.len());
    for filing in &issuer.filings {
        if !seen_accessions.insert(filing.accession.as_str()) {
            return Err(Error::Invalid("duplicate filing accession".into()));
        }
        filing_by_accession.insert(filing.accession.as_str(), filing);
        text(&filing.form, 32, false, "filing form")?;
        identifier(&filing.accession)?;
        date(&filing.filing_date)?;
        if let Some(report_date) = &filing.report_date {
            date(report_date)?;
        }
        text(
            &filing.primary_document,
            1_024,
            false,
            "filing primary document",
        )?;
        if let Some(items) = &filing.items {
            text(items, 512, false, "filing items")?;
        }
    }
    if issuer.filing_history_complete == Some(false)
        && !validation_index
            .incomplete_filing_gap_issuers
            .contains(issuer.id.as_str())
    {
        return Err(Error::Integrity(
            "incomplete SEC filing history must have a named gap".into(),
        ));
    }
    unique_by(
        &issuer.annuals,
        |a, b| a.fiscal_year == b.fiscal_year,
        "fiscal year",
    )?;
    for annual in &issuer.annuals {
        validate_annual(annual, issuer, snapshot)?;
    }
    unique_by(
        &issuer.sec_annuals,
        |a, b| a.period_end == b.period_end,
        "SEC annual period end",
    )?;
    for annual in &issuer.sec_annuals {
        validate_sec_annual(annual, issuer, snapshot, &filing_by_accession)?;
    }
    if !validation_index
        .issuers_with_securities
        .contains(issuer.id.as_str())
    {
        return Err(Error::Integrity("issuer has no listed security".into()));
    }
    Ok(())
}

fn validate_sec_annual(
    annual: &crate::model::SecAnnualRecord,
    issuer: &Issuer,
    snapshot: &Snapshot,
    filing_by_accession: &HashMap<&str, &crate::model::FilingEvidence>,
) -> Result<()> {
    if snapshot.financial_basis != Some(crate::model::FinancialBasis::SecCompanyFacts) {
        return Err(Error::Integrity(
            "SEC annual record is outside the declared SEC financial basis".into(),
        ));
    }
    let cik = issuer
        .cik
        .as_deref()
        .ok_or_else(|| Error::Integrity("SEC annual record has no verified issuer CIK".into()))?;
    if issuer.id != format!("cik:{cik}") {
        return Err(Error::Integrity(
            "SEC annual record CIK differs from issuer identity".into(),
        ));
    }
    validate_hash(&annual.payload_hash)?;
    if !payload_group(&snapshot.payloads, &annual.payload_hash)?
        .iter()
        .any(|payload| {
            payload.dataset == Dataset::SecCompanyFacts
                && (payload.subject.as_deref() == Some(issuer.id.as_str())
                    || (cik == crate::sources::XOM_SUCCESSOR_CIK
                        && annual.report_date.as_str() < crate::sources::XOM_SUCCESSION_DATE
                        && annual.filing_date.as_str() < crate::sources::XOM_SUCCESSION_DATE
                        && xom_predecessor_receipt_matches(payload, snapshot)))
                && payload.source == annual.source
                && payload.retrieved_at == annual.retrieved_at
        })
    {
        return Err(Error::Integrity(
            "SEC annual record payload is not attributed to its issuer Company Facts".into(),
        ));
    }
    date(&annual.period_end)?;
    date(&annual.filing_date)?;
    date(&annual.report_date)?;
    timestamp(&annual.retrieved_at)?;
    identifier(&annual.accession)?;
    text(&annual.form, 32, false, "SEC annual form")?;
    text(&annual.source, MAX_IDENTIFIER, false, "SEC annual source")?;
    text(&annual.currency, 16, false, "SEC annual currency")?;
    if !filing_by_accession
        .get(annual.accession.as_str())
        .is_some_and(|filing| {
            filing.form == annual.form
                && filing.filing_date == annual.filing_date
                && filing.report_date.as_deref() == Some(annual.report_date.as_str())
        })
    {
        return Err(Error::Integrity(
            "SEC annual record does not bind to an indexed filing row".into(),
        ));
    }
    validate_sec_fields(&annual.fields)?;
    validate_current_sec_balance(annual, issuer, snapshot, filing_by_accession)?;
    validate_same_accession_share_periods(annual, issuer, snapshot)?;
    Ok(())
}

fn validate_current_sec_balance(
    annual: &crate::model::SecAnnualRecord,
    issuer: &Issuer,
    snapshot: &Snapshot,
    filing_by_accession: &HashMap<&str, &crate::model::FilingEvidence>,
) -> Result<()> {
    let Some(balance) = &annual.current_balance else {
        return Ok(());
    };
    date(&balance.period_end)?;
    date(&balance.filing_date)?;
    identifier(&balance.accession)?;
    if balance.period_end < annual.period_end
        || balance.period_end > balance.filing_date
        || balance.filing_date > snapshot.as_of
        || issuer
            .sec_annuals
            .iter()
            .any(|record| record.period_end > annual.period_end)
        || !issuer.filings.iter().any(|filing| {
            filing.accession == balance.accession
                && filing.form == balance.form
                && filing.filing_date == balance.filing_date
                && filing.report_date.as_deref() == Some(balance.period_end.as_str())
        })
    {
        return Err(Error::Integrity(
            "current SEC balance must bind to an eligible indexed filing on the latest annual"
                .into(),
        ));
    }
    if balance.currency.len() != 3
        || !balance
            .currency
            .bytes()
            .all(|byte| byte.is_ascii_uppercase())
    {
        return Err(Error::Integrity(
            "current SEC balance currency is invalid".into(),
        ));
    }
    let share = balance.fields.get("commonStockSharesOutstanding");
    if let Some(shares_date) = &balance.shares_as_of {
        date(shares_date)?;
        if shares_date < &balance.period_end
            || shares_date > &balance.filing_date
            || !share.is_some_and(|fact| {
                fact.state == SecFactState::Value
                    && fact.unit == "shares"
                    && (fact.concepts == ["EntityCommonStockSharesOutstanding"]
                        || (fact.concepts == ["CommonStockSharesOutstanding"]
                            && shares_date == &balance.period_end))
                    && !fact.locations.is_empty()
                    && fact.amount.is_some_and(|amount| {
                        amount > rust_decimal::Decimal::ZERO && amount.fract().is_zero()
                    })
            })
        {
            return Err(Error::Integrity(
                "current SEC shares lack a valid dated cover or fiscal-end actual issuer share fact".into(),
            ));
        }
    } else if share.is_some_and(|fact| fact.state == SecFactState::Value) {
        return Err(Error::Integrity(
            "current SEC amount for shares requires an observation date".into(),
        ));
    }
    validate_current_sec_classes(balance)?;
    validate_current_inline_evidence(balance, issuer, snapshot, filing_by_accession)?;
    validate_sec_fields(&balance.fields)
}

fn validate_current_sec_classes(balance: &crate::model::SecCurrentBalance) -> Result<()> {
    let classes = &balance.cover_classes;
    bounded(classes.len(), 32, "current SEC share classes")?;
    unique_by(
        classes,
        |left, right| left.member == right.member,
        "current SEC share class member",
    )?;
    let mut seen_tickers = BTreeSet::new();
    for class in classes {
        if let Some(ticker) = class.ticker.as_deref()
            && !seen_tickers.insert(ticker)
        {
            return Err(Error::Invalid(
                "duplicate current SEC share class ticker".into(),
            ));
        }
    }
    for class in classes {
        identifier(&class.member)?;
        date(&class.shares_as_of)?;
        if class.shares_as_of < balance.period_end
            || class.shares_as_of > balance.filing_date
            || class.shares < rust_decimal::Decimal::ZERO
            || !class.shares.fract().is_zero()
            || class.locations.is_empty()
            || class
                .locations
                .iter()
                .any(|location| !location.starts_with("sec-inline:"))
            || class
                .precision
                .as_ref()
                .is_some_and(|precision| precision != "INF" && precision.parse::<i16>().is_err())
            || class.ticker.is_some() != class.title.is_some()
        {
            return Err(Error::Integrity(
                "invalid dated SEC cover class evidence".into(),
            ));
        }
        bounded(
            class.locations.len(),
            MAX_FIELDS,
            "current SEC share class locators",
        )?;
        if let Some(ticker) = &class.ticker {
            identifier(ticker)?;
        }
        if let Some(title) = &class.title {
            text(title, 512, false, "SEC share class title")?;
        }
    }
    if balance.cover_classes_complete
        && !classes.first().is_some_and(|first| {
            classes
                .iter()
                .all(|class| class.shares_as_of == first.shares_as_of)
                && classes
                    .iter()
                    .any(|class| class.is_common && class.ticker.is_some())
        })
    {
        return Err(Error::Integrity(
            "complete SEC class cover lacks a coherent date and listed common class".into(),
        ));
    }
    if let Some(parity) = &balance.same_economic_claim {
        bounded(
            parity.members.len(),
            32,
            "equivalent SEC common-share classes",
        )?;
        unique_by(
            &parity.members,
            |left, right| left == right,
            "equivalent SEC common-share class member",
        )?;
        text(
            &parity.statement,
            650,
            false,
            "SEC common-share economic rights statement",
        )?;
        if !parity.location.starts_with("sec-inline:")
            || parity.members.len() < 2
            || parity.members.iter().any(|member| {
                !classes
                    .iter()
                    .any(|class| &class.member == member && class.is_common)
            })
        {
            return Err(Error::Integrity(
                "SEC economic rights proof must cite distinct filed common-share classes".into(),
            ));
        }
    }
    Ok(())
}

fn validate_current_inline_evidence(
    balance: &crate::model::SecCurrentBalance,
    issuer: &Issuer,
    snapshot: &Snapshot,
    filing_by_accession: &HashMap<&str, &crate::model::FilingEvidence>,
) -> Result<()> {
    let mut hashes = std::collections::BTreeSet::new();
    for location in balance
        .fields
        .values()
        .flat_map(|fact| &fact.locations)
        .chain(
            balance
                .cover_classes
                .iter()
                .flat_map(|class| &class.locations),
        )
        .chain(
            balance
                .same_economic_claim
                .iter()
                .map(|proof| &proof.location),
        )
    {
        let Some(locator) = location.strip_prefix("sec-inline:") else {
            continue;
        };
        let Some((hash, id)) = locator.split_once('#') else {
            return Err(Error::Integrity(
                "inline balance locator lacks a filing hash and element ID".into(),
            ));
        };
        if id.is_empty()
            || id.len() > 120
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(Error::Integrity("invalid inline balance element ID".into()));
        }
        validate_hash(hash)?;
        hashes.insert(hash);
    }
    if hashes.is_empty() {
        return Ok(());
    }
    let cik = issuer
        .cik
        .as_deref()
        .ok_or_else(|| Error::Integrity("inline balance requires verified issuer CIK".into()))?;
    let filing = filing_by_accession
        .get(balance.accession.as_str())
        .copied()
        .ok_or_else(|| Error::Integrity("inline balance lacks an indexed filing".into()))?;
    let dataset = match filing.form.as_str() {
        "10-Q" | "10-Q/A" => Dataset::QuarterlyReport,
        "10-K/A" | "20-F/A" | "40-F/A" => Dataset::AnnualReportAmendment,
        _ => Dataset::AnnualReport,
    };
    let source = format!(
        "sec/Archives/edgar/data/{}/{}/{}",
        cik.trim_start_matches('0'),
        balance.accession.replace('-', ""),
        filing.primary_document
    );
    for hash in hashes {
        let matching_attempts = attempt_group(&snapshot.attempts, hash)?;
        if !payload_group(&snapshot.payloads, hash)?
            .iter()
            .any(|reference| {
                reference.dataset == dataset
                    && reference.subject.as_deref() == Some(&issuer.id)
                    && reference
                        .source
                        .strip_prefix("synthetic:")
                        .map_or(reference.source.as_str(), |value| value)
                        == source
                    && matching_attempts.iter().any(|attempt| {
                        attempt.state == AttemptState::Success
                            && attempt.dataset == dataset
                            && attempt.subject == reference.subject
                            && attempt.source == reference.source
                    })
            })
        {
            return Err(Error::Integrity(
                "inline balance evidence is not attributed to the exact indexed issuer filing"
                    .into(),
            ));
        }
    }
    Ok(())
}

fn validate_sec_fields(
    fields: &std::collections::BTreeMap<String, crate::model::SecFactValue>,
) -> Result<()> {
    bounded(fields.len(), MAX_FIELDS, "SEC statement fields")?;
    for (field, fact) in fields {
        identifier(field)?;
        text(&fact.unit, 64, false, "SEC fact unit")?;
        match (&fact.state, fact.amount, &fact.reason) {
            (SecFactState::Value, Some(_), None) => {}
            (SecFactState::Value, _, _) => {
                return Err(Error::Integrity(
                    "SEC value state requires exactly one amount".into(),
                ));
            }
            (SecFactState::Missing | SecFactState::Conflict, None, Some(reason)) => {
                text(reason, MAX_TEXT, false, "SEC fact reason")?
            }
            _ => {
                return Err(Error::Integrity(
                    "SEC missing/conflict state must have a reason and no amount".into(),
                ));
            }
        }
        bounded(fact.concepts.len(), MAX_FIELDS, "SEC fact concepts")?;
        bounded(fact.locations.len(), MAX_FIELDS, "SEC fact locations")?;
        for value in fact.concepts.iter().chain(&fact.locations) {
            text(value, 2_048, false, "SEC fact source locator")?;
        }
        if let Some(start) = &fact.start_date {
            date(start)?;
        }
    }
    Ok(())
}

fn validate_same_accession_share_periods(
    annual: &crate::model::SecAnnualRecord,
    issuer: &crate::model::Issuer,
    snapshot: &Snapshot,
) -> Result<()> {
    let periods = &annual.same_accession_share_periods;
    if periods.is_empty() {
        return Ok(());
    }
    if periods.len() != 2
        || issuer
            .sec_annuals
            .iter()
            .map(|record| record.period_end.as_str())
            .max()
            != Some(annual.period_end.as_str())
    {
        return Err(Error::Integrity(
            "same-accession share comparison must be one pair on the latest SEC period".into(),
        ));
    }
    if issuer.filings.iter().any(|filing| {
        filing.non_reliance
            && filing.filing_date.as_str() >= annual.filing_date.as_str()
            && filing.filing_date.as_str() <= snapshot.as_of.as_str()
    }) {
        return Err(Error::Integrity(
            "same-accession share comparison is invalid after a non-reliance filing".into(),
        ));
    }
    let prior = periods
        .first()
        .ok_or_else(|| Error::Integrity("same-accession prior share period absent".into()))?;
    let latest = periods
        .get(1)
        .ok_or_else(|| Error::Integrity("same-accession latest share period absent".into()))?;
    let latest_year = annual
        .fiscal_year
        .ok_or_else(|| Error::Integrity("same-accession latest period lacks fiscal year".into()))?;
    let prior_year = latest_year
        .checked_sub(1)
        .ok_or_else(|| Error::Integrity("same-accession fiscal-year underflow".into()))?;
    if prior.fiscal_year != prior_year
        || latest.fiscal_year != latest_year
        || prior.period_end >= latest.period_end
        || latest.period_end != annual.period_end
        || issuer
            .sec_annuals
            .iter()
            .filter(|candidate| {
                candidate.period_end == prior.period_end
                    && candidate.fiscal_year == Some(prior.fiscal_year)
            })
            .count()
            != 1
        || &latest.fact
            != annual
                .fields
                .get("weightedAverageShsOutDil")
                .ok_or_else(|| Error::Integrity("latest diluted shares absent".into()))?
    {
        return Err(Error::Integrity(
            "same-accession share pair does not bind to its latest annual record".into(),
        ));
    }
    let share_concept = ["WeightedAverageNumberOfDilutedSharesOutstanding"];
    for period in periods {
        date(&period.period_end)?;
        date(
            period
                .fact
                .start_date
                .as_deref()
                .ok_or_else(|| Error::Integrity("same-accession share start date absent".into()))?,
        )?;
        match (&period.fact.state, period.fact.amount, &period.fact.reason) {
            (crate::model::SecFactState::Value, Some(amount), None)
                if amount > rust_decimal::Decimal::ZERO => {}
            _ => {
                return Err(Error::Integrity(
                    "same-accession share period must contain a positive exact value".into(),
                ));
            }
        }
        if period.fact.unit != "shares"
            || period.fact.concepts.as_slice() != share_concept
            || period.fact.locations.is_empty()
        {
            return Err(Error::Integrity(
                "same-accession share period has unsupported unit, concept or source locator"
                    .into(),
            ));
        }
        bounded(
            period.fact.locations.len(),
            MAX_FIELDS,
            "share fact locations",
        )?;
        for location in &period.fact.locations {
            text(location, 2_048, false, "share fact source locator")?;
        }
        let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
            .map_err(|_| Error::Invalid("share period date format".into()))?;
        let start = time::Date::parse(
            period.fact.start_date.as_deref().unwrap_or_default(),
            &format,
        )
        .map_err(|_| Error::Integrity("invalid share period start date".into()))?;
        let end = time::Date::parse(&period.period_end, &format)
            .map_err(|_| Error::Integrity("invalid share period end date".into()))?;
        let Some(days) = end.to_julian_day().checked_sub(start.to_julian_day()) else {
            return Err(Error::Integrity("share period duration underflow".into()));
        };
        if !(350..=380).contains(&days) {
            return Err(Error::Integrity(
                "same-accession share period is not an annual duration".into(),
            ));
        }
    }
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|_| Error::Invalid("share period date format".into()))?;
    let prior_to_latest = time::Date::parse(&prior.period_end, &format)
        .map_err(|_| Error::Integrity("invalid prior share period end".into()))?;
    let latest_date = time::Date::parse(&latest.period_end, &format)
        .map_err(|_| Error::Integrity("invalid latest share period end".into()))?;
    let Some(days) = latest_date
        .to_julian_day()
        .checked_sub(prior_to_latest.to_julian_day())
    else {
        return Err(Error::Integrity("share endpoint duration underflow".into()));
    };
    if !(350..=380).contains(&days) {
        return Err(Error::Integrity(
            "same-accession share endpoints are not adjacent annual periods".into(),
        ));
    }
    let prior_end_next_day = prior_to_latest
        .next_day()
        .ok_or_else(|| Error::Integrity("prior share period end overflow".into()))?;
    if latest.fact.start_date.as_deref()
        != Some(
            prior_end_next_day
                .format(&format)
                .map_err(|_| Error::Integrity("prior share period date formatting".into()))?
                .as_str(),
        )
    {
        return Err(Error::Integrity(
            "same-accession share periods are not exactly adjacent".into(),
        ));
    }
    Ok(())
}

fn validate_issuer_identity(
    issuer: &Issuer,
    snapshot: &Snapshot,
    validation_index: &SnapshotValidationIndex<'_>,
) -> Result<()> {
    match &issuer.cik {
        Some(cik) => {
            if cik.len() != 10
                || !cik.bytes().all(|byte| byte.is_ascii_digit())
                || issuer.id != format!("cik:{cik}")
            {
                return Err(Error::Integrity("issuer ID and CIK disagree".into()));
            }
        }
        None => {
            let gap = validation_index
                .provisional_gap_issuers
                .contains(issuer.id.as_str());
            if !issuer.id.starts_with("provisional:") || !gap {
                return Err(Error::Integrity(
                    "missing CIK requires a provisional identity and gap".into(),
                ));
            }
        }
    }
    if let Some(provenance) = &issuer.cik_provenance {
        validate_provenance(provenance)?;
        if issuer.cik.is_none() {
            return Err(Error::Integrity(
                "CIK provenance is present without a verified CIK".into(),
            ));
        }
        let payloads = payload_group(&snapshot.payloads, &provenance.payload_hash)?;
        let matching_attempts = attempt_group(&snapshot.attempts, &provenance.payload_hash)?;
        let attributed = payloads.iter().any(|payload| {
            payload.dataset == Dataset::SecTickerMap
                && payload.subject.is_none()
                && payload.source == provenance.source
                && payload.retrieved_at == provenance.retrieved_at
                && matching_attempts.iter().any(|attempt| {
                    attempt.dataset == Dataset::SecTickerMap
                        && attempt.subject.is_none()
                        && attempt.state == AttemptState::Success
                        && attempt.source == payload.source
                })
        });
        if !attributed {
            return Err(Error::Integrity(
                "CIK provenance has no successful SEC ticker-map payload".into(),
            ));
        }
    }
    Ok(())
}

fn validate_annual(annual: &AnnualRecord, issuer: &Issuer, snapshot: &Snapshot) -> Result<()> {
    if !(1800..=3000).contains(&annual.fiscal_year) {
        return Err(Error::Invalid(
            "fiscal year is outside supported range".into(),
        ));
    }
    text(&annual.currency, 16, false, "annual currency")?;
    date(&annual.period_end)?;
    let context = ObservationContext::Annual {
        issuer: &issuer.id,
        date: &annual.period_end,
    };
    for (field, observation) in &annual.fields {
        identifier(field)?;
        validate_observation(observation, &context, snapshot)?;
    }
    Ok(())
}

fn validate_security(security: &Security, snapshot: &Snapshot) -> Result<()> {
    identifier(&security.issuer_id)?;
    if snapshot
        .issuers
        .binary_search_by(|issuer| issuer.id.cmp(&security.issuer_id))
        .is_err()
    {
        return Err(Error::Integrity(
            "security references an absent issuer".into(),
        ));
    }
    for value in [&security.exchange, &security.share_basis]
        .into_iter()
        .flatten()
    {
        text(value, MAX_TEXT, false, "security metadata")?;
    }
    if let Some(coverage) = &security.split_history_coverage {
        text(
            &coverage.source,
            MAX_IDENTIFIER,
            false,
            "split coverage source",
        )?;
        date(&coverage.through_date)?;
        if let Some(start) = &coverage.from_date {
            date(start)?;
            if start > &coverage.through_date {
                return Err(Error::Invalid("split coverage start follows end".into()));
            }
        }
        if let Some(limitation) = &coverage.limitation {
            text(limitation, MAX_TEXT, false, "split coverage limitation")?;
        }
        if !coverage.complete && coverage.limitation.is_none() {
            return Err(Error::Integrity(
                "incomplete split coverage requires an explicit limitation".into(),
            ));
        }
        if coverage.complete && coverage.from_date.is_none() {
            return Err(Error::Integrity(
                "complete split coverage requires a declared start date".into(),
            ));
        }
    }
    if let Some(value) = &security.price_date {
        date(value)?;
    }
    if let Some(override_basis) = &security.share_basis_override {
        validate_share_basis_override(override_basis, security, snapshot)?;
    }
    if let Some(history) = &security.price_history {
        // Two daily timing windows (14 calendar days current + 21 calendar days prior year)
        // yield at most 37 calendar days (~27 trading sessions); bound cleanly at 40.
        bounded(history.daily_endpoints.len(), 40, "daily timing anchors")?;
        unique_by(
            &history.daily_endpoints,
            |left, right| left.date == right.date,
            "daily timing anchor date",
        )?;
        for anchor in &history.daily_endpoints {
            date(&anchor.date)?;
            validate_hash(&anchor.payload_hash)?;
            if anchor.date > snapshot.as_of
                || anchor.split_adjusted_close <= rust_decimal::Decimal::ZERO
                || !history.payload_hashes.contains(&anchor.payload_hash)
                || !payload_group(&snapshot.payloads, &anchor.payload_hash)?
                    .iter()
                    .any(|reference| {
                        reference.dataset == Dataset::Prices
                            && matches!(
                                reference.source.as_str(),
                                "alpaca:historical_sip" | "synthetic:alpaca:historical_sip"
                            )
                            && reference
                                .subject
                                .as_deref()
                                .is_some_and(|subject| subject.starts_with("daily_endpoint:split:"))
                    })
            {
                return Err(Error::Integrity(
                    "daily timing anchor lacks attributable split-adjusted price evidence".into(),
                ));
            }
        }
    }
    let context = ObservationContext::Price {
        ticker: &security.ticker,
        date: security.price_date.as_deref(),
    };
    validate_observation(&security.price, &context, snapshot)?;
    unique_by(&security.splits, |a, b| a.date == b.date, "split date")?;
    for split in &security.splits {
        let context = ObservationContext::Split {
            ticker: &security.ticker,
            date: &split.date,
        };
        validate_observation(&split.numerator, &context, snapshot)?;
        validate_observation(&split.denominator, &context, snapshot)?;
        for value in [&split.numerator, &split.denominator] {
            if value
                .amount()
                .is_some_and(|amount| amount <= rust_decimal::Decimal::ZERO)
            {
                return Err(Error::Invalid("split ratio must be positive".into()));
            }
        }
    }
    Ok(())
}

fn validate_share_basis_override(
    metadata: &crate::model::ShareBasisMetadata,
    security: &Security,
    snapshot: &Snapshot,
) -> Result<()> {
    text(&metadata.reason, MAX_TEXT, false, "share-basis rationale")?;
    date(&metadata.price_basis_date)?;
    if metadata.price_basis_date > snapshot.as_of
        || security
            .price_date
            .as_ref()
            .is_some_and(|price_date| metadata.price_basis_date > *price_date)
    {
        return Err(Error::Invalid(
            "share-basis price date is later than its price or snapshot".into(),
        ));
    }
    match &metadata.share_count_basis {
        crate::model::ShareCountBasis::LatestFiscalPeriodEnd => {}
        crate::model::ShareCountBasis::Date(basis_date) => {
            date(basis_date)?;
            if basis_date > &snapshot.as_of || basis_date > &metadata.price_basis_date {
                return Err(Error::Invalid(
                    "share-count basis date is later than the price basis or snapshot".into(),
                ));
            }
        }
    }
    if metadata.class_claim_multiplier <= rust_decimal::Decimal::ZERO {
        return Err(Error::Invalid(
            "class claim multiplier must be positive".into(),
        ));
    }
    if let Some(group) = &metadata.economic_equivalence_group {
        identifier(group)?;
    }
    validate_hash(&metadata.source_hash)?;
    let payloads = payload_group(&snapshot.payloads, &metadata.source_hash)?;
    if !payloads.iter().any(|payload| {
        payload.dataset == Dataset::ShareBasisMetadata
            && payload
                .subject
                .as_deref()
                .is_none_or(|subject| subject == security.ticker)
    }) {
        return Err(Error::Integrity(
            "share-basis metadata does not reference its source payload".into(),
        ));
    }
    Ok(())
}

fn validate_macro_series(snapshot: &Snapshot) -> Result<()> {
    for series in &snapshot.macro_series {
        unique_by(
            &series.observations,
            |a, b| a.date == b.date,
            "macro observation date",
        )?;
        for observation in &series.observations {
            let context = ObservationContext::Macro {
                series: &series.series_id,
                date: &observation.date,
            };
            validate_observation(&observation.value, &context, snapshot)?;
        }
    }
    Ok(())
}

enum ObservationContext<'a> {
    Annual {
        issuer: &'a str,
        date: &'a str,
    },
    Price {
        ticker: &'a str,
        date: Option<&'a str>,
    },
    Split {
        ticker: &'a str,
        date: &'a str,
    },
    Macro {
        series: &'a str,
        date: &'a str,
    },
}

impl ObservationContext<'_> {
    fn date(&self) -> Option<&str> {
        match self {
            Self::Annual { date, .. } | Self::Split { date, .. } | Self::Macro { date, .. } => {
                Some(date)
            }
            Self::Price { date, .. } => *date,
        }
    }

    fn matches(&self, payload: &PayloadRef, snapshot: &Snapshot) -> bool {
        match self {
            Self::Annual { issuer, .. } => {
                matches!(
                    payload.dataset,
                    Dataset::Income | Dataset::Balance | Dataset::CashFlow
                ) && payload.subject.as_deref().is_some_and(|subject| {
                    subject == *issuer || security_belongs_to(snapshot, subject, issuer)
                })
            }
            Self::Price { ticker, .. } => {
                payload.dataset == Dataset::Prices && payload.subject.as_deref() == Some(*ticker)
            }
            Self::Split { ticker, .. } => {
                payload.dataset == Dataset::Splits && payload.subject.as_deref() == Some(*ticker)
            }
            Self::Macro { series, .. } => {
                (matches!(
                    payload.dataset,
                    Dataset::IgYield
                        | Dataset::Cpi
                        | Dataset::TreasuryYield
                        | Dataset::ShillerCape
                        | Dataset::Sp500EarningsYield
                ) && payload.subject.as_deref() == Some(*series))
                    || (*series == "SP500_EARNINGS_YIELD"
                        && payload.dataset == Dataset::ShillerCape
                        && payload.subject.as_deref() == Some("SHILLER_CAPE"))
            }
        }
    }
}

fn security_belongs_to(snapshot: &Snapshot, ticker: &str, issuer: &str) -> bool {
    match snapshot
        .securities
        .binary_search_by(|security| security.ticker.as_str().cmp(ticker))
    {
        Ok(index) => snapshot
            .securities
            .get(index)
            .is_some_and(|security| security.issuer_id == issuer),
        Err(_) => false,
    }
}

fn validate_observation(
    observation: &Observation,
    context: &ObservationContext<'_>,
    snapshot: &Snapshot,
) -> Result<()> {
    let provenance = match observation {
        Observation::Value { provenance, .. } => provenance,
        Observation::Missing { reason } | Observation::NotApplicable { reason } => {
            return text(reason, MAX_TEXT, false, "missing/not-applicable reason");
        }
    };
    validate_provenance(provenance)?;
    if context.date().is_none() || provenance.fiscal_period.as_deref() != context.date() {
        return Err(Error::Integrity(
            "observation period does not match its record".into(),
        ));
    }
    if !payload_group(&snapshot.payloads, &provenance.payload_hash)?
        .iter()
        .any(|payload| {
            payload.source == provenance.source
                && payload.retrieved_at == provenance.retrieved_at
                && context.matches(payload, snapshot)
        })
    {
        return Err(Error::Integrity(
            "numeric provenance has no matching payload attribution".into(),
        ));
    }
    Ok(())
}

fn validate_provenance(provenance: &Provenance) -> Result<()> {
    validate_hash(&provenance.payload_hash)?;
    text(
        &provenance.source,
        MAX_IDENTIFIER,
        false,
        "provenance source",
    )?;
    text(&provenance.location, MAX_TEXT, false, "provenance location")?;
    text(&provenance.unit, MAX_IDENTIFIER, false, "provenance unit")?;
    timestamp(&provenance.retrieved_at)?;
    if let Some(period) = &provenance.fiscal_period {
        date(period)?;
    }
    bounded(
        provenance.transformations.len(),
        MAX_TRANSFORMATIONS,
        "transformations",
    )?;
    for transformation in &provenance.transformations {
        text(transformation, MAX_TEXT, false, "transformation")?;
    }
    Ok(())
}

struct BoundedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let size = self
            .bytes
            .len()
            .checked_add(bytes.len())
            .ok_or_else(|| std::io::Error::other("manifest length overflow"))?;
        if size > self.limit {
            return Err(std::io::Error::other("manifest exceeds size limit"));
        }
        if size > self.bytes.capacity() {
            let doubled = match self.bytes.capacity().checked_mul(2) {
                Some(value) => value,
                None => self.limit,
            };
            let capacity = doubled.max(size).min(self.limit);
            let additional = capacity
                .checked_sub(self.bytes.len())
                .ok_or_else(|| std::io::Error::other("manifest capacity"))?;
            self.bytes
                .try_reserve_exact(additional)
                .map_err(|_| std::io::Error::other("manifest allocation failed"))?;
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn encode_manifest<T: Serialize>(snapshot: &T) -> Result<Vec<u8>> {
    let limit =
        usize::try_from(MAX_MANIFEST_BYTES).map_err(|_| Error::Limit("manifest limit".into()))?;
    let mut buffer = BoundedBuffer {
        bytes: Vec::new(),
        limit,
    };
    match serde_json::to_writer(&mut buffer, snapshot) {
        Ok(()) => Ok(buffer.bytes),
        Err(error) if error.is_io() => Err(Error::Limit(format!(
            "manifest exceeds the {} byte budget after {} bytes ({error})",
            MAX_MANIFEST_BYTES,
            buffer.bytes.len(),
        ))),
        Err(error) => Err(Error::Json(error)),
    }
}

fn validate_manifest_size(manifest: &[u8]) -> Result<()> {
    let bytes =
        u64::try_from(manifest.len()).map_err(|_| Error::Limit("manifest length".into()))?;
    if bytes > MAX_MANIFEST_BYTES {
        return Err(Error::Limit(format!(
            "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    Ok(())
}

fn require_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(Error::Integrity(
            "store directory is not a regular directory".into(),
        ));
    }
    Ok(())
}

fn require_file(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(Error::Integrity(
            "store object is not a regular file".into(),
        ));
    }
    Ok(())
}

fn reject_existing_non_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(Error::Integrity("database is not a regular file".into())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::Io(error)),
    }
}

fn prepare_root(root: &Path, capability: &WriteCapability) -> Result<PathBuf> {
    bounded(
        root.components().count(),
        MAX_PATH_COMPONENTS,
        "store path depth",
    )?;
    fs::create_dir_all(root)?;
    require_directory(root)?;
    let root = fs::canonicalize(root)?;
    bounded(
        root.components().count(),
        MAX_PATH_COMPONENTS,
        "canonical store path depth",
    )?;
    for name in ["payloads", "manifests", "failures"] {
        let directory = root.join(name);
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(Error::Io(error)),
        }
        require_directory(&directory)?;
        sync_directory(&directory, capability)?;
    }
    sync_directory(&root, capability)?;
    if let Some(parent) = root.parent() {
        sync_directory(parent, capability)?;
    }
    Ok(root)
}

fn sync_directory(directory: &Path, _capability: &WriteCapability) -> Result<()> {
    require_directory(directory)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn configure_writer(connection: &mut Connection, _capability: &WriteCapability) -> Result<()> {
    connection.busy_timeout(Duration::from_secs(30))?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    connection.pragma_update(None, "journal_mode", "DELETE")?;
    connection.pragma_update(None, "synchronous", "EXTRA")?;
    connection.pragma_update(None, "cache_size", -65536_i64)?;
    connection.pragma_update(None, "temp_store", "MEMORY")?;
    connection.pragma_update(None, "mmap_size", 268_435_456_i64)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: u32 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != 0 && version != 1 && version != 2 && version != DATABASE_VERSION {
        return Err(Error::Invalid("unsupported store database version".into()));
    }
    transaction.execute_batch(SCHEMA)?;
    if version == 0 {
        transaction.pragma_update(None, "user_version", DATABASE_VERSION)?;
    }
    transaction.commit()?;
    validate_database_version(connection)
}

fn ensure_projection_migration(root: &Path, connection: &mut Connection) -> Result<()> {
    let applied: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM store_migrations WHERE version=3)",
        [],
        |row| row.get(0),
    )?;
    if applied {
        return Ok(());
    }
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let already_applied: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM store_migrations WHERE version=3)",
        [],
        |row| row.get(0),
    )?;
    if already_applied {
        tx.commit()?;
        return Ok(());
    }
    let ids = {
        let mut statement = tx.prepare("SELECT id FROM snapshots ORDER BY id")?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let manifests_dir = root.join("manifests");
    for id_text in ids {
        let id = ContentHash::parse(&id_text)?;
        let bytes = read_object(&manifests_dir, &id, MAX_MANIFEST_BYTES)?;
        let mut snapshot: Snapshot = serde_json::from_slice(&bytes)?;
        validate_bounds(&snapshot)?;
        canonicalize(&mut snapshot);
        validate_snapshot(&snapshot)?;
        if encode_manifest(&snapshot)? != bytes {
            return Err(Error::Integrity(
                "manifest is not canonical during projection migration".into(),
            ));
        }
        index_snapshot_parts_in_tx(&tx, &snapshot, &bytes, &id)?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO store_migrations(version) VALUES (3)",
        [],
    )?;
    tx.pragma_update(None, "user_version", DATABASE_VERSION)?;
    tx.commit()?;
    Ok(())
}

fn validate_database_version(connection: &Connection) -> Result<()> {
    let version = database_version(connection)?;
    if version != 1 && version != 2 && version != DATABASE_VERSION {
        return Err(Error::Invalid("unsupported store database version".into()));
    }
    Ok(())
}

fn database_version(connection: &Connection) -> Result<u32> {
    connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(Error::from)
}

fn validate_read_only_header(database: &Path) -> Result<()> {
    require_file(database)?;
    let mut file = File::open(database)?;
    let mut header = [0_u8; 100];
    file.read_exact(&mut header)?;
    if header.get(..16) != Some(b"SQLite format 3\0")
        || header.get(18) != Some(&1)
        || header.get(19) != Some(&1)
    {
        return Err(Error::Integrity(
            "read-only store requires a SQLite rollback-journal database".into(),
        ));
    }
    Ok(())
}

fn read_regular_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    require_file(path)?;
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    if length > limit {
        return Err(Error::Limit("stored object exceeds size limit".into()));
    }
    let size =
        usize::try_from(length).map_err(|_| Error::Limit("object allocation length".into()))?;
    let mut bytes = Vec::new();
    reserve(&mut bytes, size)?;
    bytes.resize(size, 0);
    file.read_exact(&mut bytes)?;
    let mut extra = [0_u8; 1];
    if file.read(&mut extra)? != 0 {
        return Err(Error::Integrity("object changed while reading".into()));
    }
    Ok(bytes)
}

pub(crate) fn read_archived_payload(root: &Path, hash: &str) -> Result<Vec<u8>> {
    let hash = ContentHash::parse(hash)?;
    read_object(&root.join("payloads"), &hash, MAX_PAYLOAD_BYTES)
}

fn read_object(directory: &Path, hash: &ContentHash, limit: u64) -> Result<Vec<u8>> {
    require_directory(directory)?;
    let bytes = read_regular_file(&directory.join(hash.as_str()), limit)?;
    if sha256(&bytes) != hash.as_str() {
        return Err(Error::Integrity("stored object hash mismatch".into()));
    }
    Ok(bytes)
}

fn verify_payload_files(root: &Path, payloads: &[PayloadRef]) -> Result<()> {
    let mut previous: Option<&str> = None;
    for payload in payloads {
        if previous == Some(payload.hash.as_str()) {
            continue;
        }
        let hash = ContentHash::parse(&payload.hash)?;
        let bytes = read_object(&root.join("payloads"), &hash, MAX_PAYLOAD_BYTES)?;
        let length = u64::try_from(bytes.len())
            .map_err(|_| Error::Limit("payload verification length".into()))?;
        if length != payload.bytes {
            return Err(Error::Integrity("stored payload size mismatch".into()));
        }
        previous = Some(payload.hash.as_str());
    }
    Ok(())
}

fn temporary_file(directory: &Path, _capability: &WriteCapability) -> Result<(PathBuf, File)> {
    for _attempt in 0..MAX_TEMP_ATTEMPTS {
        let sequence = next_temporary_sequence()?;
        let path = directory.join(format!(".pending-{}-{sequence}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(Error::Io(error)),
        }
    }
    Err(Error::Limit("temporary file retry limit".into()))
}

fn next_temporary_sequence() -> Result<u64> {
    for _attempt in 0..MAX_TEMP_ATTEMPTS {
        let current = TEMP_SEQUENCE.load(AtomicOrdering::Relaxed);
        let next = current
            .checked_add(1)
            .ok_or_else(|| Error::Limit("temporary file sequence exhausted".into()))?;
        if TEMP_SEQUENCE
            .compare_exchange(
                current,
                next,
                AtomicOrdering::Relaxed,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
        {
            return Ok(current);
        }
    }
    Err(Error::Limit(
        "temporary file sequence contention limit".into(),
    ))
}

fn existing_object_matches(path: &Path, bytes: &[u8]) -> Result<()> {
    let limit = u64::try_from(bytes.len()).map_err(|_| Error::Limit("object length".into()))?;
    if read_regular_file(path, limit)? != bytes {
        return Err(Error::Integrity(
            "existing content-addressed object differs".into(),
        ));
    }
    Ok(())
}

fn link_object(
    file: &mut File,
    temporary: &Path,
    destination: &Path,
    bytes: &[u8],
    sync_file: bool,
) -> Result<bool> {
    file.write_all(bytes)?;
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)?;
    if sync_file {
        file.sync_all()?;
    }
    match fs::hard_link(temporary, destination) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            existing_object_matches(destination, bytes)?;
            Ok(false)
        }
        Err(error) => Err(Error::Io(error)),
    }
}

fn write_staged_object(directory: &Path, hash: &ContentHash, bytes: &[u8]) -> Result<()> {
    let destination = directory.join(hash.as_str());
    write_immutable_at(
        directory,
        &destination,
        bytes,
        &WriteCapability,
        false,
        false,
    )?;
    Ok(())
}

fn write_object(
    directory: &Path,
    hash: &ContentHash,
    bytes: &[u8],
    capability: &WriteCapability,
) -> Result<()> {
    let destination = directory.join(hash.as_str());
    write_immutable_at(directory, &destination, bytes, capability, true, true)?;
    Ok(())
}

fn write_object_unsynced(
    directory: &Path,
    hash: &ContentHash,
    bytes: &[u8],
    capability: &WriteCapability,
) -> Result<bool> {
    let destination = directory.join(hash.as_str());
    write_immutable_at(directory, &destination, bytes, capability, true, false)
}

fn write_immutable_at(
    directory: &Path,
    destination: &Path,
    bytes: &[u8],
    capability: &WriteCapability,
    sync_file: bool,
    sync_dir: bool,
) -> Result<bool> {
    require_directory(directory)?;
    match fs::symlink_metadata(destination) {
        Ok(_) => {
            existing_object_matches(destination, bytes)?;
            return Ok(false);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::Io(error)),
    }
    let (temporary, mut file) = temporary_file(directory, capability)?;
    let result = link_object(&mut file, &temporary, destination, bytes, sync_file);
    drop(file);
    let cleanup = fs::remove_file(&temporary);
    match (result, cleanup) {
        (Ok(linked), Ok(())) => {
            if linked && sync_dir {
                sync_directory(directory, capability)?;
            }
            Ok(linked)
        }
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(Error::Io(error)),
        (Err(error), Err(cleanup)) => Err(Error::Io(std::io::Error::other(format!(
            "{error}; temporary cleanup failed: {cleanup}"
        )))),
    }
}

struct IndexRecord {
    as_of: String,
    captured_at: String,
    mode: String,
    policy_hash: String,
    manifest_bytes: i64,
}

impl IndexRecord {
    fn check(&self, snapshot: &Snapshot, size: usize) -> Result<()> {
        let size = i64::try_from(size).map_err(|_| Error::Limit("manifest index size".into()))?;
        if self.as_of != snapshot.as_of
            || self.captured_at != snapshot.captured_at
            || self.mode != mode_name(&snapshot.mode)
            || self.policy_hash != snapshot.policy_hash
            || self.manifest_bytes != size
        {
            return Err(Error::Integrity(
                "publication index and manifest disagree".into(),
            ));
        }
        Ok(())
    }
}

fn mode_name(mode: &SnapshotMode) -> &'static str {
    match mode {
        SnapshotMode::Fixture => "fixture",
        SnapshotMode::Live => "live",
    }
}

fn read_index(connection: &Connection, id: &ContentHash) -> Result<IndexRecord> {
    let result = connection.query_row(
        "SELECT as_of, captured_at, mode, policy_hash, manifest_bytes FROM snapshots WHERE id = ?1",
        [id.as_str()],
        |row| Ok(IndexRecord { as_of: row.get(0)?, captured_at: row.get(1)?, mode: row.get(2)?, policy_hash: row.get(3)?, manifest_bytes: row.get(4)? }),
    ).optional()?;
    result.ok_or_else(|| Error::NotFound(format!("published snapshot {}", id.as_str())))
}

fn index_snapshot(
    connection: &mut Connection,
    prepared: &ValidatedDraft,
    _capability: &WriteCapability,
) -> Result<()> {
    index_snapshot_parts(
        connection,
        &prepared.snapshot,
        &prepared.manifest,
        &prepared.id,
    )
}

fn index_staged_snapshot(
    connection: &mut Connection,
    prepared: &ValidatedStagedDraft,
    _capability: &WriteCapability,
) -> Result<()> {
    index_snapshot_parts(
        connection,
        &prepared.snapshot,
        &prepared.manifest,
        &prepared.id,
    )
}

fn index_snapshot_parts(
    connection: &mut Connection,
    snapshot: &Snapshot,
    manifest: &[u8],
    id: &ContentHash,
) -> Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    index_snapshot_parts_in_tx(&transaction, snapshot, manifest, id)?;
    transaction.commit()?;
    Ok(())
}

fn index_snapshot_parts_in_tx(
    transaction: &rusqlite::Transaction<'_>,
    snapshot: &Snapshot,
    manifest: &[u8],
    id: &ContentHash,
) -> Result<()> {
    let size =
        i64::try_from(manifest.len()).map_err(|_| Error::Limit("manifest index length".into()))?;
    let inserted = transaction.execute(
        "INSERT INTO snapshots(id, as_of, captured_at, mode, policy_hash, manifest_bytes) VALUES(?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(id) DO NOTHING",
        params![id.as_str(), snapshot.as_of, snapshot.captured_at,
            mode_name(&snapshot.mode), snapshot.policy_hash, size],
    )?;
    read_index(transaction, id)?.check(snapshot, manifest.len())?;
    if inserted == 0 {
        let migration_v3: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM store_migrations WHERE version=3)",
            [],
            |row| row.get(0),
        )?;
        if migration_v3 {
            return Ok(());
        }
    }
    transaction.execute(
        "DELETE FROM sec_financial_facts WHERE snapshot_id = ?1",
        [id.as_str()],
    )?;
    transaction.execute(
        "DELETE FROM snapshot_gaps WHERE snapshot_id = ?1",
        [id.as_str()],
    )?;
    transaction.execute(
        "DELETE FROM security_splits WHERE snapshot_id = ?1",
        [id.as_str()],
    )?;
    transaction.execute(
        "DELETE FROM security_observations WHERE snapshot_id = ?1",
        [id.as_str()],
    )?;
    index_sec_financial_facts(transaction, snapshot, id)?;
    index_security_observations(transaction, snapshot, id)?;
    index_snapshot_gaps(transaction, snapshot, id)?;
    Ok(())
}

fn index_sec_financial_facts(
    transaction: &rusqlite::Transaction<'_>,
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<()> {
    let rows = sec_financial_fact_rows(snapshot, id)?;
    let mut statement = transaction.prepare(
        "INSERT INTO sec_financial_facts(snapshot_id, issuer_id, ticker, fiscal_year, period_end, field, state, amount, unit, accession, form, filing_date, report_date, source, payload_hash, concepts_json, locations_json, start_date, retrieved_at, reason, transformations_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
    )?;
    for row in rows {
        statement.execute(params![
            row.snapshot_id,
            row.issuer_id,
            row.ticker,
            row.fiscal_year,
            row.period_end,
            row.field,
            row.state,
            row.amount,
            row.unit,
            row.accession,
            row.form,
            row.filing_date,
            row.report_date,
            row.source,
            row.payload_hash,
            row.concepts_json,
            row.locations_json,
            row.start_date,
            row.retrieved_at,
            row.reason,
            row.transformations_json,
        ])?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SecurityObservationIndexRow {
    snapshot_id: String,
    ticker: String,
    issuer_id: String,
    price_state: String,
    price_amount: Option<String>,
    price_unit: Option<String>,
    price_date: Option<String>,
    price_reason: Option<String>,
    price_provenance_json: Option<String>,
    issuer_status: String,
    issuer_reason: String,
    sec_annual_record_count: i64,
    sec_value_field_count: i64,
    sec_missing_field_count: i64,
    sec_conflict_field_count: i64,
    split_coverage_state: String,
    split_coverage_from: Option<String>,
    split_coverage_through: Option<String>,
    split_coverage_source: Option<String>,
    split_coverage_limitation: Option<String>,
    split_event_count: i64,
    selected_annual_count: i64,
    financial_basis: String,
    security_json: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SplitObservationIndexRow {
    snapshot_id: String,
    ticker: String,
    split_date: String,
    numerator_amount: Option<String>,
    numerator_state: String,
    numerator_observation_json: String,
    denominator_amount: Option<String>,
    denominator_state: String,
    denominator_observation_json: String,
    split_json: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SnapshotGapIndexRow {
    snapshot_id: String,
    subject: String,
    dataset: String,
    code: String,
    detail: String,
}

fn observation_state(observation: &Observation) -> &'static str {
    match observation {
        Observation::Value { .. } => "value",
        Observation::Missing { .. } => "missing",
        Observation::NotApplicable { .. } => "not_applicable",
    }
}

fn observation_reason(observation: &Observation) -> Option<String> {
    match observation {
        Observation::Missing { reason } | Observation::NotApplicable { reason } => {
            Some(reason.clone())
        }
        Observation::Value { .. } => None,
    }
}

fn observation_provenance_json(observation: &Observation) -> Result<Option<String>> {
    match observation {
        Observation::Value { provenance, .. } => Ok(Some(serde_json::to_string(provenance)?)),
        Observation::Missing { .. } | Observation::NotApplicable { .. } => Ok(None),
    }
}

fn selected_annual_count(snapshot: &Snapshot, issuer: &Issuer) -> usize {
    if snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts) {
        issuer
            .sec_annuals
            .iter()
            .filter(|annual| annual.fiscal_year.is_some())
            .count()
    } else {
        issuer.annuals.len()
    }
}

fn issuer_sec_status(
    snapshot: &Snapshot,
    issuer: &Issuer,
    sec_gap_by_issuer: &HashMap<&str, String>,
) -> (String, String, usize, usize, usize, usize) {
    let annual_count = issuer.sec_annuals.len();
    let (mut values, mut missing, mut conflicts) = (0_usize, 0_usize, 0_usize);
    for fact in issuer
        .sec_annuals
        .iter()
        .flat_map(|annual| annual.fields.values())
    {
        let counter = match &fact.state {
            SecFactState::Value => &mut values,
            SecFactState::Missing => &mut missing,
            SecFactState::Conflict => &mut conflicts,
        };
        *counter = counter.saturating_add(1);
    }
    let sec_basis = snapshot.financial_basis == Some(crate::model::FinancialBasis::SecCompanyFacts);
    let status = if !sec_basis {
        "not_sec_basis"
    } else if annual_count == 0 {
        "no_sec_annual_periods"
    } else if values == 0 && conflicts > 0 && missing == 0 {
        "conflicts_only"
    } else if values == 0 {
        "no_mapped_values"
    } else if missing > 0 || conflicts > 0 {
        "partial"
    } else {
        "mapped"
    };
    let reason = if !sec_basis {
        "snapshot uses provider-normalized financial basis".to_owned()
    } else if annual_count == 0 {
        sec_gap_by_issuer
            .get(issuer.id.as_str())
            .cloned()
            .unwrap_or_else(|| "no SEC annual records were mapped for this issuer".to_owned())
    } else if values == 0 {
        "SEC annual periods exist, but no usable mapped field values are available".to_owned()
    } else if missing > 0 || conflicts > 0 {
        format!("mapped {values} values; {missing} missing and {conflicts} conflicting fields")
    } else {
        format!("mapped {values} SEC field values")
    };
    (
        status.into(),
        reason,
        annual_count,
        values,
        missing,
        conflicts,
    )
}

fn security_observation_rows(
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<Vec<SecurityObservationIndexRow>> {
    let mut sec_gap_by_issuer: HashMap<&str, String> = HashMap::new();
    for gap in &snapshot.gaps {
        if gap.dataset == Dataset::SecCompanyFacts
            && let Some(subject) = gap.subject.as_deref()
        {
            sec_gap_by_issuer
                .entry(subject)
                .or_insert_with(|| format!("{}: {}", gap.code, gap.detail));
        }
    }
    let mut rows = Vec::new();
    rows.try_reserve_exact(snapshot.securities.len())
        .map_err(|_| Error::Limit("security observation index allocation failed".into()))?;
    for security in &snapshot.securities {
        let issuer = snapshot
            .issuers
            .binary_search_by(|issuer| issuer.id.cmp(&security.issuer_id))
            .ok()
            .and_then(|idx| snapshot.issuers.get(idx))
            .ok_or_else(|| Error::Integrity("indexed security has no issuer".into()))?;
        let (price_amount, price_unit) = match &security.price {
            Observation::Value { amount, provenance } => {
                (Some(amount.to_string()), Some(provenance.unit.clone()))
            }
            Observation::Missing { .. } | Observation::NotApplicable { .. } => (None, None),
        };
        let (
            split_coverage_state,
            split_coverage_from,
            split_coverage_through,
            split_coverage_source,
            split_coverage_limitation,
        ) = match &security.split_history_coverage {
            None => (
                "unknown",
                None,
                None,
                None,
                Some("coverage metadata is absent; event-list presence or absence does not establish complete history".to_owned()),
            ),
            Some(coverage) => (
                if coverage.complete {
                    "complete"
                } else {
                    "incomplete"
                },
                coverage.from_date.clone(),
                Some(coverage.through_date.clone()),
                Some(coverage.source.clone()),
                coverage.limitation.clone(),
            ),
        };
        let (
            issuer_status,
            issuer_reason,
            annual_count,
            value_count,
            missing_count,
            conflict_count,
        ) = issuer_sec_status(snapshot, issuer, &sec_gap_by_issuer);
        rows.push(SecurityObservationIndexRow {
            snapshot_id: id.as_str().to_owned(),
            ticker: security.ticker.clone(),
            issuer_id: security.issuer_id.clone(),
            price_state: observation_state(&security.price).into(),
            price_amount,
            price_unit,
            price_date: security.price_date.clone(),
            price_reason: observation_reason(&security.price),
            price_provenance_json: observation_provenance_json(&security.price)?,
            issuer_status,
            issuer_reason,
            sec_annual_record_count: i64::try_from(annual_count)
                .map_err(|_| Error::Limit("SEC annual count".into()))?,
            sec_value_field_count: i64::try_from(value_count)
                .map_err(|_| Error::Limit("SEC value field count".into()))?,
            sec_missing_field_count: i64::try_from(missing_count)
                .map_err(|_| Error::Limit("SEC missing field count".into()))?,
            sec_conflict_field_count: i64::try_from(conflict_count)
                .map_err(|_| Error::Limit("SEC conflict field count".into()))?,
            split_coverage_state: split_coverage_state.into(),
            split_coverage_from,
            split_coverage_through,
            split_coverage_source,
            split_coverage_limitation,
            split_event_count: i64::try_from(security.splits.len())
                .map_err(|_| Error::Limit("split event count".into()))?,
            selected_annual_count: i64::try_from(selected_annual_count(snapshot, issuer))
                .map_err(|_| Error::Limit("selected annual count".into()))?,
            financial_basis: match snapshot.financial_basis {
                Some(crate::model::FinancialBasis::SecCompanyFacts) => "sec_company_facts".into(),
                None => "provider_normalized".into(),
            },
            security_json: serde_json::to_string(security)?,
        });
    }
    rows.sort_by(|left, right| left.ticker.cmp(&right.ticker));
    Ok(rows)
}

fn split_observation_rows(
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<Vec<SplitObservationIndexRow>> {
    let count = snapshot
        .securities
        .iter()
        .try_fold(0_usize, |total, security| {
            total
                .checked_add(security.splits.len())
                .ok_or_else(|| Error::Limit("split observation count".into()))
        })?;
    bounded(count, MAX_INDEXED_SPLIT_ROWS, "indexed split events")?;
    let mut rows = Vec::new();
    rows.try_reserve_exact(count)
        .map_err(|_| Error::Limit("split observation index allocation failed".into()))?;
    for security in &snapshot.securities {
        for split in &security.splits {
            rows.push(SplitObservationIndexRow {
                snapshot_id: id.as_str().to_owned(),
                ticker: security.ticker.clone(),
                split_date: split.date.clone(),
                numerator_amount: split.numerator.amount().map(|amount| amount.to_string()),
                numerator_state: observation_state(&split.numerator).into(),
                numerator_observation_json: serde_json::to_string(&split.numerator)?,
                denominator_amount: split.denominator.amount().map(|amount| amount.to_string()),
                denominator_state: observation_state(&split.denominator).into(),
                denominator_observation_json: serde_json::to_string(&split.denominator)?,
                split_json: serde_json::to_string(split)?,
            });
        }
    }
    rows.sort_by(|left, right| {
        (&left.ticker, &left.split_date).cmp(&(&right.ticker, &right.split_date))
    });
    Ok(rows)
}

fn dataset_label(dataset: &Dataset) -> &'static str {
    match dataset {
        Dataset::Policy => "policy",
        Dataset::Constituents => "constituents",
        Dataset::EtfHoldings => "etf_holdings",
        Dataset::Profile => "profile",
        Dataset::Income => "income",
        Dataset::Balance => "balance",
        Dataset::CashFlow => "cash_flow",
        Dataset::Prices => "prices",
        Dataset::Splits => "splits",
        Dataset::IgYield => "ig_yield",
        Dataset::Cpi => "cpi",
        Dataset::TreasuryYield => "treasury_yield",
        Dataset::SecSubmissions => "sec_submissions",
        Dataset::SecTickerMap => "sec_ticker_map",
        Dataset::SecCompanyFacts => "sec_company_facts",
        Dataset::SecSubmissionHistory => "sec_submission_history",
        Dataset::ShareBasisMetadata => "share_basis_metadata",
        Dataset::AnnualReport => "annual_report",
        Dataset::AnnualReportAmendment => "annual_report_amendment",
        Dataset::QuarterlyReport => "quarterly_report",
        Dataset::Proxy => "proxy",
        Dataset::SecTickerExchangeMap => "sec_ticker_exchange_map",
        Dataset::NasdaqListed => "nasdaq_listed",
        Dataset::OtherListed => "other_listed",
        Dataset::SecBulkCompanyFacts => "sec_bulk_company_facts",
        Dataset::SecBulkSubmissions => "sec_bulk_submissions",
        Dataset::SecDailyIndex => "sec_daily_index",
        Dataset::GroupedDailyPrices => "grouped_daily_prices",
        Dataset::ShillerCape => "shiller_cape",
        Dataset::Sp500EarningsYield => "sp500_earnings_yield",
    }
}

fn snapshot_gap_rows(snapshot: &Snapshot, id: &ContentHash) -> Vec<SnapshotGapIndexRow> {
    let mut rows: Vec<_> = snapshot
        .gaps
        .iter()
        .map(|gap| SnapshotGapIndexRow {
            snapshot_id: id.as_str().to_owned(),
            subject: gap.subject.clone().unwrap_or_default(),
            dataset: dataset_label(&gap.dataset).into(),
            code: gap.code.clone(),
            detail: gap.detail.clone(),
        })
        .collect();
    rows.sort_by(|left, right| {
        (&left.subject, &left.dataset, &left.code, &left.detail).cmp(&(
            &right.subject,
            &right.dataset,
            &right.code,
            &right.detail,
        ))
    });
    rows
}

fn index_security_observations(
    transaction: &rusqlite::Transaction<'_>,
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<()> {
    let security_rows = security_observation_rows(snapshot, id)?;
    let mut security_statement = transaction.prepare(
        "INSERT INTO security_observations(snapshot_id,ticker,issuer_id,price_state,price_amount,price_unit,price_date,price_reason,price_provenance_json,issuer_status,issuer_reason,sec_annual_record_count,sec_value_field_count,sec_missing_field_count,sec_conflict_field_count,split_coverage_state,split_coverage_from,split_coverage_through,split_coverage_source,split_coverage_limitation,split_event_count,selected_annual_count,financial_basis,security_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24)",
    )?;
    for row in security_rows {
        security_statement.execute(params![
            row.snapshot_id,
            row.ticker,
            row.issuer_id,
            row.price_state,
            row.price_amount,
            row.price_unit,
            row.price_date,
            row.price_reason,
            row.price_provenance_json,
            row.issuer_status,
            row.issuer_reason,
            row.sec_annual_record_count,
            row.sec_value_field_count,
            row.sec_missing_field_count,
            row.sec_conflict_field_count,
            row.split_coverage_state,
            row.split_coverage_from,
            row.split_coverage_through,
            row.split_coverage_source,
            row.split_coverage_limitation,
            row.split_event_count,
            row.selected_annual_count,
            row.financial_basis,
            row.security_json,
        ])?;
    }
    let split_rows = split_observation_rows(snapshot, id)?;
    let mut split_statement = transaction.prepare(
        "INSERT INTO security_splits(snapshot_id,ticker,split_date,numerator_amount,numerator_state,numerator_observation_json,denominator_amount,denominator_state,denominator_observation_json,split_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
    )?;
    for row in split_rows {
        split_statement.execute(params![
            row.snapshot_id,
            row.ticker,
            row.split_date,
            row.numerator_amount,
            row.numerator_state,
            row.numerator_observation_json,
            row.denominator_amount,
            row.denominator_state,
            row.denominator_observation_json,
            row.split_json,
        ])?;
    }
    Ok(())
}

fn index_snapshot_gaps(
    transaction: &rusqlite::Transaction<'_>,
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<()> {
    let mut statement = transaction.prepare(
        "INSERT INTO snapshot_gaps(snapshot_id,subject,dataset,code,detail) VALUES (?1,?2,?3,?4,?5)",
    )?;
    for row in snapshot_gap_rows(snapshot, id) {
        statement.execute(params![
            row.snapshot_id,
            row.subject,
            row.dataset,
            row.code,
            row.detail
        ])?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SecFinancialFactIndexRow {
    snapshot_id: String,
    issuer_id: String,
    ticker: String,
    fiscal_year: Option<i64>,
    period_end: String,
    field: String,
    state: String,
    amount: Option<String>,
    unit: String,
    accession: String,
    form: String,
    filing_date: String,
    report_date: String,
    source: String,
    payload_hash: String,
    concepts_json: String,
    locations_json: String,
    start_date: Option<String>,
    retrieved_at: String,
    reason: Option<String>,
    transformations_json: String,
}

fn sec_financial_fact_rows(
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<Vec<SecFinancialFactIndexRow>> {
    let mut tickers_by_issuer: HashMap<&str, Vec<&str>> = HashMap::new();
    for security in &snapshot.securities {
        tickers_by_issuer
            .entry(security.issuer_id.as_str())
            .or_default()
            .push(security.ticker.as_str());
    }
    for tickers in tickers_by_issuer.values_mut() {
        tickers.sort_unstable();
        tickers.dedup();
    }
    let mut rows = Vec::new();
    for issuer in &snapshot.issuers {
        let tickers: &[&str] = tickers_by_issuer
            .get(issuer.id.as_str())
            .map(Vec::as_slice)
            .filter(|slice| !slice.is_empty())
            .unwrap_or(&[""]);
        for annual in &issuer.sec_annuals {
            for (field, fact) in &annual.fields {
                let state = match &fact.state {
                    SecFactState::Value => "value",
                    SecFactState::Missing => "missing",
                    SecFactState::Conflict => "conflict",
                };
                for ticker in tickers {
                    if rows.len() >= MAX_INDEXED_SEC_FACT_ROWS {
                        return Err(Error::Limit("indexed SEC fact row limit exceeded".into()));
                    }
                    rows.try_reserve(1)
                        .map_err(|_| Error::Limit("SEC fact index allocation failed".into()))?;
                    rows.push(SecFinancialFactIndexRow {
                        snapshot_id: id.as_str().to_owned(),
                        issuer_id: issuer.id.clone(),
                        ticker: (*ticker).to_owned(),
                        fiscal_year: annual.fiscal_year.map(i64::from),
                        period_end: annual.period_end.clone(),
                        field: field.clone(),
                        state: state.into(),
                        amount: fact.amount.map(|value| value.to_string()),
                        unit: fact.unit.clone(),
                        accession: annual.accession.clone(),
                        form: annual.form.clone(),
                        filing_date: annual.filing_date.clone(),
                        report_date: annual.report_date.clone(),
                        source: annual.source.clone(),
                        payload_hash: annual.payload_hash.clone(),
                        concepts_json: serde_json::to_string(&fact.concepts)?,
                        locations_json: serde_json::to_string(&fact.locations)?,
                        start_date: fact.start_date.clone(),
                        retrieved_at: annual.retrieved_at.clone(),
                        reason: fact.reason.clone(),
                        transformations_json: serde_json::to_string(&fact.transformations)?,
                    });
                }
            }
        }
    }
    rows.sort_by(|left, right| {
        (&left.issuer_id, &left.ticker, &left.period_end, &left.field).cmp(&(
            &right.issuer_id,
            &right.ticker,
            &right.period_end,
            &right.field,
        ))
    });
    Ok(rows)
}

fn verify_sec_fact_index(
    connection: &Connection,
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<()> {
    let expected = sec_financial_fact_rows(snapshot, id)?;
    if expected.is_empty() && database_version(connection)? == 1 {
        return Ok(());
    }
    let mut statement = connection.prepare(
        "SELECT snapshot_id, issuer_id, ticker, fiscal_year, period_end, field, state, amount, unit, accession, form, filing_date, report_date, source, payload_hash, concepts_json, locations_json, start_date, retrieved_at, reason, transformations_json FROM sec_financial_facts WHERE snapshot_id = ?1 ORDER BY issuer_id, ticker, period_end, field",
    )?;
    let actual = statement
        .query_map([id.as_str()], |row| {
            Ok(SecFinancialFactIndexRow {
                snapshot_id: row.get(0)?,
                issuer_id: row.get(1)?,
                ticker: row.get(2)?,
                fiscal_year: row.get(3)?,
                period_end: row.get(4)?,
                field: row.get(5)?,
                state: row.get(6)?,
                amount: row.get(7)?,
                unit: row.get(8)?,
                accession: row.get(9)?,
                form: row.get(10)?,
                filing_date: row.get(11)?,
                report_date: row.get(12)?,
                source: row.get(13)?,
                payload_hash: row.get(14)?,
                concepts_json: row.get(15)?,
                locations_json: row.get(16)?,
                start_date: row.get(17)?,
                retrieved_at: row.get(18)?,
                reason: row.get(19)?,
                transformations_json: row.get(20)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if actual != expected {
        return Err(Error::Integrity(
            "SEC financial fact index differs from immutable snapshot".into(),
        ));
    }
    Ok(())
}

fn verify_security_observation_index(
    connection: &Connection,
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<()> {
    let expected = security_observation_rows(snapshot, id)?;
    let mut statement = connection.prepare("SELECT snapshot_id,ticker,issuer_id,price_state,price_amount,price_unit,price_date,price_reason,price_provenance_json,issuer_status,issuer_reason,sec_annual_record_count,sec_value_field_count,sec_missing_field_count,sec_conflict_field_count,split_coverage_state,split_coverage_from,split_coverage_through,split_coverage_source,split_coverage_limitation,split_event_count,selected_annual_count,financial_basis,security_json FROM security_observations WHERE snapshot_id=?1 ORDER BY ticker")?;
    let actual = statement
        .query_map([id.as_str()], |row| {
            Ok(SecurityObservationIndexRow {
                snapshot_id: row.get(0)?,
                ticker: row.get(1)?,
                issuer_id: row.get(2)?,
                price_state: row.get(3)?,
                price_amount: row.get(4)?,
                price_unit: row.get(5)?,
                price_date: row.get(6)?,
                price_reason: row.get(7)?,
                price_provenance_json: row.get(8)?,
                issuer_status: row.get(9)?,
                issuer_reason: row.get(10)?,
                sec_annual_record_count: row.get(11)?,
                sec_value_field_count: row.get(12)?,
                sec_missing_field_count: row.get(13)?,
                sec_conflict_field_count: row.get(14)?,
                split_coverage_state: row.get(15)?,
                split_coverage_from: row.get(16)?,
                split_coverage_through: row.get(17)?,
                split_coverage_source: row.get(18)?,
                split_coverage_limitation: row.get(19)?,
                split_event_count: row.get(20)?,
                selected_annual_count: row.get(21)?,
                financial_basis: row.get(22)?,
                security_json: row.get(23)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if actual != expected {
        return Err(Error::Integrity(
            "security observation index differs from immutable snapshot".into(),
        ));
    }
    Ok(())
}

fn verify_split_index(
    connection: &Connection,
    snapshot: &Snapshot,
    id: &ContentHash,
) -> Result<()> {
    let expected = split_observation_rows(snapshot, id)?;
    let mut statement = connection.prepare("SELECT snapshot_id,ticker,split_date,numerator_amount,numerator_state,numerator_observation_json,denominator_amount,denominator_state,denominator_observation_json,split_json FROM security_splits WHERE snapshot_id=?1 ORDER BY ticker,split_date")?;
    let actual = statement
        .query_map([id.as_str()], |row| {
            Ok(SplitObservationIndexRow {
                snapshot_id: row.get(0)?,
                ticker: row.get(1)?,
                split_date: row.get(2)?,
                numerator_amount: row.get(3)?,
                numerator_state: row.get(4)?,
                numerator_observation_json: row.get(5)?,
                denominator_amount: row.get(6)?,
                denominator_state: row.get(7)?,
                denominator_observation_json: row.get(8)?,
                split_json: row.get(9)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if actual != expected {
        return Err(Error::Integrity(
            "security split index differs from immutable snapshot".into(),
        ));
    }
    Ok(())
}

fn verify_gap_index(connection: &Connection, snapshot: &Snapshot, id: &ContentHash) -> Result<()> {
    let expected = snapshot_gap_rows(snapshot, id);
    let mut statement = connection.prepare("SELECT snapshot_id,subject,dataset,code,detail FROM snapshot_gaps WHERE snapshot_id=?1 ORDER BY subject,dataset,code,detail")?;
    let actual = statement
        .query_map([id.as_str()], |row| {
            Ok(SnapshotGapIndexRow {
                snapshot_id: row.get(0)?,
                subject: row.get(1)?,
                dataset: row.get(2)?,
                code: row.get(3)?,
                detail: row.get(4)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if actual != expected {
        return Err(Error::Integrity(
            "snapshot gap index differs from immutable snapshot".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod staging_bound_tests {
    use super::{MAX_STAGED_SNAPSHOT_BYTES, StagingStore};
    use crate::{
        error::Result,
        model::{Dataset, RawPayload},
    };
    use std::collections::BTreeMap;

    #[test]
    fn aggregate_staging_ceiling_is_checked_without_large_allocation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let objects = directory.path().join("objects");
        std::fs::create_dir(&objects)?;
        let payload = RawPayload::new(
            "synthetic:test",
            Dataset::Prices,
            Some("AAA".into()),
            "2026-12-02T12:00:00Z",
            vec![b'x'; 2],
        )?;
        let mut stage = StagingStore {
            root: directory.path().to_path_buf(),
            archive: directory.path().to_path_buf(),
            payloads: BTreeMap::new(),
            unique_bytes: MAX_STAGED_SNAPSHOT_BYTES - 1,
            attribution_count: 0,
        };
        assert!(matches!(
            stage.put_payload(&payload),
            Err(crate::error::Error::Limit(_))
        ));
        assert!(stage.payloads.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn staging_reuses_verified_archived_bytes_and_keeps_the_original() -> Result<()> {
        use super::{ContentHash, WriteCapability, write_object};
        use std::os::unix::fs::MetadataExt;

        let directory = tempfile::tempdir()?;
        let archive = directory.path().join("payloads");
        let stage_root = directory.path().join("stage");
        let objects = stage_root.join("objects");
        std::fs::create_dir(&archive)?;
        std::fs::create_dir_all(&objects)?;
        let raw = RawPayload::new(
            "synthetic:test",
            Dataset::Prices,
            Some("AAA".into()),
            "2026-12-02T12:00:00Z",
            b"archived quote".to_vec(),
        )?;
        let hash = ContentHash::parse(&raw.reference.hash)?;
        write_object(&archive, &hash, &raw.bytes, &WriteCapability)?;
        let original = archive.join(hash.as_str());
        let mut stage = StagingStore {
            root: stage_root,
            archive: directory.path().into(),
            payloads: BTreeMap::new(),
            unique_bytes: 0,
            attribution_count: 0,
        };
        let receipt = stage.put_payload(&raw)?;
        assert_eq!(receipt, raw.reference);
        let archived = std::fs::metadata(&original)?;
        let staged = std::fs::metadata(objects.join(hash.as_str()))?;
        assert_eq!(
            (archived.dev(), archived.ino()),
            (staged.dev(), staged.ino())
        );
        assert_eq!(stage.read_payload(hash.as_str())?, raw.bytes);
        drop(stage);
        assert_eq!(std::fs::read(original)?, raw.bytes);
        Ok(())
    }
}
