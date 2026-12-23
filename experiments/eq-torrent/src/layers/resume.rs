//! Untrusted file checkpoints for approved layer downloads. The cache
//! carries no manifest, selection, version, or seed consent.
use crate::{
    Selection, active,
    seed_storage::{hex, open_single},
};
use anyhow::{Context, Result, ensure};
use eq_install::{Control, Entry};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

const DIRECTORY: &str = ".eq-launcher-resume-v1";
const LOCK: &str = "download.lock";

// One slot per selected path. A new release retires stale bytes in place.
// Flat names avoid opening arbitrary paths supplied by a past job.
fn slot(entry: &Entry) -> PathBuf {
    format!("{}.part", hex(&Sha256::digest(entry.path.as_bytes()))).into()
}

pub(super) struct Cache {
    directory: PathBuf,
    lock: File,
}

impl Cache {
    pub(super) fn open(parent: &Path) -> Result<Self> {
        let directory = parent.join(DIRECTORY);
        let create = || {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(&directory)
            }
            #[cfg(not(unix))]
            fs::create_dir(&directory)
        };
        match create() {
            Ok(()) => drop(File::create_new(directory.join(LOCK))?),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                // A crash between creating/removing the lock and the parent
                // can leave the reserved directory empty. Recreate it with
                // private permissions. A nonempty or linked tree must fail.
                if fs::symlink_metadata(directory.join(LOCK))
                    .is_err_and(|e| e.kind() == ErrorKind::NotFound)
                {
                    crate::check_stage(&directory)?;
                    fs::remove_dir(&directory)?;
                    create()?;
                    drop(File::create_new(directory.join(LOCK))?);
                }
            }
            Err(e) => return Err(e.into()),
        }
        // Do not adopt an unrelated directory or a redirected lock.
        let lock = open_single(parent, &Path::new(DIRECTORY).join(LOCK))
            .context("Invalid torrent resume directory")?;
        ensure!(lock.metadata()?.len() == 0, "Invalid torrent resume lock");
        lock.try_lock()
            .context("Another torrent repair is active")?;
        Ok(Self { directory, lock })
    }

    pub(super) fn path(&self) -> &Path {
        &self.directory
    }

    fn candidate(&self, name: &Path) -> Result<File> {
        let parent = self.directory.parent().context("No resume parent")?;
        open_single(parent, &Path::new(DIRECTORY).join(name))
            .context("Unsafe or unreadable torrent resume file")
    }

    // Even a partial write can have the expected length when pieces arrive
    // out of order. Hash complete files against the current release.
    fn matches(&self, entry: &Entry, name: &Path, control: &Control<'_>) -> Result<bool> {
        let path = self.directory.join(name);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
            Ok(meta) => ensure!(meta.is_file(), "Invalid torrent resume file"),
        }
        let mut file = self.candidate(name)?;
        if file.metadata()?.len() == entry.size {
            let mut sha = Sha256::new();
            let mut buf = [0; 64 * 1024];
            let mut remaining = entry.size;
            while remaining != 0 {
                active(control.cancel)?;
                let n = remaining.min(buf.len() as u64) as usize;
                file.read_exact(&mut buf[..n])?;
                sha.update(&buf[..n]);
                remaining -= n as u64;
            }
            if hex(&sha.finalize()) == entry.sha256 {
                return Ok(true);
            }
        }
        // Never let the torrent engine open a pre-existing file writable.
        drop(file);
        active(control.cancel)?;
        fs::remove_file(path)?;
        Ok(false)
    }

    pub(super) fn restore(
        &self,
        selection: &mut Selection,
        files: &[Entry],
        control: &Control<'_>,
    ) -> Result<()> {
        let mut ids: Vec<_> = selection.paths.keys().copied().collect();
        ids.sort_unstable();
        ensure!(ids.len() == files.len(), "Invalid resume selection");
        for (id, entry) in ids.into_iter().zip(files) {
            active(control.cancel)?;
            ensure!(
                selection.paths[&id] == Path::new(&entry.path),
                "Invalid resume order"
            );
            let name = slot(entry);
            if self.matches(entry, &name, control)? {
                // A boundary piece can still be requested, but unselected
                // bytes stay in the engine's bounded RAM spill.
                selection.paths.remove(&id);
                selection.sizes.remove(&id);
                selection.total -= usize::try_from(entry.size)?;
            } else {
                selection.paths.insert(id, name);
            }
        }
        Ok(())
    }

    // Move into the fresh private donor only after all layers complete.
    // torrent::staged independently verifies the entire result before apply.
    pub(super) fn finish(self, files: &[Entry], stage: &Path, control: &Control<'_>) -> Result<()> {
        for entry in files {
            active(control.cancel)?;
            let name = slot(entry);
            let file = self.candidate(&name)?;
            ensure!(
                file.metadata()?.len() == entry.size,
                "Resume file size changed"
            );
            let target = stage.join(&entry.path);
            let mut pending = tempfile::TempPath::try_from_path(self.directory.join(name))?;
            pending.disable_cleanup(true); // Retain the checkpoint on failure.
            pending.persist_noclobber(target)?;
        }
        // Never recursively remove the cache. Other interrupted selections
        // may still have pending files here.
        if self
            .directory
            .read_dir()?
            .all(|item| item.is_ok_and(|e| e.file_name() == LOCK))
        {
            fs::remove_file(self.directory.join(LOCK))?;
            drop(self.lock);
            fs::remove_dir(self.directory)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_install::Kind;
    use std::sync::atomic::AtomicBool;

    fn entry(bytes: &[u8]) -> Entry {
        Entry {
            path: "maps/example.txt".into(),
            component: "example".into(),
            kind: Kind::Map,
            size: bytes.len() as u64,
            sha256: hex(&Sha256::digest(bytes)),
        }
    }

    #[test]
    fn new_pack_rechecks_content_and_discards_incomplete_or_superseded_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().canonicalize()?;
        let cache = Cache::open(&parent)?;
        assert!(Cache::open(&parent).is_err());
        let old = entry(b"version1");
        let new = entry(b"version2");
        let name = slot(&new);
        assert_eq!(name, slot(&old));
        let path = cache.path().join(&name);
        let ctl = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        fs::write(&path, b"version1")?;
        assert!(cache.matches(&old, &name, &ctl)?);
        drop(cache);
        let cache = Cache::open(&parent)?;
        assert!(!cache.matches(&new, &name, &ctl)?);
        assert!(!path.exists());
        for bad in [b"ver".as_slice(), b"\0\0\0\0ion2", b"version2 extra"] {
            fs::write(&path, bad)?;
            assert!(!cache.matches(&new, &name, &ctl)?);
            assert!(!path.exists());
        }
        fs::write(&path, b"version2")?;
        let cancelled = Control {
            cancel: &AtomicBool::new(true),
            progress: &|_, _| {},
        };
        assert!(cache.matches(&new, &name, &cancelled).is_err());
        assert!(cache.matches(&new, &name, &ctl)?);
        Ok(())
    }

    #[test]
    fn recovers_empty_directory_after_interrupted_lock_creation_or_cleanup() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().canonicalize()?;
        let directory = parent.join(DIRECTORY);
        fs::create_dir(&directory)?;
        let cache = Cache::open(&parent)?;
        assert!(directory.join(LOCK).is_file());
        assert!(Cache::open(&parent).is_err());
        drop(cache);
        fs::remove_file(directory.join(LOCK))?;
        let cache = Cache::open(&parent)?;
        let ctl = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        cache.finish(&[], &parent, &ctl)?;
        assert!(!directory.exists());
        Ok(())
    }

    #[test]
    fn checkpoint_refuses_linked_or_unowned_files_without_modifying_them() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().canonicalize()?;
        fs::create_dir(parent.join(DIRECTORY))?;
        let unknown = parent.join(DIRECTORY).join("unknown.dat");
        fs::write(&unknown, b"do not remove")?;
        assert!(Cache::open(&parent).is_err());
        assert_eq!(fs::read(&unknown)?, b"do not remove");
        fs::remove_file(unknown)?;
        fs::remove_dir(parent.join(DIRECTORY))?;
        #[cfg(unix)]
        {
            let empty = parent.join("elsewhere");
            fs::create_dir(&empty)?;
            std::os::unix::fs::symlink(&empty, parent.join(DIRECTORY))?;
            assert!(Cache::open(&parent).is_err());
            assert!(empty.read_dir()?.next().is_none());
            fs::remove_file(parent.join(DIRECTORY))?;
        }
        let cache = Cache::open(&parent)?;
        let victim = parent.join("original");
        fs::write(&victim, b"unrelated")?;
        let file = entry(b"payload");
        let name = slot(&file);
        let path = cache.path().join(&name);
        fs::hard_link(&victim, &path)?;
        let ctl = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        assert!(cache.matches(&file, &name, &ctl).is_err());
        assert_eq!(fs::read(&path)?, b"unrelated");
        #[cfg(unix)]
        {
            fs::remove_file(&path)?;
            std::os::unix::fs::symlink(&victim, &path)?;
            assert!(cache.matches(&file, &name, &ctl).is_err());
        }
        assert_eq!(fs::read(&victim)?, b"unrelated");
        Ok(())
    }
}
