use std::fs;

use screener::archive::{Archive, ArtifactKind};
use tempfile::tempdir;

#[test]
fn versions_are_immutable_and_current_selection_pins_the_version()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempdir()?;
    let mut archive = Archive::open(directory.path())?;
    let fingerprint_a = "a".repeat(64);
    let fingerprint_b = "b".repeat(64);
    let first = archive.put_and_select(
        ArtifactKind::Answer,
        "issuer:1/light",
        Some(&fingerprint_a),
        b"answer A",
    )?;
    let second = archive.put(
        ArtifactKind::Answer,
        "issuer:1/light",
        Some(&fingerprint_b),
        b"answer B",
    )?;
    assert_ne!(first.hash, second.hash);
    assert_eq!(
        archive.current(ArtifactKind::Answer, "issuer:1/light")?,
        Some(first.clone())
    );
    assert!(Archive::is_fresh(&first, &fingerprint_a)?);
    assert!(!Archive::is_fresh(&first, &fingerprint_b)?);
    archive.select_current_version(ArtifactKind::Answer, "issuer:1/light", second.version)?;
    assert_eq!(
        archive.current(ArtifactKind::Answer, "issuer:1/light")?,
        Some(second.clone())
    );
    assert_eq!(archive.read(&first)?, b"answer A");
    assert_eq!(archive.read(&second)?, b"answer B");
    assert_eq!(archive.get_by_hash(&first.hash)?, b"answer A");
    assert_eq!(archive.get_by_hash(&second.hash)?, b"answer B");
    assert_eq!(
        archive.versions(ArtifactKind::Answer, "issuer:1/light")?,
        vec![first, second]
    );
    Ok(())
}

#[test]
fn current_prefix_is_stable_and_read_only_open_does_not_mutate()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempdir()?;
    let mut archive = Archive::open(directory.path())?;
    let first = archive.put_and_select(ArtifactKind::Run, "snapshot:1/run:1", None, b"run one")?;
    let second = archive.put(ArtifactKind::Run, "snapshot:1/run:1", None, b"run one v2")?;
    archive.put_and_select(ArtifactKind::Run, "snapshot:1/run:2", None, b"run two")?;
    assert_eq!(
        archive
            .current_prefix(ArtifactKind::Run, "snapshot:1/")?
            .len(),
        2
    );
    drop(archive);
    let index = directory.path().join("archive/index.sqlite3");
    let before = fs::metadata(&index)?.len();
    let mut readonly = Archive::open_read_only(directory.path())?;
    assert_eq!(
        readonly.current(ArtifactKind::Run, &first.key)?,
        Some(first.clone())
    );
    let objects = directory.path().join("archive/objects");
    let rejected_object = objects.join(screener::model::sha256(b"new object"));
    assert!(
        readonly
            .put(ArtifactKind::Run, "snapshot:1/new", None, b"new object")
            .is_err()
    );
    assert!(
        readonly
            .put_and_select(ArtifactKind::Run, "snapshot:1/new", None, b"new object")
            .is_err()
    );
    assert!(
        readonly
            .select_current(ArtifactKind::Run, &first.key, &second.hash)
            .is_err()
    );
    assert!(
        readonly
            .select_current_version(ArtifactKind::Run, &first.key, second.version)
            .is_err()
    );
    assert_eq!(
        readonly.current(ArtifactKind::Run, &first.key)?,
        Some(first.clone())
    );
    assert!(!rejected_object.exists());
    assert_eq!(fs::metadata(index)?.len(), before);
    Ok(())
}

#[test]
fn archive_enforces_foreign_key_on_current_artifacts() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempdir()?;
    drop(Archive::open(directory.path())?);
    let index = directory.path().join("archive/index.sqlite3");
    let conn = rusqlite::Connection::open(&index)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let orphan = conn.execute(
        "INSERT INTO current_artifacts(kind, artifact_key, version) VALUES ('run', 'missing/key', 1)",
        [],
    );
    assert!(orphan.is_err());
    Ok(())
}

#[test]
fn read_only_open_refuses_wal_without_creating_shared_memory()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempdir()?;
    drop(Archive::open(directory.path())?);
    let index = directory.path().join("archive/index.sqlite3");
    let connection = rusqlite::Connection::open(&index)?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    connection.close().map_err(|(_, error)| error)?;
    let before = fs::metadata(&index)?.len();
    assert!(Archive::open_read_only(directory.path()).is_err());
    assert_eq!(fs::metadata(index)?.len(), before);
    assert!(!directory.path().join("archive/index.sqlite3-shm").exists());
    Ok(())
}

#[test]
fn tampered_object_is_rejected_on_read() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempdir()?;
    let mut archive = Archive::open(directory.path())?;
    let stored = archive.put_and_select(
        ArtifactKind::Answer,
        "issuer:1/tamper",
        None,
        b"integrity payload",
    )?;
    let object_path = directory.path().join("archive/objects").join(&stored.hash);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&object_path, fs::Permissions::from_mode(0o600))?;
    }
    fs::write(&object_path, b"corrupted payload")?;
    assert!(archive.read(&stored).is_err());
    assert!(archive.get_by_hash(&stored.hash).is_err());
    Ok(())
}
