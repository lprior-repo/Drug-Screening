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
        b"answer A",
    )?;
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
    assert_eq!(archive.get_by_hash(&second.hash)?, b"answer A");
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
    let readonly = Archive::open_read_only(directory.path())?;
    assert_eq!(
        readonly.current(ArtifactKind::Run, &first.key)?,
        Some(first)
    );
    assert_eq!(fs::metadata(index)?.len(), before);
    Ok(())
}
