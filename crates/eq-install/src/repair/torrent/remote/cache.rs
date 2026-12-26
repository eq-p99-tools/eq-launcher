//! One private slot per layer. The filename determines only where to look.
//! The active catalog's exact SHA-256 authorizes every hit, including after
//! a publisher replaces a torrent under the same name.
use super::*;
use crate::{lock::Lock, preferences::read_bytes, space};
use std::{
    io::Write as _,
    path::{Component, Path},
    sync::{Mutex, TryLockError},
};

// Concurrent seeding, repair and startup may all need the same descriptor.
// Serialize matching hash prefixes without holding a global network lock.
static FETCHES: [Mutex<()>; 256] = [const { Mutex::new(()) }; 256];

pub(super) fn get(
    config: &Path,
    layer: &Layer,
    cap: usize,
    control: &Control<'_>,
    fetch: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let slot = u8::from_str_radix(&layer.sha256()[..2], 16)?;
    let _guard = loop {
        check_cancel(control)?;
        match FETCHES[usize::from(slot)].try_lock() {
            Ok(lock) => break lock,
            Err(TryLockError::Poisoned(lock)) => break lock.into_inner(),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    let dir = config.join("torrent-cache");
    let path = dir.join(layer.torrent());
    let safe = config.is_absolute() && !config.components().any(|p| p == Component::ParentDir);
    let previous = match safe.then(|| read_bytes(&path, MAX_DOCUMENT as u64)) {
        Some(Ok(Some(bytes))) if layer.verify(&bytes).is_ok() => {
            check_cancel(control)?;
            ensure!(
                bytes.len() <= cap,
                "Selected torrent metadata exceeds 64 MiB"
            );
            return Ok(bytes);
        }
        Some(Ok(old)) => Some(old),
        _ => None,
    };
    check_cancel(control)?;
    let bytes = fetch()?;
    ensure!(
        bytes.len() <= cap,
        "Selected torrent metadata exceeds 64 MiB"
    );
    layer.verify(&bytes)?;
    check_cancel(control)?;
    // An unsafe or unwritable cache cannot authorize content or prevent a
    // successful foreground download. Never suppress a network or pin error.
    if let Some(old) = previous {
        let _ = save(&dir, layer, old.as_deref(), &bytes);
    }
    check_cancel(control)?;
    Ok(bytes)
}

fn save(dir: &Path, layer: &Layer, old: Option<&[u8]>, bytes: &[u8]) -> Result<()> {
    let mut dirs = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
    dirs.recursive(true).create(dir)?;
    let root = Root::open(dir)?;

    // Serialize only the space check and publication, including other
    // instances. A busy lock merely skips this opportunistic write.
    let lock = dir.join("cache.lock");
    let file = if read_bytes(&lock, 0)?.is_some() {
        File::options().read(true).write(true).open(lock)?
    } else {
        File::create_new(lock)?
    };
    let _lock = Lock::exclusive(file)?;
    let mut remaining = MAX_SELECTED - bytes.len();
    for (index, item) in dir.read_dir()?.enumerate() {
        ensure!(
            index < 256 + usize::from(old.is_some()),
            "Too many cached descriptors"
        );
        let item = item?;
        if item.file_name() != layer.torrent() {
            let meta = fs::symlink_metadata(item.path())?;
            ensure!(meta.is_file() && !linked(&meta), "Unexpected cache entry");
            remaining = remaining
                .checked_sub(usize::try_from(meta.len())?)
                .context("Torrent cache is full")?;
        }
    }
    space::check(&space::Plan {
        additions: vec![space::Allocation {
            directory: root.path.clone(),
            bytes: bytes.len() as u64,
            present: 0,
        }],
        ..Default::default()
    })?;
    let mut temp = tempfile::NamedTempFile::new_in(&root.path)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    root.check()?;
    let path = dir.join(layer.torrent());
    ensure!(
        read_bytes(&path, MAX_DOCUMENT as u64)?.as_deref() == old,
        "Torrent cache changed"
    );
    if old.is_some() {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}
