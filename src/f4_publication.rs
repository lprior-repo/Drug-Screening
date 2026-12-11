//! Weekly reports are immutable generations. Readers follow a single atomic
//! directory alias so a failed update leaves the previous complete bundle visible.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use screener::error::{Error, Result};

pub(super) const F4_FILE: &str = "f4.json";
pub(super) const REVIEW_FILE: &str = "review-items.json";
pub(super) const REPORT_FILE: &str = "report.md";
pub(super) const ANSWERS_FILE: &str = "review-answers.json";
pub(super) const PREVIOUS_FILE: &str = "previous-f4.json";

const KNOWN_FILES: [&str; 7] = [
    F4_FILE,
    REVIEW_FILE,
    REPORT_FILE,
    ANSWERS_FILE,
    PREVIOUS_FILE,
    "stage1.json",
    "stage2-filing-plan.json",
];

pub(super) struct Publication {
    destination: PathBuf,
    parent: PathBuf,
    history: PathBuf,
    legacy: PathBuf,
    _lease: File,
}

impl Publication {
    pub(super) fn lock(destination: &Path) -> Result<Self> {
        let name = destination.file_name().ok_or_else(|| {
            Error::Invalid("give the report bundle its own output directory".into())
        })?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| Path::new("."), |p| p);
        fs::create_dir_all(parent)?;
        let parent = fs::canonicalize(parent)?;
        let mut hidden = OsString::from(".");
        hidden.push(name);
        hidden.push(".f4-history");
        let history = parent.join(hidden);
        fs::create_dir_all(&history)?;
        if !fs::symlink_metadata(&history)?.is_dir() {
            return Err(Error::Invalid(
                "Filter 4 history must be a local directory".into(),
            ));
        }
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(history.join("publication.lock"))?;
        lease.lock()?;
        let publication = Self {
            destination: parent.join(name),
            parent,
            legacy: history.join("legacy"),
            history,
            _lease: lease,
        };
        publication.recover_orphaned_selectors()?;
        publication.recover_interrupted_migration()?;
        publication.check_destination()?;
        publication.sweep_orphaned_generations()?;
        Ok(publication)
    }

    fn recover_orphaned_selectors(&self) -> Result<()> {
        let mut modified = false;
        for entry in fs::read_dir(&self.history)? {
            let entry = entry?;
            let is_selector = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(".selector-"));
            if !is_selector {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                let legacy_absent = matches!(
                    fs::symlink_metadata(&self.legacy),
                    Err(err) if err.kind() == io::ErrorKind::NotFound
                );
                if legacy_absent {
                    fs::rename(&path, &self.legacy)?;
                    modified = true;
                }
            } else if file_type.is_symlink() || file_type.is_file() {
                drop(fs::remove_file(&path));
                modified = true;
            }
        }
        if modified {
            File::open(&self.history)?.sync_all()?;
        }
        Ok(())
    }

    fn recover_interrupted_migration(&self) -> Result<()> {
        let dest_meta = fs::symlink_metadata(&self.destination);
        let dest_absent = matches!(&dest_meta, Err(err) if err.kind() == io::ErrorKind::NotFound);
        let dest_broken_link = matches!(&dest_meta, Ok(meta) if meta.is_symlink())
            && fs::canonicalize(&self.destination).is_err();
        let legacy_is_dir = fs::symlink_metadata(&self.legacy).is_ok_and(|meta| meta.is_dir());
        if (dest_absent || dest_broken_link) && legacy_is_dir {
            // The legacy directory was moved before an interrupted alias switch.
            // Restore the original path so existing readers keep seeing the old bundle.
            check_legacy_layout(&self.legacy)?;
            if dest_broken_link {
                fs::remove_file(&self.destination)?;
            }
            fs::rename(&self.legacy, &self.destination)?;
            File::open(&self.parent)?.sync_all()?;
            File::open(&self.history)?.sync_all()?;
        }
        Ok(())
    }

    fn sweep_orphaned_generations(&self) -> Result<()> {
        let active_target = fs::canonicalize(&self.destination).ok();
        for entry in fs::read_dir(&self.history)? {
            let entry = entry?;
            let path = entry.path();
            let is_gen = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("gen-"));
            if !is_gen || !entry.file_type()?.is_dir() {
                continue;
            }
            let canonical = fs::canonicalize(&path).ok();
            if canonical.is_some() && canonical == active_target {
                continue;
            }
            // Only remove incomplete generations (missing required bundle files).
            let complete = [F4_FILE, REVIEW_FILE, REPORT_FILE]
                .iter()
                .all(|required| path.join(required).is_file());
            if !complete {
                drop(fs::remove_dir_all(&path));
            }
        }
        Ok(())
    }

    fn check_destination(&self) -> Result<()> {
        match fs::symlink_metadata(&self.destination) {
            Ok(meta) if meta.is_symlink() => match fs::canonicalize(&self.destination) {
                Ok(target) => {
                    if target.parent() != Some(self.history.as_path()) || !target.is_dir() {
                        return Err(Error::Invalid(
                            "output link is outside this Filter 4 history".into(),
                        ));
                    }
                    Ok(())
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    let raw_target = fs::read_link(&self.destination)?;
                    let has_parent_dir = raw_target
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir));
                    let resolved = if raw_target.is_absolute() {
                        raw_target
                    } else {
                        self.parent.join(raw_target)
                    };
                    if has_parent_dir || resolved.parent() != Some(self.history.as_path()) {
                        return Err(Error::Invalid(
                            "output link is outside this Filter 4 history".into(),
                        ));
                    }
                    Ok(())
                }
                Err(err) => Err(err.into()),
            },
            Ok(meta) if meta.is_dir() => check_legacy_layout(&self.destination),
            Ok(_) => Err(Error::Invalid(
                "Filter 4 output path is not a directory".into(),
            )),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Must be consumed while the publication lock is held.
    pub(super) fn visible(&self) -> &Path {
        &self.destination
    }

    pub(super) fn publish(&self, files: &[(&str, &[u8])]) -> Result<()> {
        validate_bundle(files)?;
        let generation = self.create_generation()?;
        let result = (|| {
            files
                .iter()
                .try_for_each(|(name, bytes)| write_new(&generation.join(name), bytes))?;
            File::open(&generation)?.sync_all()?;
            File::open(&self.history)?.sync_all()?;
            self.select(&generation)
        })();
        if result.is_err() {
            let still_live = fs::canonicalize(&self.destination)
                .ok()
                .zip(fs::canonicalize(&generation).ok())
                .is_some_and(|(dest, gen_dir)| dest == gen_dir);
            if !still_live {
                drop(fs::remove_dir_all(&generation));
            }
        }
        result
    }

    fn create_generation(&self) -> Result<PathBuf> {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Invalid("system time precedes Unix epoch".into()))?
            .as_nanos();
        (0..128)
            .find_map(|sequence| {
                let path = self
                    .history
                    .join(format!("gen-{time}-{}-{sequence}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => Some(Ok(path)),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => None,
                    Err(err) => Some(Err(err.into())),
                }
            })
            .ok_or_else(|| Error::Limit("Filter 4 report generation allocation".into()))?
    }

    fn select(&self, generation: &Path) -> Result<()> {
        let relative = generation.strip_prefix(&self.parent).map_err(|_| {
            Error::Integrity("report generation is outside its publication directory".into())
        })?;
        let staging_alias = self
            .history
            .join(format!(".selector-{}", std::process::id()));
        if fs::symlink_metadata(&staging_alias).is_ok() {
            drop(fs::remove_file(&staging_alias));
        }
        let parent = File::open(&self.parent)?;
        let history = File::open(&self.history)?;
        let old_alias = match fs::read_link(&self.destination) {
            Ok(old_target) => Some(old_target),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
                ) =>
            {
                None
            }
            Err(error) => return Err(error.into()),
        };
        directory_link(relative, &staging_alias)?;
        let migrate =
            fs::symlink_metadata(&self.destination).is_ok_and(|metadata| metadata.is_dir());
        if migrate {
            if fs::symlink_metadata(&self.legacy).is_ok() {
                drop(fs::remove_file(&staging_alias));
                return Err(Error::Integrity(
                    "legacy Filter 4 directory already archived".into(),
                ));
            }
            #[cfg(target_os = "linux")]
            {
                // Single-syscall atomic exchange: readers see either the legacy
                // directory or the new generation symlink, never ENOENT (`BUG-04`).
                if let Err(error) = rustix::fs::renameat_with(
                    rustix::fs::CWD,
                    &staging_alias,
                    rustix::fs::CWD,
                    &self.destination,
                    rustix::fs::RenameFlags::EXCHANGE,
                ) {
                    drop(fs::remove_file(&staging_alias));
                    return Err(io::Error::from(error).into());
                }
                if let Err(error) = fs::rename(&staging_alias, &self.legacy) {
                    if rustix::fs::renameat_with(
                        rustix::fs::CWD,
                        &staging_alias,
                        rustix::fs::CWD,
                        &self.destination,
                        rustix::fs::RenameFlags::EXCHANGE,
                    )
                    .is_ok()
                    {
                        drop(fs::remove_file(&staging_alias));
                    }
                    return Err(error.into());
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                if let Err(error) = fs::rename(&self.destination, &self.legacy) {
                    drop(fs::remove_file(&staging_alias));
                    return Err(error.into());
                }
                if let Err(error) = fs::rename(&staging_alias, &self.destination) {
                    drop(fs::remove_file(&staging_alias));
                    fs::rename(&self.legacy, &self.destination)?;
                    return Err(error.into());
                }
            }
        } else if let Err(error) = fs::rename(&staging_alias, &self.destination) {
            drop(fs::remove_file(&staging_alias));
            return Err(error.into());
        }
        if let Err(error) = parent.sync_all().and_then(|()| history.sync_all()) {
            let restore = if let Some(old_target) = old_alias {
                directory_link(&old_target, &staging_alias)
                    .and_then(|()| fs::rename(&staging_alias, &self.destination))
            } else if migrate {
                #[cfg(target_os = "linux")]
                {
                    rustix::fs::renameat_with(
                        rustix::fs::CWD,
                        &self.legacy,
                        rustix::fs::CWD,
                        &self.destination,
                        rustix::fs::RenameFlags::EXCHANGE,
                    )
                    .map_err(io::Error::from)
                    .and_then(|()| fs::remove_file(&self.legacy))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    fs::remove_file(&self.destination)
                        .and_then(|()| fs::rename(&self.legacy, &self.destination))
                }
            } else {
                fs::remove_file(&self.destination)
            };
            restore
                .and_then(|()| parent.sync_all())
                .and_then(|()| history.sync_all())
                .map_err(|rollback| {
                Error::Integrity(format!(
                    "could not confirm report publication ({error}) or restore its previous selection ({rollback})"
                ))
            })?;
            return Err(error.into());
        }
        Ok(())
    }
}

fn check_legacy_layout(directory: &Path) -> Result<()> {
    fs::read_dir(directory)?.try_for_each(|entry| {
        let entry = entry?;
        let known = entry.file_name().to_str().is_some_and(|name| KNOWN_FILES.contains(&name));
        if !known || !entry.file_type()?.is_file() {
            return Err(Error::Invalid("legacy report directory contains unrelated files; choose a dedicated output directory".into()));
        }
        Ok(())
    })
}

fn validate_bundle(files: &[(&str, &[u8])]) -> Result<()> {
    let names = files.iter().map(|(name, _)| *name).collect::<BTreeSet<_>>();
    if names.len() != files.len()
        || names.iter().any(|name| !KNOWN_FILES.contains(name))
        || [F4_FILE, REVIEW_FILE, REPORT_FILE]
            .into_iter()
            .any(|name| !names.contains(name))
    {
        return Err(Error::Integrity("invalid Filter 4 report file set".into()));
    }
    Ok(())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(unix)]
fn directory_link(target: &Path, alias: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, alias)
}

#[cfg(windows)]
fn directory_link(target: &Path, alias: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_dir(target, alias)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_research_across_replacement_and_rejects_incomplete_bundles() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("week");
        fs::create_dir(&destination)?;
        fs::write(destination.join(ANSWERS_FILE), b"previous review")?;
        let publication = Publication::lock(&destination)?;
        let bundle: [(&str, &[u8]); 3] = [
            (F4_FILE, b"first facts"),
            (REVIEW_FILE, b"first questions"),
            (REPORT_FILE, b"first report"),
        ];
        publication.publish(&bundle)?;
        let prior_generation = fs::canonicalize(&destination)?;
        assert_eq!(
            fs::read(publication.legacy.join(ANSWERS_FILE))?,
            b"previous review"
        );
        assert!(publication.publish(&bundle[..1]).is_err());
        assert_eq!(fs::canonicalize(&destination)?, prior_generation);
        assert_eq!(fs::read(destination.join(REPORT_FILE))?, b"first report");
        let updated: [(&str, &[u8]); 3] = [
            (F4_FILE, b"new facts"),
            (REVIEW_FILE, b"new questions"),
            (REPORT_FILE, b"new report"),
        ];
        publication.publish(&updated)?;
        assert_eq!(fs::read(destination.join(REPORT_FILE))?, b"new report");
        assert_eq!(
            fs::read(prior_generation.join(REPORT_FILE))?,
            b"first report"
        );
        Ok(())
    }

    #[test]
    fn reopens_legacy_bundle_after_an_interrupted_initial_switch() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("week");
        fs::create_dir(&destination)?;
        fs::write(destination.join(REPORT_FILE), b"original")?;
        let publication = Publication::lock(&destination)?;
        fs::rename(&destination, &publication.legacy)?;
        let interrupted = publication.create_generation()?;
        fs::write(interrupted.join(F4_FILE), b"unpublished work")?;
        drop(publication);
        let recovered = Publication::lock(&destination)?;
        assert_eq!(
            fs::read(recovered.visible().join(REPORT_FILE))?,
            b"original"
        );
        assert!(!recovered.visible().join(F4_FILE).exists());
        Ok(())
    }

    #[test]
    fn publish_cleans_up_generation_when_select_fails_and_lock_sweeps_orphans() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("week");
        fs::create_dir(&destination)?;
        fs::write(destination.join(REPORT_FILE), b"original")?;
        let publication = Publication::lock(&destination)?;
        // Pre-create legacy directory so select() fails during legacy migration.
        fs::create_dir(&publication.legacy)?;
        let bundle: [(&str, &[u8]); 3] = [
            (F4_FILE, b"facts"),
            (REVIEW_FILE, b"questions"),
            (REPORT_FILE, b"report"),
        ];
        assert!(matches!(
            publication.publish(&bundle),
            Err(Error::Integrity(_))
        ));
        let remaining_gens = fs::read_dir(&publication.history)?
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("gen-"))
            })
            .count();
        assert_eq!(remaining_gens, 0);
        // Simulate an orphaned incomplete gen-* left by a crashed process.
        fs::remove_dir(&publication.legacy)?;
        let orphan = publication.create_generation()?;
        fs::write(orphan.join(F4_FILE), b"partial")?;
        drop(publication);
        let _reopened = Publication::lock(&destination)?;
        assert!(!orphan.exists());
        Ok(())
    }

    #[test]
    fn lock_recovers_dangling_symlink_inside_history_and_rejects_external_link() -> Result<()> {
        let root = tempfile::tempdir()?;
        let destination = root.path().join("week");
        let publication = Publication::lock(&destination)?;
        let bundle: [(&str, &[u8]); 3] = [
            (F4_FILE, b"first facts"),
            (REVIEW_FILE, b"first questions"),
            (REPORT_FILE, b"first report"),
        ];
        publication.publish(&bundle)?;
        let generation = fs::canonicalize(&destination)?;
        drop(publication);
        fs::remove_dir_all(&generation)?;
        let recovered = Publication::lock(&destination)?;
        recovered.publish(&bundle)?;
        assert_eq!(fs::read(destination.join(REPORT_FILE))?, b"first report");
        drop(recovered);

        let outside = root.path().join("outside");
        let external_dest = root.path().join("external");
        directory_link(&outside, &external_dest)?;
        assert!(Publication::lock(&external_dest).is_err());
        Ok(())
    }
}
