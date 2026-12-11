//! Content-addressed partitioned SQLite + Merkle snapshot storage.
//!
//! Splits a [`Snapshot`] into immutable `MacroPartition`, `IssuerPartition`, and
//! `MarketPartition` CAS objects linked by a domain-separated binary Merkle tree
//! inside a lightweight [`PartitionedSnapshotManifest`], indexed in SQLite for
//! O(1) single-issuer / CIK lookups and zero-copy Stage 2 issuer supplements.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::model::{
    AttemptState, Dataset, FetchAttempt, FinancialBasis, Gap, Issuer, MAX_GAPS, MAX_MANIFEST_BYTES,
    MAX_PAYLOADS, MacroSeries, Observation, PayloadRef, SCHEMA_VERSION, Security, Snapshot,
    SnapshotMode, Universe, sha256, validate_date, validate_hash, validate_timestamp,
};

pub const PARTITIONED_MANIFEST_SCHEMA_VERSION: u32 = 2;
pub const MAX_PARTITIONED_ISSUERS: usize = 15_000;
pub const MAX_PARTITIONED_SECURITIES: usize = 20_000;
pub const MAX_PARTITIONED_MACRO_SERIES: usize = 64;
pub const MAX_PARTITIONED_PAYLOADS: usize = MAX_PAYLOADS;
pub const MAX_PARTITIONED_ATTEMPTS: usize = 360_000;
pub const MAX_PARTITIONED_GAPS: usize = MAX_GAPS;

const MAX_MERKLE_DEPTH: usize = 32;
const MAX_PATH_COMPONENTS: usize = 128;
const MAX_TEMP_ATTEMPTS: usize = 16;
const DATABASE_VERSION: u32 = 1;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const PARTITIONED_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS partitioned_snapshots (
    snapshot_id TEXT PRIMARY KEY CHECK(length(snapshot_id) = 64),
    as_of TEXT NOT NULL,
    captured_at TEXT NOT NULL,
    mode TEXT NOT NULL,
    policy_hash TEXT NOT NULL,
    macro_hash TEXT NOT NULL CHECK(length(macro_hash) = 64),
    merkle_root TEXT NOT NULL CHECK(length(merkle_root) = 64),
    issuer_count INTEGER NOT NULL CHECK(issuer_count > 0),
    manifest_bytes INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS snapshot_issuer_partitions (
    snapshot_id TEXT NOT NULL REFERENCES partitioned_snapshots(snapshot_id),
    issuer_id TEXT NOT NULL,
    cik TEXT,
    issuer_hash TEXT NOT NULL CHECK(length(issuer_hash) = 64),
    market_hash TEXT NOT NULL CHECK(length(market_hash) = 64),
    macro_hash TEXT NOT NULL CHECK(length(macro_hash) = 64),
    leaf_hash TEXT NOT NULL CHECK(length(leaf_hash) = 64),
    PRIMARY KEY(snapshot_id, issuer_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_partitions_cik ON snapshot_issuer_partitions(snapshot_id, cik);
";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssuerPartition {
    pub schema_version: u32,
    pub issuer: Issuer,
    pub payloads: Vec<PayloadRef>,
    pub attempts: Vec<FetchAttempt>,
    pub gaps: Vec<Gap>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MarketPartition {
    pub schema_version: u32,
    pub issuer_id: String,
    pub securities: Vec<Security>,
    pub payloads: Vec<PayloadRef>,
    pub attempts: Vec<FetchAttempt>,
    pub gaps: Vec<Gap>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MacroPartition {
    pub schema_version: u32,
    pub universe: Universe,
    pub macro_series: Vec<MacroSeries>,
    pub payloads: Vec<PayloadRef>,
    pub attempts: Vec<FetchAttempt>,
    pub gaps: Vec<Gap>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssuerMerkleLeaf {
    pub issuer_id: String,
    pub cik: Option<String>,
    pub issuer_hash: String,
    pub market_hash: String,
    pub macro_hash: String,
    pub leaf_hash: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PartitionedSnapshotManifest {
    pub schema_version: u32,
    pub producer_version: String,
    pub as_of: String,
    pub captured_at: String,
    pub mode: SnapshotMode,
    pub policy_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub financial_basis: Option<FinancialBasis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from_snapshot: Option<String>,
    pub macro_hash: String,
    pub merkle_root: String,
    pub leaves: Vec<IssuerMerkleLeaf>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PartitionVerificationReport {
    pub snapshot_id: String,
    pub merkle_root: String,
    pub macro_hash: String,
    pub issuer_count: usize,
    pub verified_issuer_objects: usize,
    pub verified_market_objects: usize,
}

/// Computes `sha256(b"leaf:v1:" || issuer_id || b"\0" || cik_or_empty || b"\0" || issuer_hash || b"\0" || market_hash || b"\0" || macro_hash)`.
pub fn compute_leaf_hash(
    issuer_id: &str,
    cik: Option<&str>,
    issuer_hash: &str,
    market_hash: &str,
    macro_hash: &str,
) -> String {
    let cik_bytes = match cik {
        Some(value) => value.as_bytes(),
        None => b"",
    };
    let mut hasher = Sha256::new();
    for part in [
        b"leaf:v1:".as_slice(),
        issuer_id.as_bytes(),
        b"\0",
        cik_bytes,
        b"\0",
        issuer_hash.as_bytes(),
        b"\0",
        market_hash.as_bytes(),
        b"\0",
        macro_hash.as_bytes(),
    ] {
        hasher.update(part);
    }
    format!("{:x}", hasher.finalize())
}

/// Computes the deterministic domain-separated binary Merkle root over `leaves`.
///
/// Empty slices return `sha256(b"empty:v1")`. Adjacent pairs `(left, right)` hash to
/// `sha256(b"node:v1:" || left || right)`; an odd trailing node is promoted directly.
pub fn compute_merkle_root(leaves: &[IssuerMerkleLeaf]) -> String {
    match try_compute_merkle_root(leaves) {
        Ok(root) => root,
        Err(_) => sha256(b"empty:v1"),
    }
}

/// Fallibly computes the bounded domain-separated binary Merkle root over `leaves`.
pub fn try_compute_merkle_root(leaves: &[IssuerMerkleLeaf]) -> Result<String> {
    if leaves.is_empty() {
        return Ok(sha256(b"empty:v1"));
    }
    let mut level = Vec::new();
    level
        .try_reserve_exact(leaves.len())
        .map_err(|_| Error::Limit("merkle leaf allocation failed".into()))?;
    for leaf in leaves {
        level.push(leaf.leaf_hash.clone());
    }
    for _depth in 0..MAX_MERKLE_DEPTH {
        if level.len() <= 1 {
            break;
        }
        level = merkle_next_level(&level)?;
    }
    if level.len() != 1 {
        return Err(Error::Limit("merkle tree exceeded maximum depth".into()));
    }
    match level.into_iter().next() {
        Some(root) => Ok(root),
        None => Err(Error::Integrity("missing merkle root node".into())),
    }
}

fn merkle_next_level(level: &[String]) -> Result<Vec<String>> {
    let mut next = Vec::new();
    next.try_reserve_exact(level.chunks(2).len())
        .map_err(|_| Error::Limit("merkle level allocation failed".into()))?;
    for pair in level.chunks(2) {
        match (pair.first(), pair.get(1)) {
            (Some(left), Some(right)) => next.push(hash_merkle_pair(left, right)),
            (Some(odd), None) => next.push(odd.clone()),
            (None, _) => {}
        }
    }
    Ok(next)
}

fn hash_merkle_pair(left: &str, right: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"node:v1:");
    hasher.update(left.as_bytes());
    hasher.update(right.as_bytes());
    format!("{:x}", hasher.finalize())
}

pub struct PartitionedStore {
    root: PathBuf,
    connection: Connection,
}

struct IndexedPartitionRow {
    cik: Option<String>,
    issuer_hash: String,
    market_hash: String,
}

impl PartitionedStore {
    /// Opens or initializes a partitioned store under `root`.
    pub fn open(root: &Path) -> Result<Self> {
        let root = prepare_root(root)?;
        let db_path = root.join("partitioned.sqlite3");
        reject_existing_non_file(&db_path)?;
        let mut connection = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        configure_database(&mut connection)?;
        sync_directory(&root)?;
        Ok(Self { root, connection })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Partitions a `Snapshot` into immutable CAS objects, writes the Merkle manifest,
    /// and indexes all partitions inside an `Immediate` SQLite transaction.
    pub fn publish_snapshot(&mut self, snapshot: &Snapshot) -> Result<String> {
        let data = build_snapshot_partitions(snapshot)?;
        let macro_hash = self.write_macro_partition(&data.macro_part)?;
        let leaves = self.write_issuer_and_market_partitions(data, &macro_hash)?;
        let merkle_root = try_compute_merkle_root(&leaves)?;
        let manifest = build_manifest_from_snapshot(snapshot, macro_hash, merkle_root, leaves);
        self.commit_manifest(&manifest)
    }

    /// Zero-copy Stage 2 supplement: writes only updated `IssuerPartition` objects,
    /// reuses untouched `issuer_hash`, `market_hash`, and `macro_hash` verbatim,
    /// and commits a derived manifest with `derived_from_snapshot = Some(parent_snapshot_id)`.
    pub fn publish_issuer_supplement(
        &mut self,
        parent_snapshot_id: &str,
        updated_issuers: Vec<IssuerPartition>,
        captured_at: &str,
    ) -> Result<String> {
        validate_hash(parent_snapshot_id)?;
        validate_timestamp(captured_at)?;
        let parent_manifest = self.load_manifest(parent_snapshot_id)?;
        let mut updates = collect_supplement_updates(
            updated_issuers,
            &parent_manifest.leaves,
            parent_snapshot_id,
        )?;
        let new_leaves = self.apply_supplement_updates(&parent_manifest, &mut updates)?;
        let merkle_root = try_compute_merkle_root(&new_leaves)?;
        let manifest = build_supplement_manifest(
            parent_manifest,
            parent_snapshot_id,
            captured_at,
            merkle_root,
            new_leaves,
        );
        self.commit_manifest(&manifest)
    }

    /// Loads and verifies manifest SHA-256, leaf hashes, and Merkle root.
    pub fn load_manifest(&self, snapshot_id: &str) -> Result<PartitionedSnapshotManifest> {
        let (manifest, _) = self.load_manifest_with_len(snapshot_id)?;
        Ok(manifest)
    }

    /// Loads and SHA-256-verifies `macros/<macro_hash>`.
    pub fn load_macro_partition(&self, macro_hash: &str) -> Result<MacroPartition> {
        let bytes = read_cas_object(&self.root.join("macros"), macro_hash, MAX_MANIFEST_BYTES)?;
        let part: MacroPartition = serde_json::from_slice(&bytes)?;
        if part.schema_version != PARTITIONED_MANIFEST_SCHEMA_VERSION {
            return Err(Error::Integrity(
                "unsupported macro partition schema version".into(),
            ));
        }
        if part.macro_series.len() > MAX_PARTITIONED_MACRO_SERIES {
            return Err(Error::Limit(format!(
                "macro partition series exceed {MAX_PARTITIONED_MACRO_SERIES}"
            )));
        }
        validate_evidence_bounds(
            &part.payloads,
            &part.attempts,
            &part.gaps,
            "macro partition",
        )?;
        Ok(part)
    }

    /// Single-issuer load verified against the snapshot manifest's Merkle-authenticated leaf.
    pub fn load_issuer_bundle(
        &self,
        snapshot_id: &str,
        issuer_id: &str,
    ) -> Result<(IssuerPartition, MarketPartition)> {
        let manifest = self.load_manifest(snapshot_id)?;
        self.load_issuer_bundle_with_manifest(snapshot_id, &manifest, issuer_id)
    }

    fn load_issuer_bundle_with_manifest(
        &self,
        snapshot_id: &str,
        manifest: &PartitionedSnapshotManifest,
        issuer_id: &str,
    ) -> Result<(IssuerPartition, MarketPartition)> {
        let manifest_leaf = manifest
            .leaves
            .binary_search_by(|leaf| leaf.issuer_id.as_str().cmp(issuer_id))
            .ok()
            .and_then(|idx| manifest.leaves.get(idx));
        let indexed = match self.lookup_issuer_index(snapshot_id, issuer_id) {
            Ok(indexed) => indexed,
            Err(Error::NotFound(_)) if manifest_leaf.is_some() => {
                return Err(Error::Integrity(format!(
                    "issuer {issuer_id} present in verified manifest {snapshot_id} is missing from SQLite index"
                )));
            }
            Err(error) => return Err(error),
        };
        let leaf = manifest_leaf.ok_or_else(|| {
            Error::Integrity(format!(
                "SQLite issuer {issuer_id} is absent from verified snapshot manifest {snapshot_id}"
            ))
        })?;
        if leaf.cik != indexed.cik
            || leaf.issuer_hash != indexed.issuer_hash
            || leaf.market_hash != indexed.market_hash
            || leaf.macro_hash != manifest.macro_hash
        {
            return Err(Error::Integrity(format!(
                "SQLite partition entry for issuer {issuer_id} disagrees with verified manifest leaf"
            )));
        }
        let issuer_part = load_issuer_partition(
            &self.root.join("issuers"),
            &leaf.issuer_hash,
            issuer_id,
            leaf.cik.as_deref(),
        )?;
        let market_part =
            load_market_partition(&self.root.join("markets"), &leaf.market_hash, issuer_id)?;
        Ok((issuer_part, market_part))
    }

    /// O(1) indexed lookup by CIK via `idx_partitions_cik`.
    pub fn load_by_cik(
        &self,
        snapshot_id: &str,
        cik: &str,
    ) -> Result<Option<(IssuerPartition, MarketPartition)>> {
        validate_hash(snapshot_id)?;
        let exists: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM partitioned_snapshots WHERE snapshot_id = ?1)",
            [snapshot_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(Error::NotFound(format!(
                "partitioned snapshot {snapshot_id} not found"
            )));
        }
        let mut stmt = self.connection.prepare(
            "SELECT issuer_id FROM snapshot_issuer_partitions
             WHERE snapshot_id = ?1 AND cik = ?2 ORDER BY issuer_id ASC LIMIT 2",
        )?;
        let mut rows = stmt.query(params![snapshot_id, cik])?;
        let first: Option<String> = rows.next()?.map(|r| r.get(0)).transpose()?;
        let second: Option<String> = rows.next()?.map(|r| r.get(0)).transpose()?;
        match (first, second) {
            (None, _) => Ok(None),
            (Some(_), Some(_)) => Err(Error::Integrity(format!(
                "multiple issuers share CIK {cik} in snapshot {snapshot_id}"
            ))),
            (Some(issuer_id), None) => self.load_issuer_bundle(snapshot_id, &issuer_id).map(Some),
        }
    }

    /// Verifies manifest hash, Merkle root, SQLite parity, `macros/<hash>`, and every issuer & market CAS object.
    pub fn verify_all(&self, snapshot_id: &str) -> Result<PartitionVerificationReport> {
        let (manifest, manifest_bytes_len) = self.load_manifest_with_len(snapshot_id)?;
        self.verify_sqlite_snapshot_header(snapshot_id, &manifest, manifest_bytes_len)?;
        let db_leaves = self.load_sqlite_leaves(snapshot_id, manifest.leaves.len())?;
        if db_leaves != manifest.leaves {
            return Err(Error::Integrity(
                "SQLite snapshot_issuer_partitions rows disagree with manifest leaves".into(),
            ));
        }
        self.verify_partition_objects(&manifest)?;
        Ok(PartitionVerificationReport {
            snapshot_id: snapshot_id.to_string(),
            merkle_root: manifest.merkle_root,
            macro_hash: manifest.macro_hash,
            issuer_count: manifest.leaves.len(),
            verified_issuer_objects: manifest.leaves.len(),
            verified_market_objects: manifest.leaves.len(),
        })
    }

    /// Reconstructs a full canonical [`Snapshot`] from the partitioned CAS objects.
    pub fn materialize_snapshot(&self, snapshot_id: &str) -> Result<Snapshot> {
        let manifest = self.load_manifest(snapshot_id)?;
        let macro_part = self.load_macro_partition(&manifest.macro_hash)?;
        let (issuers_dir, markets_dir) = (self.root.join("issuers"), self.root.join("markets"));
        let mut acc = SnapshotAccumulator::new(macro_part, manifest.leaves.len())?;
        for leaf in &manifest.leaves {
            let issuer_part = load_issuer_partition(
                &issuers_dir,
                &leaf.issuer_hash,
                &leaf.issuer_id,
                leaf.cik.as_deref(),
            )?;
            let market_part =
                load_market_partition(&markets_dir, &leaf.market_hash, &leaf.issuer_id)?;
            acc.push_pair(issuer_part, market_part)?;
        }
        acc.into_snapshot(&manifest)
    }

    /// Reconstructs a survivor-only [`Snapshot`] containing only `issuer_ids`.
    pub fn materialize_subset(
        &self,
        snapshot_id: &str,
        issuer_ids: &BTreeSet<String>,
    ) -> Result<Snapshot> {
        if issuer_ids.len() > MAX_PARTITIONED_ISSUERS {
            return Err(Error::Limit(format!(
                "subset issuers exceed {MAX_PARTITIONED_ISSUERS}"
            )));
        }
        let manifest = self.load_manifest(snapshot_id)?;
        let macro_part = self.load_macro_partition(&manifest.macro_hash)?;
        let mut acc = SnapshotAccumulator::new(macro_part, issuer_ids.len())?;
        for issuer_id in issuer_ids {
            let (issuer_part, market_part) =
                self.load_issuer_bundle_with_manifest(snapshot_id, &manifest, issuer_id)?;
            acc.push_pair(issuer_part, market_part)?;
        }
        acc.into_snapshot(&manifest)
    }

    fn lookup_issuer_index(
        &self,
        snapshot_id: &str,
        issuer_id: &str,
    ) -> Result<IndexedPartitionRow> {
        let row: Option<(Option<String>, String, String, String, String, String)> = self
            .connection
            .query_row(
                "SELECT p.cik, p.issuer_hash, p.market_hash, p.macro_hash, p.leaf_hash, s.macro_hash
                 FROM snapshot_issuer_partitions p
                 JOIN partitioned_snapshots s ON s.snapshot_id = p.snapshot_id
                 WHERE p.snapshot_id = ?1 AND p.issuer_id = ?2",
                params![snapshot_id, issuer_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let (cik, issuer_hash, market_hash, macro_hash, leaf_hash, snap_macro) =
            row.ok_or_else(|| {
                Error::NotFound(format!(
                    "issuer {issuer_id} not found in snapshot {snapshot_id}"
                ))
            })?;
        for h in [
            &issuer_hash,
            &market_hash,
            &macro_hash,
            &leaf_hash,
            &snap_macro,
        ] {
            validate_hash(h)?;
        }
        if macro_hash != snap_macro {
            return Err(Error::Integrity(
                "SQLite partition macro_hash disagrees with snapshot row".into(),
            ));
        }
        let expected_leaf = compute_leaf_hash(
            issuer_id,
            cik.as_deref(),
            &issuer_hash,
            &market_hash,
            &macro_hash,
        );
        if expected_leaf != leaf_hash {
            return Err(Error::Integrity(format!(
                "leaf hash verification failed for issuer {issuer_id}"
            )));
        }
        Ok(IndexedPartitionRow {
            cik,
            issuer_hash,
            market_hash,
        })
    }

    fn write_macro_partition(&self, macro_part: &MacroPartition) -> Result<String> {
        let macro_bytes = serialize_bounded(macro_part)?;
        let (macro_hash, _) = write_cas_object(&self.root.join("macros"), &macro_bytes, true)?;
        Ok(macro_hash)
    }

    fn write_issuer_and_market_partitions(
        &self,
        mut data: PartitionedSnapshotData,
        macro_hash: &str,
    ) -> Result<Vec<IssuerMerkleLeaf>> {
        let mut leaves = Vec::new();
        leaves
            .try_reserve_exact(data.issuers.len())
            .map_err(|_| Error::Limit("merkle leaf vector allocation failed".into()))?;
        let mut wrote_issuers = false;
        let mut wrote_markets = false;
        for (issuer_id, issuer_part) in data.issuers {
            let market_part = data
                .markets
                .remove(&issuer_id)
                .ok_or_else(|| Error::Integrity("missing market partition for issuer".into()))?;
            let (leaf, wrote_issuer, wrote_market) =
                self.write_leaf_pair(&issuer_part, &market_part, macro_hash)?;
            wrote_issuers |= wrote_issuer;
            wrote_markets |= wrote_market;
            leaves.push(leaf);
        }
        if wrote_issuers {
            sync_directory(&self.root.join("issuers"))?;
        }
        if wrote_markets {
            sync_directory(&self.root.join("markets"))?;
        }
        Ok(leaves)
    }

    fn write_leaf_pair(
        &self,
        issuer_part: &IssuerPartition,
        market_part: &MarketPartition,
        macro_hash: &str,
    ) -> Result<(IssuerMerkleLeaf, bool, bool)> {
        let issuer_bytes = serialize_bounded(issuer_part)?;
        let (issuer_hash, wrote_issuer) =
            write_cas_object(&self.root.join("issuers"), &issuer_bytes, false)?;

        let market_bytes = serialize_bounded(market_part)?;
        let (market_hash, wrote_market) =
            write_cas_object(&self.root.join("markets"), &market_bytes, false)?;

        let issuer_id = issuer_part.issuer.id.clone();
        let cik = issuer_part.issuer.cik.clone();
        let leaf_hash = compute_leaf_hash(
            &issuer_id,
            cik.as_deref(),
            &issuer_hash,
            &market_hash,
            macro_hash,
        );
        Ok((
            IssuerMerkleLeaf {
                issuer_id,
                cik,
                issuer_hash,
                market_hash,
                macro_hash: macro_hash.to_string(),
                leaf_hash,
            },
            wrote_issuer,
            wrote_market,
        ))
    }

    fn apply_supplement_updates(
        &self,
        parent_manifest: &PartitionedSnapshotManifest,
        updates: &mut BTreeMap<String, IssuerPartition>,
    ) -> Result<Vec<IssuerMerkleLeaf>> {
        let mut new_leaves = Vec::new();
        new_leaves
            .try_reserve_exact(parent_manifest.leaves.len())
            .map_err(|_| Error::Limit("supplement leaf allocation failed".into()))?;
        let mut wrote_issuers = false;
        for parent_leaf in &parent_manifest.leaves {
            if let Some(mut updated) = updates.remove(&parent_leaf.issuer_id) {
                let (leaf, wrote) = self.write_supplement_leaf(
                    parent_leaf,
                    &mut updated,
                    &parent_manifest.macro_hash,
                )?;
                wrote_issuers |= wrote;
                new_leaves.push(leaf);
            } else {
                new_leaves.push(parent_leaf.clone());
            }
        }
        if wrote_issuers {
            sync_directory(&self.root.join("issuers"))?;
        }
        Ok(new_leaves)
    }

    fn write_supplement_leaf(
        &self,
        parent_leaf: &IssuerMerkleLeaf,
        updated: &mut IssuerPartition,
        macro_hash: &str,
    ) -> Result<(IssuerMerkleLeaf, bool)> {
        canonicalize_issuer_partition(updated);
        let issuer_bytes = serialize_bounded(updated)?;
        let (new_issuer_hash, wrote) =
            write_cas_object(&self.root.join("issuers"), &issuer_bytes, false)?;
        let cik = updated.issuer.cik.clone();
        let leaf_hash = compute_leaf_hash(
            &parent_leaf.issuer_id,
            cik.as_deref(),
            &new_issuer_hash,
            &parent_leaf.market_hash,
            macro_hash,
        );
        Ok((
            IssuerMerkleLeaf {
                issuer_id: parent_leaf.issuer_id.clone(),
                cik,
                issuer_hash: new_issuer_hash,
                market_hash: parent_leaf.market_hash.clone(),
                macro_hash: macro_hash.to_string(),
                leaf_hash,
            },
            wrote,
        ))
    }

    fn verify_sqlite_snapshot_header(
        &self,
        snapshot_id: &str,
        manifest: &PartitionedSnapshotManifest,
        manifest_bytes_len: usize,
    ) -> Result<()> {
        let manifest_bytes_i64 = i64::try_from(manifest_bytes_len)
            .map_err(|_| Error::Limit("manifest byte length".into()))?;
        let issuer_count_i64 = i64::try_from(manifest.leaves.len())
            .map_err(|_| Error::Limit("manifest issuer count".into()))?;
        type SnapshotHeaderDbRow = (String, String, String, String, String, String, i64, i64);
        let snap_row: Option<SnapshotHeaderDbRow> = self
            .connection
            .query_row(
                "SELECT as_of, captured_at, mode, policy_hash, macro_hash, merkle_root, issuer_count, manifest_bytes
                 FROM partitioned_snapshots WHERE snapshot_id = ?1",
                [snapshot_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()?;
        let (db_as_of, db_cap, db_mode, db_pol, db_mac, db_root, db_cnt, db_bytes) = snap_row
            .ok_or_else(|| {
                Error::Integrity(format!(
                    "manifest {snapshot_id} missing from SQLite partitioned_snapshots"
                ))
            })?;
        if db_as_of != manifest.as_of
            || db_cap != manifest.captured_at
            || db_mode != mode_label(&manifest.mode)
            || db_pol != manifest.policy_hash
            || db_mac != manifest.macro_hash
            || db_root != manifest.merkle_root
            || db_cnt != issuer_count_i64
            || db_bytes != manifest_bytes_i64
        {
            return Err(Error::Integrity(
                "SQLite partitioned_snapshots row disagrees with manifest".into(),
            ));
        }
        Ok(())
    }

    fn load_sqlite_leaves(
        &self,
        snapshot_id: &str,
        expected_len: usize,
    ) -> Result<Vec<IssuerMerkleLeaf>> {
        let limit = i64::try_from(MAX_PARTITIONED_ISSUERS.saturating_add(1))
            .map_err(|_| Error::Limit("partition query limit overflow".into()))?;
        let mut stmt = self.connection.prepare(
            "SELECT issuer_id, cik, issuer_hash, market_hash, macro_hash, leaf_hash
             FROM snapshot_issuer_partitions WHERE snapshot_id = ?1
             ORDER BY issuer_id ASC LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![snapshot_id, limit])?;
        let mut db_leaves = Vec::new();
        db_leaves
            .try_reserve_exact(expected_len.min(MAX_PARTITIONED_ISSUERS))
            .map_err(|_| Error::Limit("database leaf allocation failed".into()))?;
        for _idx in 0..=MAX_PARTITIONED_ISSUERS {
            let Some(row) = rows.next()? else {
                return Ok(db_leaves);
            };
            if db_leaves.len() >= MAX_PARTITIONED_ISSUERS {
                return Err(Error::Limit(format!(
                    "SQLite snapshot_issuer_partitions rows exceed {MAX_PARTITIONED_ISSUERS}"
                )));
            }
            db_leaves
                .try_reserve(1)
                .map_err(|_| Error::Limit("database leaf row allocation failed".into()))?;
            db_leaves.push(leaf_from_row(row)?);
        }
        Err(Error::Limit(format!(
            "SQLite snapshot_issuer_partitions rows exceed {MAX_PARTITIONED_ISSUERS}"
        )))
    }

    fn verify_partition_objects(&self, manifest: &PartitionedSnapshotManifest) -> Result<()> {
        self.load_macro_partition(&manifest.macro_hash)?;
        let (issuers_dir, markets_dir) = (self.root.join("issuers"), self.root.join("markets"));
        let mut seen_tickers: BTreeSet<String> = BTreeSet::new();
        let mut total_securities = 0_usize;
        for leaf in &manifest.leaves {
            load_issuer_partition(
                &issuers_dir,
                &leaf.issuer_hash,
                &leaf.issuer_id,
                leaf.cik.as_deref(),
            )?;
            let market_part =
                load_market_partition(&markets_dir, &leaf.market_hash, &leaf.issuer_id)?;
            record_market_tickers(
                &market_part.securities,
                &mut seen_tickers,
                &mut total_securities,
            )?;
        }
        Ok(())
    }

    fn commit_manifest(&mut self, manifest: &PartitionedSnapshotManifest) -> Result<String> {
        validate_manifest_struct(manifest)?;
        let manifest_bytes = serialize_bounded(manifest)?;
        let (snapshot_id, _) =
            write_cas_object(&self.root.join("manifests"), &manifest_bytes, true)?;
        self.index_manifest(&snapshot_id, manifest, manifest_bytes.len())?;
        Ok(snapshot_id)
    }

    fn index_manifest(
        &mut self,
        snapshot_id: &str,
        manifest: &PartitionedSnapshotManifest,
        manifest_bytes_len: usize,
    ) -> Result<()> {
        let manifest_bytes = i64::try_from(manifest_bytes_len)
            .map_err(|_| Error::Limit("manifest byte length".into()))?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if verify_existing_snapshot_index(&tx, snapshot_id, manifest, manifest_bytes)? {
            tx.commit()?;
            return Ok(());
        }
        insert_manifest_rows(&tx, snapshot_id, manifest, manifest_bytes)?;
        tx.commit()?;
        Ok(())
    }

    fn load_manifest_with_len(
        &self,
        snapshot_id: &str,
    ) -> Result<(PartitionedSnapshotManifest, usize)> {
        let bytes = read_cas_object(
            &self.root.join("manifests"),
            snapshot_id,
            MAX_MANIFEST_BYTES,
        )?;
        let manifest: PartitionedSnapshotManifest = serde_json::from_slice(&bytes)?;
        validate_manifest_struct(&manifest)?;
        Ok((manifest, bytes.len()))
    }
}

fn leaf_from_row(row: &Row<'_>) -> rusqlite::Result<IssuerMerkleLeaf> {
    Ok(IssuerMerkleLeaf {
        issuer_id: row.get(0)?,
        cik: row.get(1)?,
        issuer_hash: row.get(2)?,
        market_hash: row.get(3)?,
        macro_hash: row.get(4)?,
        leaf_hash: row.get(5)?,
    })
}

fn verify_existing_snapshot_index(
    tx: &Transaction<'_>,
    snapshot_id: &str,
    manifest: &PartitionedSnapshotManifest,
    manifest_bytes: i64,
) -> Result<bool> {
    let issuer_count = i64::try_from(manifest.leaves.len())
        .map_err(|_| Error::Limit("manifest issuer count".into()))?;
    let existing: Option<(String, String, i64, i64)> = tx
        .query_row(
            "SELECT macro_hash, merkle_root, issuer_count, manifest_bytes
             FROM partitioned_snapshots WHERE snapshot_id = ?1",
            [snapshot_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((db_macro, db_root, db_count, db_bytes)) = existing else {
        return Ok(false);
    };
    if db_macro != manifest.macro_hash
        || db_root != manifest.merkle_root
        || db_count != issuer_count
        || db_bytes != manifest_bytes
    {
        return Err(Error::Integrity(
            "existing SQLite snapshot index disagrees with manifest".into(),
        ));
    }
    let row_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM snapshot_issuer_partitions WHERE snapshot_id = ?1",
        [snapshot_id],
        |row| row.get(0),
    )?;
    if row_count != issuer_count {
        return Err(Error::Integrity(
            "existing SQLite partition row count disagrees with manifest".into(),
        ));
    }
    Ok(true)
}

fn insert_manifest_rows(
    tx: &Transaction<'_>,
    snapshot_id: &str,
    manifest: &PartitionedSnapshotManifest,
    manifest_bytes: i64,
) -> Result<()> {
    let issuer_count = i64::try_from(manifest.leaves.len())
        .map_err(|_| Error::Limit("manifest issuer count".into()))?;
    tx.execute(
        "INSERT INTO partitioned_snapshots(snapshot_id, as_of, captured_at, mode, policy_hash, macro_hash, merkle_root, issuer_count, manifest_bytes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            snapshot_id,
            manifest.as_of,
            manifest.captured_at,
            mode_label(&manifest.mode),
            manifest.policy_hash,
            manifest.macro_hash,
            manifest.merkle_root,
            issuer_count,
            manifest_bytes
        ],
    )?;
    let mut insert_leaf = tx.prepare(
        "INSERT INTO snapshot_issuer_partitions(snapshot_id, issuer_id, cik, issuer_hash, market_hash, macro_hash, leaf_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for leaf in &manifest.leaves {
        insert_leaf.execute(params![
            snapshot_id,
            leaf.issuer_id,
            leaf.cik,
            leaf.issuer_hash,
            leaf.market_hash,
            leaf.macro_hash,
            leaf.leaf_hash
        ])?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Functional core: pure domain partitioning & supplement assembly
// ---------------------------------------------------------------------------

struct PartitionedSnapshotData {
    macro_part: MacroPartition,
    issuers: BTreeMap<String, IssuerPartition>,
    markets: BTreeMap<String, MarketPartition>,
}

fn build_snapshot_partitions(snapshot: &Snapshot) -> Result<PartitionedSnapshotData> {
    validate_snapshot_header(snapshot)?;
    let (mut issuers, mut markets) = init_issuer_partitions(&snapshot.issuers)?;
    let ticker_to_issuer = attach_securities(&snapshot.securities, &mut markets)?;
    validate_unique_macro_series(&snapshot.macro_series)?;
    let mut macro_part = MacroPartition {
        schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
        universe: snapshot.universe.clone(),
        macro_series: snapshot.macro_series.clone(),
        payloads: Vec::new(),
        attempts: Vec::new(),
        gaps: Vec::new(),
    };
    let mut router = PartitionRouter::new(
        &mut issuers,
        &mut markets,
        &ticker_to_issuer,
        &mut macro_part,
    );
    route_snapshot_evidence(snapshot, &mut router)?;
    let mut data = PartitionedSnapshotData {
        macro_part,
        issuers,
        markets,
    };
    canonicalize_all_partitions(&mut data);
    Ok(data)
}

fn init_issuer_partitions(
    issuers: &[Issuer],
) -> Result<(
    BTreeMap<String, IssuerPartition>,
    BTreeMap<String, MarketPartition>,
)> {
    let mut issuer_map: BTreeMap<String, IssuerPartition> = BTreeMap::new();
    let mut market_map: BTreeMap<String, MarketPartition> = BTreeMap::new();
    for issuer in issuers {
        validate_leaf_key(&issuer.id, issuer.cik.as_deref())?;
        if issuer_map.contains_key(&issuer.id) {
            return Err(Error::Invalid(format!("duplicate issuer ID {}", issuer.id)));
        }
        issuer_map.insert(
            issuer.id.clone(),
            IssuerPartition {
                schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
                issuer: issuer.clone(),
                payloads: Vec::new(),
                attempts: Vec::new(),
                gaps: Vec::new(),
            },
        );
        market_map.insert(
            issuer.id.clone(),
            MarketPartition {
                schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
                issuer_id: issuer.id.clone(),
                securities: Vec::new(),
                payloads: Vec::new(),
                attempts: Vec::new(),
                gaps: Vec::new(),
            },
        );
    }
    Ok((issuer_map, market_map))
}

fn attach_securities(
    securities: &[Security],
    markets: &mut BTreeMap<String, MarketPartition>,
) -> Result<BTreeMap<String, String>> {
    let mut ticker_to_issuer: BTreeMap<String, String> = BTreeMap::new();
    for security in securities {
        if ticker_to_issuer.contains_key(&security.ticker) {
            return Err(Error::Invalid(format!(
                "duplicate security ticker {}",
                security.ticker
            )));
        }
        let market = markets.get_mut(&security.issuer_id).ok_or_else(|| {
            Error::Integrity(format!(
                "security {} references unknown issuer {}",
                security.ticker, security.issuer_id
            ))
        })?;
        market
            .securities
            .try_reserve(1)
            .map_err(|_| Error::Limit("market security allocation failed".into()))?;
        market.securities.push(security.clone());
        ticker_to_issuer.insert(security.ticker.clone(), security.issuer_id.clone());
    }
    Ok(ticker_to_issuer)
}

fn validate_unique_macro_series(macro_series: &[MacroSeries]) -> Result<()> {
    let mut seen_series: BTreeSet<&str> = BTreeSet::new();
    for series in macro_series {
        if !seen_series.insert(series.series_id.as_str()) {
            return Err(Error::Invalid(format!(
                "duplicate macro series {}",
                series.series_id
            )));
        }
    }
    Ok(())
}

fn route_snapshot_evidence(snapshot: &Snapshot, router: &mut PartitionRouter<'_>) -> Result<()> {
    for payload in &snapshot.payloads {
        router.route_payload(payload)?;
    }
    for attempt in &snapshot.attempts {
        router.route_attempt(attempt)?;
    }
    for gap in &snapshot.gaps {
        router.route_gap(gap)?;
    }
    Ok(())
}

fn canonicalize_all_partitions(data: &mut PartitionedSnapshotData) {
    canonicalize_macro_partition(&mut data.macro_part);
    for issuer_part in data.issuers.values_mut() {
        canonicalize_issuer_partition(issuer_part);
    }
    for market_part in data.markets.values_mut() {
        canonicalize_market_partition(market_part);
    }
}

fn build_manifest_from_snapshot(
    snapshot: &Snapshot,
    macro_hash: String,
    merkle_root: String,
    leaves: Vec<IssuerMerkleLeaf>,
) -> PartitionedSnapshotManifest {
    PartitionedSnapshotManifest {
        schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
        producer_version: snapshot.producer_version.clone(),
        as_of: snapshot.as_of.clone(),
        captured_at: snapshot.captured_at.clone(),
        mode: snapshot.mode.clone(),
        policy_hash: snapshot.policy_hash.clone(),
        financial_basis: snapshot.financial_basis.clone(),
        derived_from_snapshot: snapshot.derived_from_snapshot.clone(),
        macro_hash,
        merkle_root,
        leaves,
    }
}

fn collect_supplement_updates(
    updated_issuers: Vec<IssuerPartition>,
    parent_leaves: &[IssuerMerkleLeaf],
    parent_snapshot_id: &str,
) -> Result<BTreeMap<String, IssuerPartition>> {
    if updated_issuers.len() > MAX_PARTITIONED_ISSUERS {
        return Err(Error::Limit(format!(
            "updated issuers exceed {MAX_PARTITIONED_ISSUERS}"
        )));
    }
    let parent_ids: BTreeSet<&str> = parent_leaves
        .iter()
        .map(|leaf| leaf.issuer_id.as_str())
        .collect();
    let mut updates: BTreeMap<String, IssuerPartition> = BTreeMap::new();
    for part in updated_issuers {
        if part.schema_version != PARTITIONED_MANIFEST_SCHEMA_VERSION {
            return Err(Error::Invalid(
                "unsupported issuer partition schema version".into(),
            ));
        }
        validate_leaf_key(&part.issuer.id, part.issuer.cik.as_deref())?;
        validate_evidence_bounds(
            &part.payloads,
            &part.attempts,
            &part.gaps,
            "supplement issuer partition",
        )?;
        if !parent_ids.contains(part.issuer.id.as_str()) {
            return Err(Error::NotFound(format!(
                "issuer {} not found in parent snapshot {parent_snapshot_id}",
                part.issuer.id
            )));
        }
        if updates.contains_key(&part.issuer.id) {
            return Err(Error::Invalid(format!(
                "duplicate issuer {} in supplement",
                part.issuer.id
            )));
        }
        updates.insert(part.issuer.id.clone(), part);
    }
    Ok(updates)
}

fn build_supplement_manifest(
    parent_manifest: PartitionedSnapshotManifest,
    parent_snapshot_id: &str,
    captured_at: &str,
    merkle_root: String,
    leaves: Vec<IssuerMerkleLeaf>,
) -> PartitionedSnapshotManifest {
    PartitionedSnapshotManifest {
        schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
        producer_version: parent_manifest.producer_version,
        as_of: parent_manifest.as_of,
        captured_at: captured_at.to_string(),
        mode: parent_manifest.mode,
        policy_hash: parent_manifest.policy_hash,
        financial_basis: parent_manifest.financial_basis,
        derived_from_snapshot: Some(parent_snapshot_id.to_string()),
        macro_hash: parent_manifest.macro_hash,
        merkle_root,
        leaves,
    }
}

// ---------------------------------------------------------------------------
// Snapshot accumulation & evidence routing
// ---------------------------------------------------------------------------

struct SnapshotAccumulator {
    universe: Universe,
    macro_series: Vec<MacroSeries>,
    issuers: Vec<Issuer>,
    securities: Vec<Security>,
    payloads: Vec<PayloadRef>,
    attempts: Vec<FetchAttempt>,
    gaps: Vec<Gap>,
}

impl SnapshotAccumulator {
    fn new(macro_part: MacroPartition, capacity: usize) -> Result<Self> {
        if capacity > MAX_PARTITIONED_ISSUERS {
            return Err(Error::Limit(format!(
                "snapshot issuers exceed {MAX_PARTITIONED_ISSUERS}"
            )));
        }
        let mut issuers = Vec::new();
        issuers
            .try_reserve_exact(capacity)
            .map_err(|_| Error::Limit("issuer accumulator allocation failed".into()))?;
        Ok(Self {
            universe: macro_part.universe,
            macro_series: macro_part.macro_series,
            issuers,
            securities: Vec::new(),
            payloads: macro_part.payloads,
            attempts: macro_part.attempts,
            gaps: macro_part.gaps,
        })
    }

    fn push_pair(
        &mut self,
        issuer_part: IssuerPartition,
        market_part: MarketPartition,
    ) -> Result<()> {
        let next_issuers = self
            .issuers
            .len()
            .checked_add(1)
            .ok_or_else(|| Error::Limit("issuer count overflow".into()))?;
        if next_issuers > MAX_PARTITIONED_ISSUERS {
            return Err(Error::Limit(format!(
                "materialized issuers exceed {MAX_PARTITIONED_ISSUERS}"
            )));
        }
        let next_securities = self
            .securities
            .len()
            .checked_add(market_part.securities.len())
            .ok_or_else(|| Error::Limit("security count overflow".into()))?;
        if next_securities > MAX_PARTITIONED_SECURITIES {
            return Err(Error::Limit(format!(
                "materialized securities exceed {MAX_PARTITIONED_SECURITIES}"
            )));
        }
        self.issuers
            .try_reserve(1)
            .map_err(|_| Error::Limit("issuer allocation failed".into()))?;
        extend_bounded(
            &mut self.securities,
            market_part.securities,
            MAX_PARTITIONED_SECURITIES,
            "materialized securities",
        )?;
        self.push_evidence(issuer_part.payloads, issuer_part.attempts, issuer_part.gaps)?;
        self.push_evidence(market_part.payloads, market_part.attempts, market_part.gaps)?;
        self.issuers.push(issuer_part.issuer);
        Ok(())
    }

    fn push_evidence(
        &mut self,
        payloads: Vec<PayloadRef>,
        attempts: Vec<FetchAttempt>,
        gaps: Vec<Gap>,
    ) -> Result<()> {
        extend_bounded(
            &mut self.payloads,
            payloads,
            MAX_PARTITIONED_PAYLOADS,
            "materialized payloads",
        )?;
        extend_bounded(
            &mut self.attempts,
            attempts,
            MAX_PARTITIONED_ATTEMPTS,
            "materialized attempts",
        )?;
        extend_bounded(
            &mut self.gaps,
            gaps,
            MAX_PARTITIONED_GAPS,
            "materialized gaps",
        )
    }

    fn into_snapshot(mut self, manifest: &PartitionedSnapshotManifest) -> Result<Snapshot> {
        if self.securities.len() > MAX_PARTITIONED_SECURITIES {
            return Err(Error::Limit(format!(
                "materialized securities exceed {MAX_PARTITIONED_SECURITIES}"
            )));
        }
        self.issuers.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        for issuer in &mut self.issuers {
            canonicalize_issuer(issuer);
        }
        self.securities
            .sort_unstable_by(|a, b| (&a.ticker, &a.issuer_id).cmp(&(&b.ticker, &b.issuer_id)));
        for security in &mut self.securities {
            canonicalize_security(security);
        }
        self.universe.etf_only.sort_unstable();
        self.universe.feed_only.sort_unstable();
        canonicalize_macro_series(&mut self.macro_series);
        canonicalize_evidence(&mut self.payloads, &mut self.attempts, &mut self.gaps);
        Ok(Snapshot {
            schema_version: SCHEMA_VERSION,
            producer_version: manifest.producer_version.clone(),
            as_of: manifest.as_of.clone(),
            captured_at: manifest.captured_at.clone(),
            mode: manifest.mode.clone(),
            policy_hash: manifest.policy_hash.clone(),
            financial_basis: manifest.financial_basis.clone(),
            derived_from_snapshot: manifest.derived_from_snapshot.clone(),
            universe: self.universe,
            issuers: self.issuers,
            securities: self.securities,
            macro_series: self.macro_series,
            payloads: self.payloads,
            attempts: self.attempts,
            gaps: self.gaps,
        })
    }
}

fn extend_bounded<T>(dest: &mut Vec<T>, src: Vec<T>, limit: usize, label: &str) -> Result<()> {
    let next_len = dest
        .len()
        .checked_add(src.len())
        .ok_or_else(|| Error::Limit(format!("{label} count overflow")))?;
    if next_len > limit {
        return Err(Error::Limit(format!("{label} exceed {limit}")));
    }
    dest.try_reserve(src.len())
        .map_err(|_| Error::Limit(format!("{label} allocation failed")))?;
    dest.extend(src);
    Ok(())
}

struct PartitionRouter<'a> {
    issuers: &'a mut BTreeMap<String, IssuerPartition>,
    markets: &'a mut BTreeMap<String, MarketPartition>,
    ticker_to_issuer: &'a BTreeMap<String, String>,
    macro_part: &'a mut MacroPartition,
}

struct EvidenceAccess<T> {
    issuer: fn(&mut IssuerPartition) -> &mut Vec<T>,
    market: fn(&mut MarketPartition) -> &mut Vec<T>,
    macro_part: fn(&mut MacroPartition) -> &mut Vec<T>,
    limit: usize,
    label: &'static str,
}

enum RouteTarget<'k> {
    Issuer(&'k str),
    Market(&'k str),
    Macro,
}

impl<'a> PartitionRouter<'a> {
    fn new(
        issuers: &'a mut BTreeMap<String, IssuerPartition>,
        markets: &'a mut BTreeMap<String, MarketPartition>,
        ticker_to_issuer: &'a BTreeMap<String, String>,
        macro_part: &'a mut MacroPartition,
    ) -> Self {
        Self {
            issuers,
            markets,
            ticker_to_issuer,
            macro_part,
        }
    }

    fn route_payload(&mut self, payload: &PayloadRef) -> Result<()> {
        let access = EvidenceAccess {
            issuer: |p| &mut p.payloads,
            market: |p| &mut p.payloads,
            macro_part: |p| &mut p.payloads,
            limit: MAX_PARTITIONED_PAYLOADS,
            label: "partition payloads",
        };
        self.route_into(
            &payload.dataset,
            payload.subject.as_deref(),
            payload,
            &access,
        )
    }

    fn route_attempt(&mut self, attempt: &FetchAttempt) -> Result<()> {
        let access = EvidenceAccess {
            issuer: |p| &mut p.attempts,
            market: |p| &mut p.attempts,
            macro_part: |p| &mut p.attempts,
            limit: MAX_PARTITIONED_ATTEMPTS,
            label: "partition attempts",
        };
        self.route_into(
            &attempt.dataset,
            attempt.subject.as_deref(),
            attempt,
            &access,
        )
    }

    fn route_gap(&mut self, gap: &Gap) -> Result<()> {
        let access = EvidenceAccess {
            issuer: |p| &mut p.gaps,
            market: |p| &mut p.gaps,
            macro_part: |p| &mut p.gaps,
            limit: MAX_PARTITIONED_GAPS,
            label: "partition gaps",
        };
        self.route_into(&gap.dataset, gap.subject.as_deref(), gap, &access)
    }

    fn route_into<T: Clone>(
        &mut self,
        dataset: &Dataset,
        subject: Option<&str>,
        item: &T,
        access: &EvidenceAccess<T>,
    ) -> Result<()> {
        let target = resolve_route_target(
            self.issuers,
            self.markets,
            self.ticker_to_issuer,
            dataset,
            subject,
        );
        let dest = match target {
            RouteTarget::Issuer(key) => match self.issuers.get_mut(key) {
                Some(ip) => (access.issuer)(ip),
                None => (access.macro_part)(self.macro_part),
            },
            RouteTarget::Market(key) => match self.markets.get_mut(key) {
                Some(mp) => (access.market)(mp),
                None => (access.macro_part)(self.macro_part),
            },
            RouteTarget::Macro => (access.macro_part)(self.macro_part),
        };
        push_routed(dest, item, access.limit, access.label)
    }
}

fn resolve_route_target<'k>(
    issuers: &BTreeMap<String, IssuerPartition>,
    markets: &BTreeMap<String, MarketPartition>,
    ticker_to_issuer: &'k BTreeMap<String, String>,
    dataset: &Dataset,
    subject: Option<&'k str>,
) -> RouteTarget<'k> {
    let Some(subj) = subject else {
        return RouteTarget::Macro;
    };
    if is_market_dataset(dataset) {
        let key = match ticker_to_issuer.get(subj) {
            Some(id) => id.as_str(),
            None => subj,
        };
        if markets.contains_key(key) {
            return RouteTarget::Market(key);
        }
    } else if is_issuer_dataset(dataset) {
        let key = if issuers.contains_key(subj) {
            subj
        } else {
            match ticker_to_issuer.get(subj) {
                Some(id) => id.as_str(),
                None => subj,
            }
        };
        if issuers.contains_key(key) {
            return RouteTarget::Issuer(key);
        }
    } else if issuers.contains_key(subj) {
        return RouteTarget::Issuer(subj);
    } else if let Some(id) = ticker_to_issuer.get(subj)
        && markets.contains_key(id.as_str())
    {
        return RouteTarget::Market(id.as_str());
    }
    RouteTarget::Macro
}

fn is_market_dataset(dataset: &Dataset) -> bool {
    matches!(
        dataset,
        Dataset::Prices | Dataset::Splits | Dataset::ShareBasisMetadata
    )
}

fn is_issuer_dataset(dataset: &Dataset) -> bool {
    matches!(
        dataset,
        Dataset::Profile
            | Dataset::Income
            | Dataset::Balance
            | Dataset::CashFlow
            | Dataset::SecSubmissions
            | Dataset::SecCompanyFacts
            | Dataset::SecSubmissionHistory
            | Dataset::AnnualReport
            | Dataset::AnnualReportAmendment
            | Dataset::Proxy
            | Dataset::QuarterlyReport
    )
}

fn push_routed<T: Clone>(dest: &mut Vec<T>, item: &T, limit: usize, label: &str) -> Result<()> {
    let next_len = dest
        .len()
        .checked_add(1)
        .ok_or_else(|| Error::Limit(format!("{label} count overflow")))?;
    if next_len > limit {
        return Err(Error::Limit(format!("{label} exceed {limit}")));
    }
    dest.try_reserve(1)
        .map_err(|_| Error::Limit(format!("{label} allocation failed")))?;
    dest.push(item.clone());
    Ok(())
}

// ---------------------------------------------------------------------------
// Validation & CAS partition loaders
// ---------------------------------------------------------------------------

fn validate_snapshot_header(snapshot: &Snapshot) -> Result<()> {
    if snapshot.schema_version != SCHEMA_VERSION {
        return Err(Error::Invalid("unsupported snapshot schema version".into()));
    }
    if snapshot.issuers.is_empty() {
        return Err(Error::Invalid(
            "snapshot must contain at least one issuer".into(),
        ));
    }
    if snapshot.issuers.len() > MAX_PARTITIONED_ISSUERS {
        return Err(Error::Limit(format!(
            "snapshot issuers exceed {MAX_PARTITIONED_ISSUERS}"
        )));
    }
    if snapshot.securities.len() > MAX_PARTITIONED_SECURITIES {
        return Err(Error::Limit(format!(
            "snapshot securities exceed {MAX_PARTITIONED_SECURITIES}"
        )));
    }
    if snapshot.macro_series.len() > MAX_PARTITIONED_MACRO_SERIES {
        return Err(Error::Limit(format!(
            "snapshot macro_series exceed {MAX_PARTITIONED_MACRO_SERIES}"
        )));
    }
    validate_evidence_bounds(
        &snapshot.payloads,
        &snapshot.attempts,
        &snapshot.gaps,
        "snapshot",
    )?;
    validate_date(&snapshot.as_of)?;
    validate_timestamp(&snapshot.captured_at)?;
    validate_hash(&snapshot.policy_hash)?;
    if let Some(parent) = &snapshot.derived_from_snapshot {
        validate_hash(parent)?;
    }
    Ok(())
}

fn validate_evidence_bounds(
    payloads: &[PayloadRef],
    attempts: &[FetchAttempt],
    gaps: &[Gap],
    label: &str,
) -> Result<()> {
    if payloads.len() > MAX_PARTITIONED_PAYLOADS {
        return Err(Error::Limit(format!(
            "{label} payloads exceed {MAX_PARTITIONED_PAYLOADS}"
        )));
    }
    if attempts.len() > MAX_PARTITIONED_ATTEMPTS {
        return Err(Error::Limit(format!(
            "{label} attempts exceed {MAX_PARTITIONED_ATTEMPTS}"
        )));
    }
    if gaps.len() > MAX_PARTITIONED_GAPS {
        return Err(Error::Limit(format!(
            "{label} gaps exceed {MAX_PARTITIONED_GAPS}"
        )));
    }
    Ok(())
}

fn validate_leaf_key(issuer_id: &str, cik: Option<&str>) -> Result<()> {
    if issuer_id.contains('\0') || cik.is_some_and(|c| c.contains('\0')) {
        return Err(Error::Invalid(
            "leaf identifier must not contain NUL bytes".into(),
        ));
    }
    Ok(())
}

fn validate_manifest_struct(manifest: &PartitionedSnapshotManifest) -> Result<()> {
    validate_manifest_header(manifest)?;
    let mut prev_id: Option<&str> = None;
    for leaf in &manifest.leaves {
        validate_manifest_leaf(leaf, &manifest.macro_hash, prev_id)?;
        prev_id = Some(leaf.issuer_id.as_str());
    }
    if try_compute_merkle_root(&manifest.leaves)? != manifest.merkle_root {
        return Err(Error::Integrity(
            "merkle_root mismatch in partitioned manifest".into(),
        ));
    }
    Ok(())
}

fn validate_manifest_header(manifest: &PartitionedSnapshotManifest) -> Result<()> {
    if manifest.schema_version != PARTITIONED_MANIFEST_SCHEMA_VERSION {
        return Err(Error::Integrity(
            "unsupported partitioned manifest schema version".into(),
        ));
    }
    validate_date(&manifest.as_of)?;
    validate_timestamp(&manifest.captured_at)?;
    validate_hash(&manifest.policy_hash)?;
    if let Some(parent) = &manifest.derived_from_snapshot {
        validate_hash(parent)?;
    }
    validate_hash(&manifest.macro_hash)?;
    validate_hash(&manifest.merkle_root)?;
    if manifest.leaves.is_empty() {
        return Err(Error::Integrity(
            "partitioned manifest must contain at least one issuer leaf".into(),
        ));
    }
    if manifest.leaves.len() > MAX_PARTITIONED_ISSUERS {
        return Err(Error::Limit(format!(
            "partitioned manifest leaves exceed {MAX_PARTITIONED_ISSUERS}"
        )));
    }
    Ok(())
}

fn validate_manifest_leaf(
    leaf: &IssuerMerkleLeaf,
    expected_macro_hash: &str,
    prev_id: Option<&str>,
) -> Result<()> {
    validate_leaf_key(&leaf.issuer_id, leaf.cik.as_deref())?;
    if let Some(prev) = prev_id
        && leaf.issuer_id.as_str() <= prev
    {
        return Err(Error::Integrity(
            "partitioned manifest leaves are not strictly sorted by issuer_id".into(),
        ));
    }
    for h in [
        &leaf.issuer_hash,
        &leaf.market_hash,
        &leaf.macro_hash,
        &leaf.leaf_hash,
    ] {
        validate_hash(h)?;
    }
    if leaf.macro_hash != expected_macro_hash {
        return Err(Error::Integrity(
            "leaf macro_hash disagrees with manifest macro_hash".into(),
        ));
    }
    let expected_leaf = compute_leaf_hash(
        &leaf.issuer_id,
        leaf.cik.as_deref(),
        &leaf.issuer_hash,
        &leaf.market_hash,
        &leaf.macro_hash,
    );
    if expected_leaf != leaf.leaf_hash {
        return Err(Error::Integrity(format!(
            "leaf hash mismatch in manifest for issuer {}",
            leaf.issuer_id
        )));
    }
    Ok(())
}

fn record_market_tickers(
    securities: &[Security],
    seen_tickers: &mut BTreeSet<String>,
    total_securities: &mut usize,
) -> Result<()> {
    for security in securities {
        if !seen_tickers.insert(security.ticker.clone()) {
            return Err(Error::Integrity(format!(
                "duplicate ticker {} across market partitions",
                security.ticker
            )));
        }
        *total_securities = total_securities
            .checked_add(1)
            .ok_or_else(|| Error::Limit("security count overflow".into()))?;
        if *total_securities > MAX_PARTITIONED_SECURITIES {
            return Err(Error::Limit(format!(
                "snapshot securities exceed {MAX_PARTITIONED_SECURITIES}"
            )));
        }
    }
    Ok(())
}

fn load_issuer_partition(
    issuers_dir: &Path,
    issuer_hash: &str,
    expected_id: &str,
    expected_cik: Option<&str>,
) -> Result<IssuerPartition> {
    let bytes = read_cas_object(issuers_dir, issuer_hash, MAX_MANIFEST_BYTES)?;
    let part: IssuerPartition = serde_json::from_slice(&bytes)?;
    if part.schema_version != PARTITIONED_MANIFEST_SCHEMA_VERSION {
        return Err(Error::Integrity(
            "unsupported issuer partition schema version".into(),
        ));
    }
    if part.issuer.id != expected_id || part.issuer.cik.as_deref() != expected_cik {
        return Err(Error::Integrity(format!(
            "issuer partition {issuer_hash} identity disagrees with index"
        )));
    }
    validate_evidence_bounds(
        &part.payloads,
        &part.attempts,
        &part.gaps,
        "issuer partition",
    )?;
    Ok(part)
}

fn load_market_partition(
    markets_dir: &Path,
    market_hash: &str,
    expected_id: &str,
) -> Result<MarketPartition> {
    let bytes = read_cas_object(markets_dir, market_hash, MAX_MANIFEST_BYTES)?;
    let part: MarketPartition = serde_json::from_slice(&bytes)?;
    if part.schema_version != PARTITIONED_MANIFEST_SCHEMA_VERSION {
        return Err(Error::Integrity(
            "unsupported market partition schema version".into(),
        ));
    }
    if part.securities.len() > MAX_PARTITIONED_SECURITIES {
        return Err(Error::Limit(format!(
            "market partition securities exceed {MAX_PARTITIONED_SECURITIES}"
        )));
    }
    if part.issuer_id != expected_id || part.securities.iter().any(|s| s.issuer_id != expected_id) {
        return Err(Error::Integrity(format!(
            "market partition {market_hash} issuer_id disagrees with index"
        )));
    }
    validate_evidence_bounds(
        &part.payloads,
        &part.attempts,
        &part.gaps,
        "market partition",
    )?;
    Ok(part)
}

fn mode_label(mode: &SnapshotMode) -> &'static str {
    match mode {
        SnapshotMode::Fixture => "fixture",
        SnapshotMode::Live => "live",
    }
}

// ---------------------------------------------------------------------------
// Deterministic canonicalization
// ---------------------------------------------------------------------------

fn canonicalize_issuer_partition(part: &mut IssuerPartition) {
    part.schema_version = PARTITIONED_MANIFEST_SCHEMA_VERSION;
    canonicalize_issuer(&mut part.issuer);
    canonicalize_evidence(&mut part.payloads, &mut part.attempts, &mut part.gaps);
}

fn canonicalize_market_partition(part: &mut MarketPartition) {
    part.schema_version = PARTITIONED_MANIFEST_SCHEMA_VERSION;
    part.securities
        .sort_unstable_by(|a, b| (&a.ticker, &a.issuer_id).cmp(&(&b.ticker, &b.issuer_id)));
    for security in &mut part.securities {
        canonicalize_security(security);
    }
    canonicalize_evidence(&mut part.payloads, &mut part.attempts, &mut part.gaps);
}

fn canonicalize_macro_partition(part: &mut MacroPartition) {
    part.schema_version = PARTITIONED_MANIFEST_SCHEMA_VERSION;
    part.universe.etf_only.sort_unstable();
    part.universe.feed_only.sort_unstable();
    canonicalize_macro_series(&mut part.macro_series);
    canonicalize_evidence(&mut part.payloads, &mut part.attempts, &mut part.gaps);
}

fn canonicalize_issuer(issuer: &mut Issuer) {
    issuer.filings.sort_unstable_by(|a, b| {
        (&a.filing_date, &a.accession).cmp(&(&b.filing_date, &b.accession))
    });
    issuer.annuals.sort_unstable_by(|a, b| {
        (a.fiscal_year, &a.period_end).cmp(&(b.fiscal_year, &b.period_end))
    });
    for annual in &mut issuer.annuals {
        for obs in annual.fields.values_mut() {
            normalize_observation(obs);
        }
    }
    issuer
        .sec_annuals
        .sort_unstable_by(|a, b| a.period_end.cmp(&b.period_end));
}

fn canonicalize_security(security: &mut Security) {
    normalize_observation(&mut security.price);
    security.splits.sort_unstable_by(|a, b| a.date.cmp(&b.date));
    for split in &mut security.splits {
        normalize_observation(&mut split.numerator);
        normalize_observation(&mut split.denominator);
    }
}

fn canonicalize_macro_series(macro_series: &mut [MacroSeries]) {
    macro_series.sort_unstable_by(|a, b| a.series_id.cmp(&b.series_id));
    for series in macro_series {
        series
            .observations
            .sort_unstable_by(|a, b| a.date.cmp(&b.date));
        for obs in &mut series.observations {
            normalize_observation(&mut obs.value);
        }
    }
}

fn canonicalize_evidence(
    payloads: &mut Vec<PayloadRef>,
    attempts: &mut Vec<FetchAttempt>,
    gaps: &mut Vec<Gap>,
) {
    payloads.sort_unstable_by(compare_payload);
    payloads.dedup();
    attempts.sort_unstable_by(compare_attempt);
    attempts.dedup();
    gaps.sort_unstable();
    gaps.dedup();
}

fn normalize_observation(observation: &mut Observation) {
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

// ---------------------------------------------------------------------------
// Bounded JSON serialization, CAS filesystem I/O, and SQLite setup
// ---------------------------------------------------------------------------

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
            .ok_or_else(|| std::io::Error::other("length overflow"))?;
        if size > self.limit {
            return Err(std::io::Error::other(
                "serialized object exceeds size limit",
            ));
        }
        if size > self.bytes.capacity() {
            let doubled = match self.bytes.capacity().checked_mul(2) {
                Some(cap) => cap,
                None => self.limit,
            };
            let capacity = doubled.max(size).min(self.limit);
            let additional = capacity
                .checked_sub(self.bytes.len())
                .ok_or_else(|| std::io::Error::other("capacity underflow"))?;
            self.bytes
                .try_reserve_exact(additional)
                .map_err(|_| std::io::Error::other("allocation failed"))?;
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialize_bounded<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let limit =
        usize::try_from(MAX_MANIFEST_BYTES).map_err(|_| Error::Limit("manifest limit".into()))?;
    let mut buffer = BoundedBuffer {
        bytes: Vec::new(),
        limit,
    };
    match serde_json::to_writer(&mut buffer, value) {
        Ok(()) => Ok(buffer.bytes),
        Err(error) if error.is_io() => Err(Error::Limit(
            "serialized partition exceeds size budget".into(),
        )),
        Err(error) => Err(Error::Json(error)),
    }
}

fn require_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(Error::Integrity(
            "partitioned store directory is not a regular directory".into(),
        ));
    }
    Ok(())
}

fn require_file(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(Error::Integrity(
            "partitioned store object is not a regular file".into(),
        ));
    }
    Ok(())
}

fn reject_existing_non_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !m.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(Error::Integrity("database is not a regular file".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}

fn sync_directory(directory: &Path) -> Result<()> {
    require_directory(directory)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn prepare_root(root: &Path) -> Result<PathBuf> {
    if root.components().count() > MAX_PATH_COMPONENTS {
        return Err(Error::Limit("store path depth exceeded".into()));
    }
    fs::create_dir_all(root)?;
    require_directory(root)?;
    let root = fs::canonicalize(root)?;
    if root.components().count() > MAX_PATH_COMPONENTS {
        return Err(Error::Limit("canonical store path depth exceeded".into()));
    }
    for name in ["issuers", "markets", "macros", "manifests"] {
        let dir = root.join(name);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Error::Io(e)),
        }
        require_directory(&dir)?;
        sync_directory(&dir)?;
    }
    for ancestor in root.ancestors().take(MAX_PATH_COMPONENTS) {
        sync_directory(ancestor)?;
    }
    Ok(root)
}

fn configure_database(connection: &mut Connection) -> Result<()> {
    connection.busy_timeout(Duration::from_secs(30))?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    connection.pragma_update(None, "journal_mode", "DELETE")?;
    connection.pragma_update(None, "synchronous", "EXTRA")?;
    connection.pragma_update(None, "cache_size", -65536_i64)?;
    connection.pragma_update(None, "temp_store", "MEMORY")?;
    connection.pragma_update(None, "mmap_size", 268_435_456_i64)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != 0 && version != DATABASE_VERSION {
        return Err(Error::Invalid(
            "unsupported partitioned store database version".into(),
        ));
    }
    tx.execute_batch(PARTITIONED_SCHEMA)?;
    if version == 0 {
        tx.pragma_update(None, "user_version", DATABASE_VERSION)?;
    }
    tx.commit()?;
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
    bytes
        .try_reserve_exact(size)
        .map_err(|_| Error::Limit("object allocation failed".into()))?;
    bytes.resize(size, 0);
    file.read_exact(&mut bytes)?;
    let mut extra = [0_u8; 1];
    if file.read(&mut extra)? != 0 {
        return Err(Error::Integrity("object changed while reading".into()));
    }
    Ok(bytes)
}

fn read_cas_object(directory: &Path, hash: &str, limit: u64) -> Result<Vec<u8>> {
    validate_hash(hash)?;
    require_directory(directory)?;
    let path = directory.join(hash);
    let bytes = match read_regular_file(&path, limit) {
        Ok(bytes) => bytes,
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::NotFound(format!("CAS object {hash} not found")));
        }
        Err(e) => return Err(e),
    };
    if sha256(&bytes) != hash {
        return Err(Error::Integrity(format!(
            "CAS object {hash} failed SHA-256 verification"
        )));
    }
    Ok(bytes)
}

fn next_temporary_sequence() -> Result<u64> {
    for _attempt in 0..MAX_TEMP_ATTEMPTS {
        let current = TEMP_SEQUENCE.load(AtomicOrdering::Relaxed);
        let next = current
            .checked_add(1)
            .ok_or_else(|| Error::Limit("temp sequence exhausted".into()))?;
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

fn temporary_file(directory: &Path) -> Result<(PathBuf, File)> {
    for _attempt in 0..MAX_TEMP_ATTEMPTS {
        let seq = next_temporary_sequence()?;
        let path = directory.join(format!(".pending-{}-{seq}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Error::Io(e)),
        }
    }
    Err(Error::Limit("temporary file retry limit".into()))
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

fn link_cas_object(
    mut file: File,
    temporary: &Path,
    destination: &Path,
    bytes: &[u8],
) -> Result<()> {
    file.write_all(bytes)?;
    file.flush()?;
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)?;
    file.sync_all()?;
    match fs::hard_link(temporary, destination) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            existing_object_matches(destination, bytes)
        }
        Err(e) => Err(Error::Io(e)),
    }
}

fn write_cas_object(directory: &Path, bytes: &[u8], sync_dir: bool) -> Result<(String, bool)> {
    let hash = sha256(bytes);
    validate_hash(&hash)?;
    require_directory(directory)?;
    let destination = directory.join(&hash);
    match fs::symlink_metadata(&destination) {
        Ok(_) => {
            existing_object_matches(&destination, bytes)?;
            return Ok((hash, false));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::Io(e)),
    }
    let (temporary, file) = temporary_file(directory)?;
    let result = link_cas_object(file, &temporary, &destination, bytes);
    let cleanup = fs::remove_file(&temporary);
    match (result, cleanup) {
        (Ok(()), Ok(())) => {
            if sync_dir {
                sync_directory(directory)?;
            }
            Ok((hash, true))
        }
        (Err(e), Ok(())) => Err(e),
        (Ok(()), Err(e)) => Err(Error::Io(e)),
        (Err(e), Err(ce)) => Err(Error::Io(std::io::Error::other(format!(
            "{e}; cleanup failed: {ce}"
        )))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AnnualRecord, DatedObservation, ExcludedSponsorPosition, FilingEvidence, Observation,
        Provenance,
    };
    use rust_decimal::Decimal;
    use std::collections::BTreeMap;

    fn prov(hash: &str, period: Option<&str>, unit: &str) -> Provenance {
        Provenance {
            payload_hash: hash.to_string(),
            source: "synthetic:test".to_string(),
            location: "row:1".to_string(),
            fiscal_period: period.map(str::to_string),
            unit: unit.to_string(),
            retrieved_at: "2026-12-01T00:00:00Z".to_string(),
            transformations: vec![],
        }
    }

    fn pref(hash: &str, dataset: Dataset, subject: Option<&str>, bytes: u64) -> PayloadRef {
        PayloadRef {
            hash: hash.to_string(),
            source: "synthetic:test".to_string(),
            dataset,
            subject: subject.map(str::to_string),
            retrieved_at: "2026-12-01T00:00:00Z".to_string(),
            bytes,
        }
    }

    fn make_issuer(id: &str, cik: Option<&str>, name: &str, payload_hash: &str) -> Issuer {
        let mut fields = BTreeMap::new();
        fields.insert(
            "revenue".to_string(),
            Observation::Value {
                amount: Decimal::from(1_000_000_i64),
                provenance: prov(payload_hash, Some("2025-12-31"), "USD"),
            },
        );
        Issuer {
            id: id.to_string(),
            cik: cik.map(str::to_string),
            cik_provenance: None,
            name: name.to_string(),
            sector: Some("Technology".to_string()),
            industry: Some("SIC 3571 Electronic Computers".to_string()),
            annuals: vec![AnnualRecord {
                fiscal_year: 2025,
                period_end: "2025-12-31".to_string(),
                currency: "USD".to_string(),
                fields,
            }],
            sec_annuals: vec![],
            filings: vec![FilingEvidence {
                form: "10-K".to_string(),
                accession: format!("0000000001-26-{id}"),
                filing_date: "2026-02-15".to_string(),
                report_date: Some("2025-12-31".to_string()),
                primary_document: "annual.htm".to_string(),
                items: None,
                amended_annual: false,
                non_reliance: false,
            }],
            filing_history_complete: Some(true),
        }
    }

    fn make_security(ticker: &str, issuer_id: &str, price: i64, payload_hash: &str) -> Security {
        Security {
            ticker: ticker.to_string(),
            issuer_id: issuer_id.to_string(),
            exchange: Some("NASDAQ".to_string()),
            price: Observation::Value {
                amount: Decimal::from(price),
                provenance: prov(payload_hash, Some("2026-12-01"), "USD_per_share"),
            },
            price_date: Some("2026-12-01".to_string()),
            splits: vec![],
            split_history_coverage: None,
            share_basis: Some("basic".to_string()),
            share_basis_override: None,
            price_history: None,
        }
    }

    fn make_multi_issuer_snapshot() -> Snapshot {
        let policy_hash = sha256(b"policy:v1");
        let (h_aapl_inc, h_aapl_px) = (sha256(b"aapl-inc"), sha256(b"aapl-px"));
        let (h_msft_inc, h_msft_px) = (sha256(b"msft-inc"), sha256(b"msft-px"));
        let (h_brk_inc, h_brk_px) = (sha256(b"brk-inc"), sha256(b"brk-px"));
        let h_macro = sha256(b"macro-ig");
        Snapshot {
            schema_version: SCHEMA_VERSION,
            producer_version: "0.2.5".to_string(),
            as_of: "2026-12-01".to_string(),
            captured_at: "2026-12-01T18:00:00Z".to_string(),
            mode: SnapshotMode::Fixture,
            policy_hash: policy_hash.clone(),
            financial_basis: None,
            derived_from_snapshot: None,
            universe: Universe {
                source: "sp500_fixture".to_string(),
                membership_complete: true,
                cross_check: "matched".to_string(),
                etf_only: vec!["ONLY_ETF".to_string()],
                feed_only: vec![],
                sponsor_position_count: Some(4),
                non_equity_positions: vec![ExcludedSponsorPosition {
                    row_id: "cash-1".to_string(),
                    ticker: None,
                    name: "USD Cash".to_string(),
                    reason: "cash".to_string(),
                }],
            },
            issuers: vec![
                make_issuer(
                    "cik:0000320193",
                    Some("0000320193"),
                    "Apple Inc.",
                    &h_aapl_inc,
                ),
                make_issuer(
                    "cik:0000789019",
                    Some("0000789019"),
                    "Microsoft Corp.",
                    &h_msft_inc,
                ),
                make_issuer(
                    "cik:0001067983",
                    Some("0001067983"),
                    "Berkshire Hathaway",
                    &h_brk_inc,
                ),
            ],
            securities: vec![
                make_security("AAPL", "cik:0000320193", 230, &h_aapl_px),
                make_security("MSFT", "cik:0000789019", 420, &h_msft_px),
                make_security("BRK.A", "cik:0001067983", 700_000, &h_brk_px),
                make_security("BRK.B", "cik:0001067983", 460, &h_brk_px),
            ],
            macro_series: vec![MacroSeries {
                series_id: "BAMLC0A0CM".to_string(),
                observations: vec![DatedObservation {
                    date: "2026-12-01".to_string(),
                    value: Observation::Value {
                        amount: Decimal::from(5),
                        provenance: prov(&h_macro, Some("2026-12-01"), "percent"),
                    },
                }],
            }],
            payloads: vec![
                pref(&policy_hash, Dataset::Policy, None, 10),
                pref(&h_aapl_inc, Dataset::Income, Some("cik:0000320193"), 100),
                pref(&h_aapl_px, Dataset::Prices, Some("AAPL"), 50),
                pref(&h_msft_inc, Dataset::Income, Some("cik:0000789019"), 100),
                pref(&h_msft_px, Dataset::Prices, Some("MSFT"), 50),
                pref(&h_brk_inc, Dataset::Income, Some("cik:0001067983"), 100),
                pref(&h_brk_px, Dataset::Prices, Some("BRK.B"), 50),
                pref(&h_macro, Dataset::IgYield, Some("BAMLC0A0CM"), 40),
            ],
            attempts: vec![FetchAttempt {
                source: "policy".to_string(),
                dataset: Dataset::Policy,
                subject: None,
                state: AttemptState::Success,
                payload_hash: Some(policy_hash),
                detail: "ok".to_string(),
            }],
            gaps: vec![
                Gap {
                    subject: Some("AAPL".to_string()),
                    dataset: Dataset::Splits,
                    code: "partial_split_history".to_string(),
                    detail: "market gap".to_string(),
                },
                Gap {
                    subject: Some("cik:0000789019".to_string()),
                    dataset: Dataset::SecSubmissions,
                    code: "minor_note".to_string(),
                    detail: "issuer gap".to_string(),
                },
                Gap {
                    subject: None,
                    dataset: Dataset::Constituents,
                    code: "etf_only_row".to_string(),
                    detail: "macro gap".to_string(),
                },
            ],
        }
    }

    #[test]
    fn merkle_tree_empty_single_and_odd_counts_are_deterministic() -> Result<()> {
        assert_eq!(compute_merkle_root(&[]), sha256(b"empty:v1"));
        assert_eq!(try_compute_merkle_root(&[])?, sha256(b"empty:v1"));
        let g = sha256(b"macro");
        let leaf = |id: &str, cik: Option<&str>, i: &str, m: &str| {
            let (ih, mh) = (sha256(i.as_bytes()), sha256(m.as_bytes()));
            IssuerMerkleLeaf {
                issuer_id: id.to_string(),
                cik: cik.map(str::to_string),
                leaf_hash: compute_leaf_hash(id, cik, &ih, &mh, &g),
                issuer_hash: ih,
                market_hash: mh,
                macro_hash: g.clone(),
            }
        };
        let (l1, l2, l3) = (
            leaf("a", Some("0001"), "i1", "m1"),
            leaf("b", None, "i2", "m2"),
            leaf("c", Some("0003"), "i3", "m3"),
        );
        assert_eq!(compute_merkle_root(std::slice::from_ref(&l1)), l1.leaf_hash);

        let mut h_pair = Sha256::new();
        h_pair.update(b"node:v1:");
        h_pair.update(l1.leaf_hash.as_bytes());
        h_pair.update(l2.leaf_hash.as_bytes());
        let left_parent = format!("{:x}", h_pair.finalize());

        let mut h_root = Sha256::new();
        h_root.update(b"node:v1:");
        h_root.update(left_parent.as_bytes());
        h_root.update(l3.leaf_hash.as_bytes());
        let expected_root = format!("{:x}", h_root.finalize());
        assert_eq!(
            compute_merkle_root(&[l1.clone(), l2.clone(), l3.clone()]),
            expected_root
        );
        assert_eq!(try_compute_merkle_root(&[l1, l2, l3])?, expected_root);
        Ok(())
    }

    #[test]
    fn publish_verify_lookup_and_materialize_multi_issuer_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = PartitionedStore::open(dir.path())?;
        let snapshot = make_multi_issuer_snapshot();
        let snapshot_id = store.publish_snapshot(&snapshot)?;
        assert_eq!(store.publish_snapshot(&snapshot)?, snapshot_id);

        let manifest_len = fs::metadata(store.root().join("manifests").join(&snapshot_id))?.len();
        let full_len = u64::try_from(serde_json::to_vec(&snapshot)?.len())
            .map_err(|_| Error::Limit("len".into()))?;
        assert!(manifest_len < full_len);

        let report = store.verify_all(&snapshot_id)?;
        assert_eq!(report.issuer_count, 3);
        assert_eq!(report.verified_issuer_objects, 3);
        assert_eq!(report.verified_market_objects, 3);

        let (brk_issuer, brk_market) = store.load_issuer_bundle(&snapshot_id, "cik:0001067983")?;
        assert_eq!(brk_issuer.issuer.name, "Berkshire Hathaway");
        assert_eq!(brk_market.securities.len(), 2);
        assert_eq!(brk_market.payloads.len(), 1);

        let by_cik = store.load_by_cik(&snapshot_id, "0000320193")?;
        assert!(by_cik.is_some());
        if let Some((aapl_issuer, aapl_market)) = by_cik {
            assert_eq!(aapl_issuer.issuer.id, "cik:0000320193");
            assert_eq!(aapl_market.gaps.len(), 1);
        }
        assert!(store.load_by_cik(&snapshot_id, "9999999999")?.is_none());

        let materialized = store.materialize_snapshot(&snapshot_id)?;
        assert_eq!(materialized.issuers.len(), 3);
        assert_eq!(materialized.securities.len(), 4);
        assert_eq!(materialized.payloads.len(), snapshot.payloads.len());
        assert_eq!(materialized.attempts.len(), snapshot.attempts.len());
        assert_eq!(materialized.gaps.len(), snapshot.gaps.len());
        assert_eq!(materialized.macro_series, snapshot.macro_series);
        Ok(())
    }

    #[test]
    fn zero_copy_issuer_supplement_reuses_untouched_hashes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = PartitionedStore::open(dir.path())?;
        let parent_id = store.publish_snapshot(&make_multi_issuer_snapshot())?;
        let parent_manifest = store.load_manifest(&parent_id)?;

        let (mut aapl_part, _) = store.load_issuer_bundle(&parent_id, "cik:0000320193")?;
        aapl_part.issuer.sector = Some("Consumer & Hardware".to_string());
        aapl_part.gaps.push(Gap {
            subject: Some("cik:0000320193".to_string()),
            dataset: Dataset::SecCompanyFacts,
            code: "stage2_verified".to_string(),
            detail: "Stage 2 deep verification complete".to_string(),
        });

        let derived_id =
            store.publish_issuer_supplement(&parent_id, vec![aapl_part], "2026-12-01T19:00:00Z")?;
        assert_ne!(derived_id, parent_id);
        let derived_manifest = store.load_manifest(&derived_id)?;
        assert_eq!(
            derived_manifest.derived_from_snapshot.as_deref(),
            Some(parent_id.as_str())
        );
        assert_eq!(derived_manifest.macro_hash, parent_manifest.macro_hash);
        assert_ne!(derived_manifest.merkle_root, parent_manifest.merkle_root);

        fn find_leaf<'a>(
            m: &'a PartitionedSnapshotManifest,
            id: &str,
        ) -> Result<&'a IssuerMerkleLeaf> {
            m.leaves
                .iter()
                .find(|l| l.issuer_id == id)
                .ok_or_else(|| Error::NotFound(id.into()))
        }
        let (pa, da) = (
            find_leaf(&parent_manifest, "cik:0000320193")?,
            find_leaf(&derived_manifest, "cik:0000320193")?,
        );
        assert_ne!(da.issuer_hash, pa.issuer_hash);
        assert_eq!(da.market_hash, pa.market_hash);
        assert_ne!(da.leaf_hash, pa.leaf_hash);
        for untouched in ["cik:0000789019", "cik:0001067983"] {
            assert_eq!(
                find_leaf(&parent_manifest, untouched)?,
                find_leaf(&derived_manifest, untouched)?
            );
        }
        assert_eq!(store.verify_all(&derived_id)?.issuer_count, 3);

        let mut survivors = BTreeSet::new();
        survivors.insert("cik:0000320193".to_string());
        survivors.insert("cik:0001067983".to_string());
        let subset = store.materialize_subset(&derived_id, &survivors)?;
        assert_eq!(subset.issuers.len(), 2);
        assert_eq!(subset.securities.len(), 3);
        assert!(subset.issuers.iter().all(|i| i.id != "cik:0000789019"));
        assert_eq!(subset.macro_series.len(), 1);

        survivors.insert("cik:missing".to_string());
        assert!(matches!(
            store.materialize_subset(&derived_id, &survivors),
            Err(Error::NotFound(_))
        ));
        Ok(())
    }

    #[test]
    fn tamper_detection_rejects_mutated_objects_and_merkle_root() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = PartitionedStore::open(dir.path())?;
        let snapshot_id = store.publish_snapshot(&make_multi_issuer_snapshot())?;
        let manifest = store.load_manifest(&snapshot_id)?;

        let first_leaf = manifest
            .leaves
            .first()
            .ok_or_else(|| Error::NotFound("first leaf".into()))?;
        let issuer_path = store.root().join("issuers").join(&first_leaf.issuer_hash);
        let mut perms = fs::metadata(&issuer_path)?.permissions();
        perms.set_readonly(false);
        fs::set_permissions(&issuer_path, perms)?;
        let mut tampered = fs::read(&issuer_path)?;
        tampered.push(b' ');
        fs::write(&issuer_path, &tampered)?;

        assert!(matches!(
            store.load_issuer_bundle(&snapshot_id, &first_leaf.issuer_id),
            Err(Error::Integrity(_))
        ));
        assert!(matches!(
            store.verify_all(&snapshot_id),
            Err(Error::Integrity(_))
        ));

        let manifest_path = store.root().join("manifests").join(&snapshot_id);
        let mut m_perms = fs::metadata(&manifest_path)?.permissions();
        m_perms.set_readonly(false);
        fs::set_permissions(&manifest_path, m_perms)?;
        let mut tampered_manifest = manifest.clone();
        tampered_manifest.merkle_root = sha256(b"forged-root");
        let forged_bytes = serde_json::to_vec(&tampered_manifest)?;
        fs::write(&manifest_path, &forged_bytes)?;
        assert!(matches!(
            store.load_manifest(&snapshot_id),
            Err(Error::Integrity(_))
        ));

        let forged_id = sha256(&forged_bytes);
        fs::write(
            store.root().join("manifests").join(&forged_id),
            &forged_bytes,
        )?;
        assert!(matches!(
            store.load_manifest(&forged_id),
            Err(Error::Integrity(_))
        ));
        Ok(())
    }

    #[test]
    fn snapshot_header_rejects_excess_macro_series_and_accumulator_rejects_excess_securities()
    -> Result<()> {
        let mut snapshot = make_multi_issuer_snapshot();
        snapshot.macro_series.clear();
        for idx in 0..=MAX_PARTITIONED_MACRO_SERIES {
            snapshot.macro_series.push(MacroSeries {
                series_id: format!("SERIES_{idx}"),
                observations: vec![],
            });
        }
        assert!(matches!(
            validate_snapshot_header(&snapshot),
            Err(Error::Limit(_))
        ));

        let macro_part = MacroPartition {
            schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
            universe: snapshot.universe.clone(),
            macro_series: vec![],
            payloads: vec![],
            attempts: vec![],
            gaps: vec![],
        };
        let mut acc = SnapshotAccumulator::new(macro_part, 2)?;
        let h_px = sha256(b"px");
        let h_inc = sha256(b"inc");
        let mut full_securities = Vec::new();
        full_securities
            .try_reserve_exact(MAX_PARTITIONED_SECURITIES)
            .map_err(|_| Error::Limit("test alloc".into()))?;
        for idx in 0..MAX_PARTITIONED_SECURITIES {
            full_securities.push(make_security(
                &format!("T{idx}"),
                "cik:0000320193",
                100,
                &h_px,
            ));
        }
        acc.push_pair(
            IssuerPartition {
                schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
                issuer: make_issuer("cik:0000320193", Some("0000320193"), "Apple", &h_inc),
                payloads: vec![],
                attempts: vec![],
                gaps: vec![],
            },
            MarketPartition {
                schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
                issuer_id: "cik:0000320193".to_string(),
                securities: full_securities,
                payloads: vec![],
                attempts: vec![],
                gaps: vec![],
            },
        )?;
        let overflow_res = acc.push_pair(
            IssuerPartition {
                schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
                issuer: make_issuer("cik:0000789019", Some("0000789019"), "Microsoft", &h_inc),
                payloads: vec![],
                attempts: vec![],
                gaps: vec![],
            },
            MarketPartition {
                schema_version: PARTITIONED_MANIFEST_SCHEMA_VERSION,
                issuer_id: "cik:0000789019".to_string(),
                securities: vec![make_security("MSFT", "cik:0000789019", 420, &h_px)],
                payloads: vec![],
                attempts: vec![],
                gaps: vec![],
            },
        );
        assert!(matches!(overflow_res, Err(Error::Limit(_))));
        assert_eq!(acc.securities.len(), MAX_PARTITIONED_SECURITIES);
        assert_eq!(acc.issuers.len(), 1);
        Ok(())
    }
}
