//! Append-only storage for research packs, answer versions, run results and decisions.
//!
//! Artifact bytes are addressed by SHA-256 and never replaced. SQLite tracks each
//! immutable version and an explicitly mutable current-selection pointer. A source
//! fingerprint lets callers determine whether an answer still refers to current
//! filing evidence without rewriting its history.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::model::{sha256, validate_hash};

/// Run results can retain bounded per-company outputs and input references.
/// Research packs and answer files share this upper bound for uniform reads.
pub const MAX_ARTIFACT_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_ARTIFACT_KEY: usize = 512;
const MAX_VERSIONS: usize = 100_000;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS artifacts (
  kind TEXT NOT NULL, artifact_key TEXT NOT NULL, version INTEGER NOT NULL CHECK(version > 0),
  hash TEXT NOT NULL CHECK(length(hash) = 64), source_fingerprint TEXT,
  bytes INTEGER NOT NULL CHECK(bytes >= 0),
  PRIMARY KEY(kind, artifact_key, version)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS artifact_hash ON artifacts(hash);
CREATE TABLE IF NOT EXISTS current_artifacts (
  kind TEXT NOT NULL, artifact_key TEXT NOT NULL, version INTEGER NOT NULL CHECK(version > 0),
  PRIMARY KEY(kind, artifact_key),
  FOREIGN KEY(kind, artifact_key, version) REFERENCES artifacts(kind, artifact_key, version)
) WITHOUT ROWID;
PRAGMA user_version = 1;";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Pack,
    Answer,
    Run,
    Note,
    Decision,
}

impl ArtifactKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pack => "pack",
            Self::Answer => "answer",
            Self::Run => "run",
            Self::Note => "note",
            Self::Decision => "decision",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ArtifactRef {
    pub kind: ArtifactKind,
    pub key: String,
    pub version: u64,
    pub hash: String,
    pub source_fingerprint: Option<String>,
    pub bytes: u64,
}

/// Content-addressed research archive. `put` only appends; current selection is
/// changed separately so historical answers and runs remain addressable.
pub struct Archive {
    root: PathBuf,
    connection: Connection,
    read_only: bool,
}

impl Archive {
    /// Opens or creates the archive at `root/archive`.
    pub fn open(root: &Path) -> Result<Self> {
        let base = root.join("archive");
        let created = !base.exists();
        create_directory(&base)?;
        let objects = base.join("objects");
        let objects_created = !objects.exists();
        create_directory(&objects)?;
        let database = base.join("index.sqlite3");
        reject_link_or_nonfile(&database)?;
        let connection = Connection::open_with_flags(
            database,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let current_version: u32 =
            connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if current_version > 1 {
            return Err(Error::Integrity(
                "unsupported archive schema version".into(),
            ));
        }
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.pragma_update(None, "journal_mode", "DELETE")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        connection.execute_batch(SCHEMA)?;
        if created || objects_created {
            File::open(&base)?.sync_all()?;
            if created {
                File::open(root)?.sync_all()?;
            }
        }
        Ok(Self {
            root: base,
            connection,
            read_only: false,
        })
    }

    /// Opens an existing archive without creating or modifying files.
    pub fn open_read_only(root: &Path) -> Result<Self> {
        let base = root.join("archive");
        require_directory(&base)?;
        require_directory(&base.join("objects"))?;
        let database = base.join("index.sqlite3");
        require_file(&database)?;
        validate_read_only_header(&database)?;
        let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != 1 {
            return Err(Error::Integrity(
                "unsupported archive schema version".into(),
            ));
        }
        Ok(Self {
            root: base,
            connection,
            read_only: true,
        })
    }

    /// Adds a new immutable version and returns its stable content reference.
    /// Identical content is still versioned as a distinct user submission.
    pub fn put(
        &mut self,
        kind: ArtifactKind,
        key: &str,
        source_fingerprint: Option<&str>,
        bytes: &[u8],
    ) -> Result<ArtifactRef> {
        self.put_inner(kind, key, source_fingerprint, bytes, false)
    }

    /// Adds a version and atomically selects it as current in one SQLite transaction.
    pub fn put_and_select(
        &mut self,
        kind: ArtifactKind,
        key: &str,
        source_fingerprint: Option<&str>,
        bytes: &[u8],
    ) -> Result<ArtifactRef> {
        self.put_inner(kind, key, source_fingerprint, bytes, true)
    }

    fn put_inner(
        &mut self,
        kind: ArtifactKind,
        key: &str,
        source_fingerprint: Option<&str>,
        bytes: &[u8],
        select: bool,
    ) -> Result<ArtifactRef> {
        if self.read_only {
            return Err(Error::Invalid("archive is read-only".into()));
        }
        validate_key(key)?;
        if bytes.is_empty() {
            return Err(Error::Invalid("archive artifact must not be empty".into()));
        }
        if u64::try_from(bytes.len()).map_err(|_| Error::Limit("artifact length".into()))?
            > MAX_ARTIFACT_BYTES
        {
            return Err(Error::Limit("archive artifact exceeds 128 MiB".into()));
        }
        if let Some(fingerprint) = source_fingerprint {
            validate_hash(fingerprint)?;
        }
        let hash = sha256(bytes);
        let object = self.object_path(&hash)?;
        write_immutable(&object, bytes)?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM artifacts WHERE kind=?1 AND artifact_key=?2",
            params![kind.as_str(), key],
            |row| row.get(0),
        )?;
        let count = usize::try_from(count)
            .map_err(|_| Error::Integrity("negative artifact count".into()))?;
        if count >= MAX_VERSIONS {
            return Err(Error::Limit("artifact version count exceeded".into()));
        }
        let version = u64::try_from(count)
            .map_err(|_| Error::Limit("artifact version".into()))?
            .checked_add(1)
            .ok_or_else(|| Error::Limit("artifact version overflow".into()))?;
        tx.execute(
            "INSERT INTO artifacts(kind,artifact_key,version,hash,source_fingerprint,bytes) VALUES(?1,?2,?3,?4,?5,?6)",
            params![kind.as_str(), key, i64::try_from(version).map_err(|_| Error::Limit("artifact version".into()))?, hash,
                source_fingerprint, i64::try_from(bytes.len()).map_err(|_| Error::Limit("artifact size".into()))?],
        )?;
        if select {
            tx.execute("INSERT INTO current_artifacts(kind,artifact_key,version) VALUES(?1,?2,?3) ON CONFLICT(kind,artifact_key) DO UPDATE SET version=excluded.version", params![kind.as_str(), key, i64::try_from(version).map_err(|_| Error::Limit("artifact version".into()))?])?;
        }
        tx.commit()?;
        Ok(ArtifactRef {
            kind,
            key: key.into(),
            version,
            hash,
            source_fingerprint: source_fingerprint.map(str::to_owned),
            bytes: u64::try_from(bytes.len()).map_err(|_| Error::Limit("artifact size".into()))?,
        })
    }

    /// Returns a verified byte copy for an artifact reference.
    pub fn read(&self, reference: &ArtifactRef) -> Result<Vec<u8>> {
        validate_artifact_ref(reference)?;
        let recorded = find_version(
            &self.connection,
            reference.kind,
            &reference.key,
            reference.version,
        )?;
        if recorded != *reference {
            return Err(Error::Integrity(
                "artifact reference does not match the archive index".into(),
            ));
        }
        let path = self.object_path(&reference.hash)?;
        require_file(&path)?;
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.len() != reference.bytes
            || metadata.len() > MAX_ARTIFACT_BYTES
        {
            return Err(Error::Integrity(
                "archive object size or type mismatch".into(),
            ));
        }
        let capacity =
            usize::try_from(metadata.len()).map_err(|_| Error::Limit("artifact size".into()))?;
        let mut bytes = Vec::with_capacity(capacity);
        file.take(MAX_ARTIFACT_BYTES + 1).read_to_end(&mut bytes)?;
        if sha256(&bytes) != reference.hash {
            return Err(Error::Integrity("archive object hash mismatch".into()));
        }
        Ok(bytes)
    }

    /// Lists all retained versions in ascending version order.
    pub fn versions(&self, kind: ArtifactKind, key: &str) -> Result<Vec<ArtifactRef>> {
        validate_key(key)?;
        let mut statement = self.connection.prepare(
            "SELECT version,hash,source_fingerprint,bytes FROM artifacts WHERE kind=?1 AND artifact_key=?2 ORDER BY version ASC LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![
                kind.as_str(),
                key,
                i64::try_from(MAX_VERSIONS + 1)
                    .map_err(|_| Error::Limit("version query limit".into()))?
            ],
            |row| {
                let version: i64 = row.get(0)?;
                let bytes: i64 = row.get(3)?;
                Ok((
                    version,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    bytes,
                ))
            },
        )?;
        let mut result = Vec::new();
        for row in rows {
            let (version, hash, fingerprint, bytes) = row?;
            if result.len() >= MAX_VERSIONS {
                return Err(Error::Limit("artifact version count exceeded".into()));
            }
            let reference = ArtifactRef {
                kind,
                key: key.into(),
                version: u64::try_from(version)
                    .map_err(|_| Error::Integrity("invalid artifact version".into()))?,
                hash,
                source_fingerprint: fingerprint,
                bytes: u64::try_from(bytes)
                    .map_err(|_| Error::Integrity("invalid artifact size".into()))?,
            };
            validate_artifact_ref(&reference)?;
            result.push(reference);
        }
        Ok(result)
    }

    /// Finds selected artifacts whose keys begin with the supplied namespace prefix.
    pub fn current_prefix(&self, kind: ArtifactKind, key_prefix: &str) -> Result<Vec<ArtifactRef>> {
        if key_prefix.len() > MAX_ARTIFACT_KEY || key_prefix.chars().any(char::is_control) {
            return Err(Error::Invalid("invalid archive key prefix".into()));
        }
        let mut statement = self.connection.prepare(
            "SELECT a.artifact_key,a.version,a.hash,a.source_fingerprint,a.bytes FROM current_artifacts c JOIN artifacts a ON a.kind=c.kind AND a.artifact_key=c.artifact_key AND a.version=c.version WHERE c.kind=?1 AND c.artifact_key LIKE ?2 ESCAPE '\\' ORDER BY a.artifact_key ASC LIMIT ?3",
        )?;
        let escaped = key_prefix
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("{escaped}%");
        let rows = statement.query_map(
            params![
                kind.as_str(),
                pattern,
                i64::try_from(MAX_VERSIONS + 1)
                    .map_err(|_| Error::Limit("archive query limit".into()))?
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )?;
        let mut result = Vec::new();
        for row in rows {
            let (key, version, hash, source_fingerprint, bytes) = row?;
            if result.len() >= MAX_VERSIONS {
                return Err(Error::Limit("archive query result exceeded".into()));
            }
            let reference = ArtifactRef {
                kind,
                key,
                version: u64::try_from(version)
                    .map_err(|_| Error::Integrity("invalid artifact version".into()))?,
                hash,
                source_fingerprint,
                bytes: u64::try_from(bytes)
                    .map_err(|_| Error::Integrity("invalid artifact size".into()))?,
            };
            validate_artifact_ref(&reference)?;
            result.push(reference);
        }
        Ok(result)
    }

    /// Retrieves and verifies a known content object by hash, independent of its key.
    pub fn get_by_hash(&self, hash: &str) -> Result<Vec<u8>> {
        validate_hash(hash)?;
        let path = self.object_path(hash)?;
        require_file(&path)?;
        let metadata = fs::metadata(&path)?;
        if metadata.len() > MAX_ARTIFACT_BYTES {
            return Err(Error::Limit("archive object exceeds 128 MiB".into()));
        }
        let capacity =
            usize::try_from(metadata.len()).map_err(|_| Error::Limit("artifact size".into()))?;
        let mut bytes = Vec::with_capacity(capacity);
        File::open(path)?
            .take(MAX_ARTIFACT_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if sha256(&bytes) != hash {
            return Err(Error::Integrity("archive object hash mismatch".into()));
        }
        Ok(bytes)
    }

    /// Selects one existing version as the current version for its kind and key.
    pub fn select_current(&mut self, kind: ArtifactKind, key: &str, hash: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Invalid("archive is read-only".into()));
        }
        validate_key(key)?;
        validate_hash(hash)?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: Option<i64> = tx.query_row(
            "SELECT version FROM artifacts WHERE kind=?1 AND artifact_key=?2 AND hash=?3 ORDER BY version DESC LIMIT 1",
            params![kind.as_str(), key, hash], |row| row.get(0),
        ).optional()?;
        let version = version.ok_or_else(|| {
            Error::NotFound(format!("{} artifact {key} with hash {hash}", kind.as_str()))
        })?;
        tx.execute("INSERT INTO current_artifacts(kind,artifact_key,version) VALUES(?1,?2,?3) ON CONFLICT(kind,artifact_key) DO UPDATE SET version=excluded.version", params![kind.as_str(), key, version])?;
        tx.commit()?;
        Ok(())
    }

    /// Selects an exact historical version, including when identical content was submitted more than once.
    pub fn select_current_version(
        &mut self,
        kind: ArtifactKind,
        key: &str,
        version: u64,
    ) -> Result<()> {
        if self.read_only {
            return Err(Error::Invalid("archive is read-only".into()));
        }
        validate_key(key)?;
        let version_sql = i64::try_from(version)
            .map_err(|_| Error::Invalid("invalid artifact version".into()))?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM artifacts WHERE kind=?1 AND artifact_key=?2 AND version=?3)", params![kind.as_str(), key, version_sql], |row| row.get(0))?;
        if !exists {
            return Err(Error::NotFound(format!(
                "{} version {version} for {key}",
                kind.as_str()
            )));
        }
        tx.execute("INSERT INTO current_artifacts(kind,artifact_key,version) VALUES(?1,?2,?3) ON CONFLICT(kind,artifact_key) DO UPDATE SET version=excluded.version", params![kind.as_str(), key, version_sql])?;
        tx.commit()?;
        Ok(())
    }

    /// Returns the selected version, if one has been selected.
    pub fn current(&self, kind: ArtifactKind, key: &str) -> Result<Option<ArtifactRef>> {
        validate_key(key)?;
        let row = self
            .connection
            .query_row(
                "SELECT a.version, a.hash, a.source_fingerprint, a.bytes FROM current_artifacts c JOIN artifacts a ON a.kind=c.kind AND a.artifact_key=c.artifact_key AND a.version=c.version WHERE c.kind=?1 AND c.artifact_key=?2",
                params![kind.as_str(), key],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        match row {
            Some((version, hash, source_fingerprint, bytes)) => {
                let reference = ArtifactRef {
                    kind,
                    key: key.into(),
                    version: u64::try_from(version)
                        .map_err(|_| Error::Integrity("invalid current artifact version".into()))?,
                    hash,
                    source_fingerprint,
                    bytes: u64::try_from(bytes)
                        .map_err(|_| Error::Integrity("invalid artifact size".into()))?,
                };
                validate_artifact_ref(&reference)?;
                Ok(Some(reference))
            }
            None => Ok(None),
        }
    }

    /// An answer or pack is fresh only when its captured evidence fingerprint matches.
    pub fn is_fresh(reference: &ArtifactRef, current_fingerprint: &str) -> Result<bool> {
        validate_hash(current_fingerprint)?;
        Ok(reference.source_fingerprint.as_deref() == Some(current_fingerprint))
    }

    fn object_path(&self, hash: &str) -> Result<PathBuf> {
        validate_hash(hash)?;
        Ok(self.root.join("objects").join(hash))
    }
}

fn find_version(
    connection: &Connection,
    kind: ArtifactKind,
    key: &str,
    version: u64,
) -> Result<ArtifactRef> {
    let version_sql =
        i64::try_from(version).map_err(|_| Error::Invalid("invalid artifact version".into()))?;
    let value = connection.query_row(
        "SELECT hash,source_fingerprint,bytes FROM artifacts WHERE kind=?1 AND artifact_key=?2 AND version=?3",
        params![kind.as_str(), key, version_sql], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, i64>(2)?)),
    ).optional()?.ok_or_else(|| Error::NotFound(format!("{} version {version} for {key}", kind.as_str())))?;
    let reference = ArtifactRef {
        kind,
        key: key.into(),
        version,
        hash: value.0,
        source_fingerprint: value.1,
        bytes: u64::try_from(value.2)
            .map_err(|_| Error::Integrity("invalid artifact size".into()))?,
    };
    validate_artifact_ref(&reference)?;
    Ok(reference)
}

fn validate_artifact_ref(reference: &ArtifactRef) -> Result<()> {
    validate_key(&reference.key)?;
    validate_hash(&reference.hash)?;
    if reference.version == 0 || reference.bytes > MAX_ARTIFACT_BYTES {
        return Err(Error::Integrity("invalid archive artifact bounds".into()));
    }
    if let Some(fingerprint) = &reference.source_fingerprint {
        validate_hash(fingerprint)?;
    }
    Ok(())
}

fn validate_read_only_header(database: &Path) -> Result<()> {
    let mut file = File::open(database)?;
    let mut header = [0_u8; 100];
    file.read_exact(&mut header)?;
    if header.get(..16) != Some(b"SQLite format 3\0")
        || header.get(18) != Some(&1)
        || header.get(19) != Some(&1)
    {
        return Err(Error::Integrity(
            "read-only archive requires a SQLite rollback-journal database".into(),
        ));
    }
    Ok(())
}

fn validate_key(key: &str) -> Result<()> {
    if key.is_empty()
        || key.len() > MAX_ARTIFACT_KEY
        || key.trim() != key
        || key.chars().any(char::is_control)
    {
        return Err(Error::Invalid("invalid archive artifact key".into()));
    }
    Ok(())
}

fn create_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => Err(Error::Invalid(
            "archive path is not a regular directory".into(),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path)?;
            Ok(())
        }
        Err(error) => Err(Error::Io(error)),
    }
}

fn require_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(Error::Invalid("archive directory is not regular".into()));
    }
    Ok(())
}

fn require_file(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(Error::Invalid("archive index is not a regular file".into()));
    }
    Ok(())
}

fn reject_link_or_nonfile(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Err(
            Error::Invalid("archive index path is not a regular file".into()),
        ),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::Io(error)),
    }
}

fn write_immutable(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::Invalid("archive object has no parent".into()))?;
    require_directory(parent)?;
    if path.exists() {
        require_file(path)?;
        if read_limited(
            path,
            u64::try_from(bytes.len()).map_err(|_| Error::Limit("archive object size".into()))?,
        )? != bytes
        {
            return Err(Error::Integrity(
                "conflicting bytes for content hash".into(),
            ));
        }
        return Ok(());
    }
    let mut temporary = None;
    for _attempt in 0..16 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".stage-{}-{sequence}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let mut permissions = file.metadata()?.permissions();
                permissions.set_readonly(true);
                file.set_permissions(permissions)?;
                if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                    if let Err(cleanup) = fs::remove_file(&candidate) {
                        return Err(Error::Io(std::io::Error::other(format!(
                            "{error}; temp cleanup failed: {cleanup}"
                        ))));
                    }
                    return Err(Error::Io(error));
                }
                temporary = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::Io(error)),
        }
    }
    let temporary =
        temporary.ok_or_else(|| Error::Limit("archive temp file retry limit".into()))?;
    let published = fs::hard_link(&temporary, path);
    let removed = fs::remove_file(&temporary);
    match (published, removed) {
        (Ok(()), Ok(())) => File::open(parent)?.sync_all().map_err(Error::Io),
        (Err(error), Ok(())) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            require_file(path)?;
            if read_limited(
                path,
                u64::try_from(bytes.len())
                    .map_err(|_| Error::Limit("archive object size".into()))?,
            )? != bytes
            {
                return Err(Error::Integrity(
                    "conflicting bytes for content hash".into(),
                ));
            }
            Ok(())
        }
        (Err(error), Ok(())) => Err(Error::Io(error)),
        (Ok(()), Err(error)) => Err(Error::Io(error)),
        (Err(error), Err(cleanup)) => Err(Error::Io(std::io::Error::other(format!(
            "{error}; temp cleanup failed: {cleanup}"
        )))),
    }
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    require_file(path)?;
    let metadata = fs::metadata(path)?;
    if metadata.len() > limit {
        return Err(Error::Integrity(
            "existing archive object exceeds expected size".into(),
        ));
    }
    let capacity =
        usize::try_from(metadata.len()).map_err(|_| Error::Limit("archive object size".into()))?;
    let mut bytes = Vec::with_capacity(capacity);
    File::open(path)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_err(|_| Error::Limit("archive object size".into()))? > limit {
        return Err(Error::Integrity("archive object grew beyond limit".into()));
    }
    Ok(bytes)
}
