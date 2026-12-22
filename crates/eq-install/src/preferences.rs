//! Shared, bounded JSON preferences in a private per-user directory.
use crate::repair::Root;
use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, time::UNIX_EPOCH};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(crate) trait Preference: Serialize + DeserializeOwned + Eq {
    const MAX_BYTES: u64;
    fn validate(&self) -> Result<()>;
}

fn absolute(path: &Path) -> Result<PathBuf> {
    ensure!(
        !path.components().any(|part| part == Component::ParentDir),
        "Invalid settings path"
    );
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("Missing settings filename")?;
    crate::manifest::validate_path(name)?;
    Ok(std::path::absolute(path)?)
}

// Inspect ancestors first, including dangling symlinks and Windows junctions.
// Limit the actual read even if the file changes after the metadata check.
pub(crate) fn read_bytes(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = match fs::symlink_metadata(part) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                meta.file_attributes() & 0x400 == 0,
                "Settings path contains a reparse point"
            );
        }
        ensure!(!meta.is_symlink(), "Settings path contains a link");
        if part == path {
            ensure!(meta.is_file(), "Expected a regular settings file");
            ensure!(meta.len() <= limit, "Settings file is too large");
        } else {
            ensure!(meta.is_dir(), "Expected a settings directory");
        }
    }
    let file = File::open(path)?;
    #[cfg(windows)]
    let links = winapi_util::file::information(&file)?.number_of_links();
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&file.metadata()?);
    #[cfg(any(windows, unix))]
    ensure!(links == 1, "Settings file has multiple hard links");
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "Settings file is too large");
    Ok(Some(bytes))
}

fn read<T: Preference>(path: &Path) -> Result<Option<T>> {
    let Some(bytes) = read_bytes(path, T::MAX_BYTES)? else {
        return Ok(None);
    };
    let settings: T = serde_json::from_slice(&bytes).context("Invalid settings file")?;
    settings.validate()?;
    Ok(Some(settings))
}

pub(crate) fn load<T: Preference>(path: &Path) -> Result<Option<T>> {
    read(&absolute(path)?)
}

/// Atomically publish validated settings through a sibling temporary file.
/// Refuse to replace malformed settings or a file changed while staging.
pub(crate) fn save<T: Preference>(path: &Path, settings: &T) -> Result<()> {
    settings.validate()?;
    let path = absolute(path)?;
    let previous = read::<T>(&path)?;
    let mut bytes = serde_json::to_vec_pretty(settings)?;
    bytes.push(b'\n');
    ensure!(
        bytes.len() as u64 <= T::MAX_BYTES,
        "Settings file is too large"
    );
    let parent = path.parent().context("Missing settings directory")?;
    fs::create_dir_all(parent)?;
    crate::space::existing_directory(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    ensure!(
        read::<T>(&path)? == previous,
        "Settings changed while saving"
    );
    if previous.is_some() {
        temp.persist(&path)?;
    } else {
        temp.persist_noclobber(&path)?;
    }
    Ok(())
}

fn digest(bytes: &[u8]) -> Result<String> {
    let mut key = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(key, "{byte:02x}")?;
    }
    Ok(key)
}

// The path distinguishes installations even when an old directory is moved.
// The volume, file ID and birth time reject a replacement at the same path,
// including reuse of an inode. Changes to files inside do not change the directory identity.
pub(crate) fn identity(path: &Path) -> Result<(Root, String, String)> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "Choose an absolute installation path without '..'"
    );
    let root = Root::open(path)?;
    let location = digest(root.path.as_os_str().as_encoded_bytes())?;
    let meta = root.path.metadata()?;
    let created = meta
        .created()
        .context("Cannot determine installation creation time")?
        .duration_since(UNIX_EPOCH)?
        .as_nanos();
    #[cfg(unix)]
    let (volume, index) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(windows)]
    let (volume, index) = {
        let handle = winapi_util::Handle::from_path_any(&root.path)?;
        let info = winapi_util::file::information(&handle)?;
        (info.volume_serial_number(), info.file_index())
    };
    ensure!(
        volume != 0 && index != 0 && created != 0,
        "Cannot identify installation folder"
    );
    let directory = digest(format!("{volume}:{index}:{created}").as_bytes())?;
    root.check()?;
    Ok((root, location, directory))
}

pub(crate) fn read_settings<T: Preference>(
    settings_path: &Path,
    folder: &Root,
) -> Result<Option<T>> {
    let settings = load::<T>(settings_path)?;
    // The preference helper has checked existing ancestors for links. Check
    // directory identity too, to catch aliases such as alternate drive names.
    for parent in std::path::absolute(settings_path)?.ancestors().skip(1) {
        ensure!(
            !parent.try_exists()? || !same_file::is_same_file(parent, &folder.path)?,
            "Store preferences outside the installation"
        );
    }
    folder.check()?;
    Ok(settings)
}
