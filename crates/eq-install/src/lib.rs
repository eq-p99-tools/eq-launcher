//! Shared installation contracts. All paths in manifests use forward slashes.
use std::fs::Metadata;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::Result;
use serde::{Deserialize, Serialize};

pub mod allow;
pub mod cursors;
mod github;
pub mod installation;
pub mod launcher_update;
mod lock;
pub mod ma_store;
pub mod ma_update;
pub mod manifest;
pub mod ninjalooter;
pub mod pack_download;
pub mod packs;
pub mod play;
mod preferences;
pub mod proxy_install;
pub mod repair;
pub mod resources;
pub mod s3d;
pub mod scan;
pub use installation::opt_in as seeding;
pub mod space;
pub mod sso;
pub mod titanium;
pub mod transfers;
pub mod trust;

/// Child handles are for observing exit while the launcher is open. Closing
/// the launcher must leave the game and proxy running independently.
fn independent_command(exe: &Path) -> std::process::Command {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

/// Per-user settings shared by the desktop and command-line tools.
pub fn config_dir() -> Result<std::path::PathBuf> {
    #[cfg(not(target_os = "macos"))]
    use std::path::PathBuf;
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::home_dir().map(|p| p.join("Library/Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".config")));
    Ok(base
        .filter(|p| p.is_absolute())
        .ok_or_else(|| anyhow::anyhow!("No user settings directory"))?
        .join("eq-launcher"))
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn macos_uses_application_support_without_foreign_releases() -> Result<()> {
    let base = config_dir()?;
    assert!(base.is_absolute() && base.ends_with("Library/Application Support/eq-launcher"));
    assert!(proxy_install::supported());
    assert!(ma_store::host_target().is_err());
    assert!(!ma_update::configured() && !ma_update::signed_updates_available());
    let folder = tempfile::tempdir()?;
    let control = Control {
        cancel: &AtomicBool::new(false),
        progress: &|_, _| {},
    };
    assert!(proxy_install::existing(folder.path(), &control)?.is_none());
    assert!(std::fs::read_dir(folder.path())?.next().is_none());
    Ok(())
}

pub fn transfer_settings_path() -> Result<std::path::PathBuf> {
    Ok(config_dir()?.join("transfers.json"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Required,
    Map,
    Skin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub component: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    /// Server owner resolved from the manifest. Never infer this from a file name
    /// or accept it from an imported selection.
    #[serde(skip)]
    pub server_component: Option<String>,
    pub revision: String,
    pub generation: String,
    pub files: Vec<Entry>,
    pub excluded: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Verified,
    Missing,
    SizeMismatch,
    HashMismatch,
    Unreadable,
    Customized,
    Unexpected,
    Excluded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub path: String,
    pub state: State,
    /// Observed bytes for a readable mismatch, including a customized map or skin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<Fingerprint>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub revision: String,
    pub findings: Vec<Finding>,
}

pub struct Control<'a> {
    pub cancel: &'a AtomicBool,
    pub progress: &'a dyn Fn(usize, usize),
}

pub fn hash_file(path: &Path, control: &Control<'_>) -> Result<String> {
    Ok(fingerprint(path, control)?.sha256)
}

// Count the same bytes we hash so a stale metadata length can't become part
// of an exception for a different file.
fn fingerprint(path: &Path, control: &Control<'_>) -> Result<Fingerprint> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut size = 0;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        anyhow::ensure!(
            !control.cancel.load(std::sync::atomic::Ordering::Relaxed),
            "cancelled"
        );
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hash.update(&buf[..n]);
    }
    let sha256 = trust::hex(&hash.finalize());
    Ok(Fingerprint { size, sha256 })
}

/// Whether a path leads elsewhere: a symlink or, on Windows, any reparse point.
fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}
