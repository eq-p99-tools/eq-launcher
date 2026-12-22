//! Manifest-selected installation in an existing EQ directory.
//! This module never executes a downloaded proxy or writes proxy settings.
mod latest;
#[cfg(target_os = "macos")]
mod mac;
use crate::titanium::fetch::Pace;
use crate::{Control, fingerprint, space, transfers::Settings};
use anyhow::{Context, Result, ensure};
pub use latest::{check_version, managed, update};
use same_file::Handle;
#[cfg(not(target_os = "macos"))]
use std::io::{BufReader, Seek, SeekFrom};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering,
};
#[cfg(not(target_os = "macos"))]
use zip::{CompressionMethod, ZipArchive};

#[derive(Clone, Debug)]
pub(crate) struct Asset {
    pub(crate) name: &'static str,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// Stable filename inside the portable installation folder.
pub fn executable_name() -> &'static str {
    if cfg!(windows) {
        "P99LoginProxy.exe"
    } else if cfg!(target_os = "macos") {
        "P99LoginProxy"
    } else {
        "P99LoginProxy.AppImage"
    }
}

/// Only these targets have an approved portable proxy release.
pub const fn supported() -> bool {
    cfg!(any(
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(target_arch = "x86_64", any(windows, target_os = "linux"))
    ))
}

pub(crate) fn require_supported() -> Result<()> {
    ensure!(
        supported(),
        "P99 Login Proxy requires Windows x64, Linux x64 or macOS"
    );
    Ok(())
}

fn check_local_size(path: &Path, name: &str, size: u64) -> Result<()> {
    space::existing_directory(path.parent().context("Missing package directory")?)?;
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Redirected proxy package"
        );
    }
    ensure!(
        meta.is_file() && meta.len() == size,
        "Expected a regular file matching {name}"
    );
    Ok(())
}

fn regular(path: &Path, size: u64) -> Result<()> {
    check_local_size(path, executable_name(), size)?;
    #[cfg(windows)]
    let links = winapi_util::file::information(&File::open(path)?)?.number_of_links();
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&path.metadata()?);
    #[cfg(any(windows, unix))]
    ensure!(links == 1, "Refusing a linked proxy executable");
    Ok(())
}

/// Offline recognition of the stable proxy filename beside eqgame.exe.
/// Missing files return None. Unknown binaries require online qualification
/// via managed(). This function never downloads, installs or alters settings.
pub fn existing(destination: &Path, control: &Control<'_>) -> Result<Option<PathBuf>> {
    require_supported()?;
    active(control)?;
    space::existing_directory(destination)?;
    match fs::symlink_metadata(latest::executable(destination)) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        entry => {
            entry?;
        }
    }
    latest::cached(destination, &crate::config_dir()?, control).map(Some)
}

fn active(control: &Control<'_>) -> Result<()> {
    ensure!(
        !control.cancel.load(Ordering::Relaxed),
        "Installation cancelled"
    );
    Ok(())
}

pub(crate) fn copy_verified(
    mut source: impl Read,
    path: &Path,
    asset: &Asset,
    rate: Option<u64>,
    offset: usize,
    total: usize,
    control: &Control<'_>,
) -> Result<()> {
    active(control)?;
    let mut out = File::create_new(path)?;
    let mut pace = Pace::new(rate)?;
    let mut buffer = vec![0u8; 128 * 1024];
    let length = usize::try_from(asset.size)?;
    let mut done = 0;
    while done < length {
        let request = pace.limit(control, buffer.len().min(length - done), std::thread::sleep)?;
        let n = source.read(&mut buffer[..request])?;
        ensure!(n != 0, "Truncated package or executable");
        pace.charge(n, control)?;
        out.write_all(&buffer[..n])?;
        done += n;
        (control.progress)(offset + done, total);
    }
    active(control)?;
    // A nonempty read at EOF also triggers the ZIP reader's CRC check.
    ensure!(
        source.read(&mut [0])? == 0,
        "Oversized package or executable"
    );
    out.sync_all()?;
    drop(out);
    let observed = fingerprint(path, control)?;
    ensure!(
        observed.size == asset.size && observed.sha256 == asset.sha256,
        "Failed SHA-256 verification for {}",
        asset.name
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn windows_member(
    mut file: File,
    expected: &str,
) -> Result<ZipArchive<BufReader<File>>> {
    // The pinned ZIP is a single-member ZIP32 archive without a comment.
    // Check the raw count because ZipArchive can coalesce identical names.
    file.seek(SeekFrom::End(-22))?;
    let mut footer = [0; 22];
    file.read_exact(&mut footer)?;
    ensure!(
        &footer[..12] == b"PK\x05\x06\0\0\0\0\x01\0\x01\0" && footer[20..] == [0; 2],
        "Expected exactly one ZIP member"
    );
    let mut header = [0; 30];
    file.rewind()?;
    file.read_exact(&mut header)?;
    let mut name = vec![0; expected.len()];
    file.read_exact(&mut name)?;
    ensure!(
        &header[..4] == b"PK\x03\x04"
            && u16::from_le_bytes([header[26], header[27]]) as usize == name.len()
            && name == expected.as_bytes(),
        "Invalid local ZIP header"
    );
    file.rewind()?;
    let archive = ZipArchive::new(BufReader::new(file))?;
    ensure!(
        archive.len() == 1 && archive.offset() == 0,
        "Expected one ZIP entry"
    );
    Ok(archive)
}

#[cfg(target_os = "macos")]
fn publish(payload: &Path, destination: &Path) -> Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        payload,
        rustix::fs::CWD,
        destination,
        rustix::fs::RenameFlags::NOREPLACE,
    )?;

    Ok(())
}

#[cfg(not(target_os = "macos"))]
// Only publish the expected executable. In particular, do not carry along
// config or libraries added to the staged directory during the transfer.
fn check_payload(payload: &Path, executable: &Asset) -> Result<()> {
    space::existing_directory(payload)?;
    let mut files = fs::read_dir(payload)?;
    let file = files.next().context("Missing proxy executable")??;
    ensure!(
        file.file_name() == executable.name && files.next().is_none(),
        "Unexpected staged proxy files"
    );
    regular(&file.path(), executable.size)
}
