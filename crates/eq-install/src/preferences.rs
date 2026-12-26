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

/// Volume and file ID. They tell directories apart however their paths are
/// spelled, but on Unix only until the next restart: device numbers follow the
/// order in which drives are found, and Linux numbers the files on an exFAT
/// drive anew with every mount.
pub(crate) fn volume_and_file(directory: &Path) -> Result<(u64, u64)> {
    #[cfg(unix)]
    let (volume, index) = {
        use std::os::unix::fs::MetadataExt;
        let meta = directory.metadata()?;
        (meta.dev(), meta.ino())
    };
    #[cfg(windows)]
    let (volume, index) = {
        let handle = winapi_util::Handle::from_path_any(directory)?;
        let info = winapi_util::file::information(&handle)?;
        (info.volume_serial_number(), info.file_index())
    };
    ensure!(
        volume != 0 && index != 0,
        "Cannot identify installation folder"
    );
    Ok((volume, index))
}

// Ordinary client selection can survive a device number change. Permission
// to seed or use a helper stays bound to the actual volume and file.
pub(crate) fn identity(path: &Path) -> Result<(Root, String, String)> {
    identify(path, Purpose::Enrollment)
}

pub(crate) fn client_identity(path: &Path) -> Result<(Root, String, String)> {
    identify(path, Purpose::ClientChoice)
}

#[derive(Clone, Copy)]
enum Purpose {
    Enrollment,
    ClientChoice,
}

fn directory_key(
    purpose: Purpose,
    volume: u64,
    index: u64,
    created: Option<u128>,
    exfat: bool,
) -> String {
    match (purpose, created) {
        (Purpose::ClientChoice, Some(time)) if exfat => format!("created:{time}"),
        (Purpose::ClientChoice, Some(time)) if cfg!(unix) => format!("file:{index}:{time}"),
        (_, Some(time)) => format!("{volume}:{index}:{time}"),
        (_, None) => format!("file:{volume}:{index}"),
    }
}

#[test]
fn a_shared_birth_time_never_grants_another_folder_consent() {
    for created in [Some(42), None] {
        let key = |v, i| directory_key(Purpose::Enrollment, v, i, created, true);
        assert_ne!(key(1, 2), key(1, 3));
        assert_ne!(key(1, 2), key(2, 2));
    }
    let choice = |v, i, exfat| directory_key(Purpose::ClientChoice, v, i, Some(42), exfat);
    assert_ne!(choice(1, 2, false), choice(1, 3, false));
    assert_eq!(choice(1, 2, true), choice(2, 3, true));
    if cfg!(unix) {
        assert_eq!(choice(1, 2, false), choice(2, 2, false));
    }
}

fn identify(path: &Path, purpose: Purpose) -> Result<(Root, String, String)> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "Choose an absolute installation path without '..'"
    );
    let root = Root::open(path)?;
    let location = digest(root.path.as_os_str().as_encoded_bytes())?;
    let (volume, index) = volume_and_file(&root.path)?;
    let created = root.path.metadata()?.created();
    let created = created
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|time| time.as_nanos())
        .filter(|time| *time != 0);
    // Linux assigns new inode numbers to exFAT files at each mount.
    #[cfg(target_os = "linux")]
    let exfat = matches!(purpose, Purpose::ClientChoice)
        && rustix::fs::statfs(&root.path).is_ok_and(|fs| fs.f_type == 0x2011_bab0);
    #[cfg(not(target_os = "linux"))]
    let exfat = false;
    let directory = directory_key(purpose, volume, index, created, exfat);
    let directory = digest(directory.as_bytes())?;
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
