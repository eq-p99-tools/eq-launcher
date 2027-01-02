//! NinjaLooter owns its settings and updates. Verify the initial executable
//! once, then trust updates in that exact game and utility directory pair.
use crate::{
    Control, Fingerprint, fingerprint,
    installation::opt_in,
    preferences::{self, Preference},
    proxy_install::{Asset, copy_verified},
    repair::Root,
    resources::Resource,
    space, transfers,
    trust::valid_pin,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering,
};

mod ini;
#[cfg(test)]
mod tests;

const FOLDER: &str = "NinjaLooter";
const EXE: &str = if cfg!(windows) {
    "NinjaLooter.exe"
} else {
    "NinjaLooter.AppImage"
};
pub const MAX_EXE_BYTES: u64 = 128 << 20;

pub const fn supported() -> bool {
    cfg!(all(
        target_arch = "x86_64",
        any(windows, target_os = "linux")
    ))
}

fn active(control: &Control<'_>) -> Result<()> {
    ensure!(
        !control.cancel.load(Ordering::Relaxed),
        "NinjaLooter setup cancelled"
    );
    Ok(())
}

/// Reserve the archive and the largest permitted extracted EXE together.
/// An AppImage is published directly from staging on the same volume.
pub fn install_budget(folder: &Path, package_bytes: u64) -> space::Plan {
    let cost = |bytes| space::Allocation {
        directory: folder.to_owned(),
        bytes,
        present: 0,
    };
    let mut plan = space::Plan {
        scratch: vec![cost(0); 2],
        ..Default::default()
    };
    if cfg!(windows) {
        plan.zip.push(cost(package_bytes));
        plan.additions.push(cost(MAX_EXE_BYTES));
    } else {
        plan.additions.push(cost(package_bytes));
    }
    plan.additions.push(cost(ini::MAX_BYTES + 64));
    plan
}

fn budget(folder: &Path, config: &Path, size: u64) -> Result<()> {
    let mut plan = install_budget(folder, size);
    let mut base = config;
    while !base.try_exists()? {
        base = base.parent().context("Missing settings volume")?;
    }
    for bytes in [0, 0, Receipt::MAX_BYTES, 0, 1024] {
        plan.additions.push(space::Allocation {
            directory: base.to_owned(),
            bytes,
            present: 0,
        });
    }
    space::check(&plan)?;
    Ok(())
}

fn game(root: &Path) -> Result<Root> {
    ensure!(
        supported(),
        "NinjaLooter requires Windows x64 or Linux x64."
    );
    ensure!(
        root.is_absolute()
            && root.file_name().is_some()
            && !root.components().any(|c| c == Component::ParentDir)
            && !root.ancestors().any(|p| p
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(".git"))),
        "Choose an existing game folder."
    );
    Root::open(&space::existing_directory(root)?)
}

fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn regular(path: &Path) -> Result<()> {
    space::existing_directory(path.parent().context("Missing NinjaLooter folder")?)?;
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && (1..=MAX_EXE_BYTES).contains(&meta.len()),
        "Expected a regular NinjaLooter executable."
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Redirected NinjaLooter executable."
        );
        ensure!(
            winapi_util::file::information(&fs::File::open(path)?)?.number_of_links() == 1,
            "Linked NinjaLooter executable."
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.nlink() == 1 && meta.mode() & 0o111 != 0 && meta.mode() & 0o6000 == 0,
            "Invalid NinjaLooter permissions or link."
        );
    }
    Ok(())
}

/// Local presence only. Never authorize a launch from this result alone.
pub fn existing(root: &Path) -> Result<Option<PathBuf>> {
    game(root)?.check()?;
    let folder = root.join(FOLDER);
    if !present(&folder)? {
        return Ok(None);
    }
    space::existing_directory(&folder)?;
    let exe = folder.join(EXE);
    if !present(&exe)? {
        return Ok(None);
    }
    regular(&exe)?;
    Ok(Some(exe))
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: String,
    executable: Fingerprint,
}

impl Preference for Receipt {
    const MAX_BYTES: u64 = 1024;
    fn validate(&self) -> Result<()> {
        crate::trust::validate_release(&self.version, "preview")?;
        ensure!(
            (1..=MAX_EXE_BYTES).contains(&self.executable.size)
                && valid_pin(&self.executable.sha256),
            "Invalid NinjaLooter receipt."
        );
        Ok(())
    }
}

fn receipt(config: &Path, exe: &Fingerprint) -> PathBuf {
    config
        .join("verified-ninjalooter")
        .join(format!("{}.json", exe.sha256))
}

fn observed(exe: &Path, control: &Control<'_>) -> Result<Fingerprint> {
    regular(exe)?;
    let digest = fingerprint(exe, control)?;
    regular(exe)?;
    Ok(digest)
}

// The preference key identifies the utility directory and platform. The
// preference value binds it to this game directory. Both identities include
// the canonical location and reject a replacement there. The UI opt-in lives in
// a different file and never grants or revokes trust in the installation.
fn enrollment(config: &Path, folder: &Root) -> Result<PathBuf> {
    let (_, location, directory) = preferences::identity(&folder.path)?;
    folder.check()?;
    let key = crate::trust::sha256(format!("{location}:{directory}:{EXE}").as_bytes());
    Ok(config
        .join("ninjalooter-installations")
        .join(format!("{key}.json")))
}

fn enroll(game: &Root, folder: &Root, path: &Path, control: &Control<'_>) -> Result<()> {
    game.check()?;
    folder.check()?;
    regular(&folder.path.join(EXE))?;
    active(control)?;
    opt_in::save(path, &game.path, true)?;
    game.check()?;
    folder.check()
}

/// Check local trust when the download list is unavailable. A prior verified
/// receipt can enroll an existing installation offline on its first use.
pub fn enrolled(root: &Path) -> Result<bool> {
    let control = Control {
        cancel: &std::sync::atomic::AtomicBool::new(false),
        progress: &|_, _| {},
    };
    Ok(verify_existing(root, &crate::config_dir()?, &control, || Ok(None))?.is_some())
}

pub(crate) fn installed_version(root: &Path, control: &Control<'_>) -> Result<String> {
    let exe = existing(root)?.context("NinjaLooter is absent")?;
    let digest = observed(&exe, control)?;
    let saved = preferences::read_settings::<Receipt>(
        &receipt(&crate::config_dir()?, &digest),
        &game(root)?,
    )?
    .context("No receipt for this version")?;
    ensure!(saved.executable == digest, "Invalid NinjaLooter receipt");
    Ok(saved.version)
}

fn verify_existing(
    root: &Path,
    config: &Path,
    control: &Control<'_>,
    release: impl FnOnce() -> Result<Option<(String, Resource)>>,
) -> Result<Option<PathBuf>> {
    active(control)?;
    let Some(exe) = existing(root)? else {
        return Ok(None);
    };
    let game = game(root)?;
    let folder = Root::open(&root.join(FOLDER))?;
    let trust = enrollment(config, &folder)?;
    if opt_in::load(&trust, &game.path)? == Some(true) {
        game.check()?;
        folder.check()?;
        regular(&exe)?;
        active(control)?;
        return Ok(Some(exe));
    }
    let digest = observed(&exe, control)?;
    let path = receipt(config, &digest);
    if let Some(saved) = preferences::read_settings::<Receipt>(&path, &game)? {
        ensure!(saved.executable == digest, "Invalid NinjaLooter receipt.");
    } else {
        let Some((version, package)) =
            release().context("Cannot verify this NinjaLooter release.")?
        else {
            return Ok(None);
        };
        ensure!(
            package.executable_sha256.as_ref() == Some(&digest.sha256),
            "NinjaLooter differs from the signed release. Existing files were preserved."
        );
        ensure!(
            observed(&exe, control)? == digest,
            "NinjaLooter changed during verification."
        );
        folder.check()?;
        active(control)?;
        preferences::save(
            &path,
            &Receipt {
                version,
                executable: digest,
            },
        )?;
    }
    enroll(&game, &folder, &trust, control)?;
    Ok(Some(exe))
}

#[cfg(not(target_os = "macos"))]
fn extract(
    zip: &Path,
    exe: &Path,
    version: &str,
    expected: &str,
    control: &Control<'_>,
) -> Result<()> {
    let name = format!("ninjalooter-{version}.exe");
    let mut archive = crate::proxy_install::windows_member(fs::File::open(zip)?, &name)?;
    let mut member = archive.by_index(0)?;
    let size = member.size();
    ensure!(
        member.name_raw() == name.as_bytes()
            && member.header_start() == 0
            && member.is_file()
            && !member.encrypted()
            && member
                .unix_mode()
                .is_none_or(|m| matches!(m & 0o170000, 0 | 0o100000))
            && matches!(
                member.compression(),
                zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
            )
            && (1..=MAX_EXE_BYTES).contains(&size),
        "Unexpected NinjaLooter ZIP entry."
    );
    copy_verified(
        &mut member,
        exe,
        &Asset {
            name: EXE,
            size,
            sha256: expected.to_owned(),
        },
        None,
        0,
        size as usize,
        &Control {
            cancel: control.cancel,
            progress: &|_, _| {},
        },
    )
}

struct Install<'a> {
    root: &'a Path,
    config: &'a Path,
    expected_bytes: u64,
    rate: Option<u64>,
    control: &'a Control<'a>,
}

impl Install<'_> {
    fn run<R: Read>(
        self,
        release: impl Fn() -> Result<(String, Resource)>,
        fetch: impl FnOnce(&Resource, Option<u64>) -> Result<R>,
    ) -> Result<PathBuf> {
        let Self {
            root,
            config,
            expected_bytes,
            rate,
            control,
        } = self;
        let game = game(root)?;
        if let Some(path) = verify_existing(root, config, control, || release().map(Some))? {
            game.check()?;
            return Ok(path);
        }
        let (version, asset) = release()?;
        active(control)?;
        ensure!(
            asset.size == expected_bytes && (1..=MAX_EXE_BYTES).contains(&asset.size),
            "NinjaLooter download size changed. Review the installation again."
        );
        let expected = asset
            .executable_sha256
            .as_deref()
            .context("Missing NinjaLooter executable checksum.")?;
        let folder = root.join(FOLDER);
        game.check()?;
        if !present(&folder)? {
            fs::create_dir(&folder)?;
        }
        let destination = Root::open(&space::existing_directory(&folder)?)?;
        let trust = enrollment(config, &destination)?;
        // Also ensure settings are outside the game before downloading.
        opt_in::load(&trust, &game.path)?;
        let exe = folder.join(EXE);
        ensure!(
            !present(&exe)?,
            "NinjaLooter appeared during setup. Files preserved."
        );
        budget(&folder, config, asset.size)?;
        let work = tempfile::Builder::new()
            .prefix(".eq-launcher-")
            .tempdir_in(&folder)?;
        let package = work.path().join("package");
        let body = fetch(&asset, rate)?;
        game.check()?;
        destination.check()?;
        space::existing_directory(work.path())?;
        copy_verified(
            body,
            &package,
            &Asset {
                name: "NinjaLooter package",
                size: asset.size,
                sha256: asset.sha256,
            },
            rate,
            0,
            asset.size as usize,
            control,
        )?;
        game.check()?;
        destination.check()?;
        let staged = if cfg!(windows) {
            budget(&folder, config, 0)?;
            let path = work.path().join(EXE);
            #[cfg(not(target_os = "macos"))]
            extract(&package, &path, &version, expected, control)?;
            path
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&package, fs::Permissions::from_mode(0o755))?;
            }
            package
        };
        let digest = observed(&staged, control)?;
        ensure!(
            digest.sha256 == expected,
            "Incorrect NinjaLooter executable checksum."
        );
        active(control)?;
        game.check()?;
        destination.check()?;
        tempfile::TempPath::try_from_path(staged)?.persist_noclobber(&exe)?;
        ensure!(
            observed(&exe, control)? == digest,
            "NinjaLooter changed during setup."
        );
        preferences::save(
            &receipt(config, &digest),
            &Receipt {
                version,
                executable: digest,
            },
        )?;
        enroll(&game, &destination, &trust, control)?;
        if std::env::var_os("NINJALOOTER_HOME").is_none() {
            game.check()?;
            ini::initialize_logs(&destination).context("NinjaLooter is installed, but its log folder could not be set. Choose the Logs folder in NinjaLooter.")?;
        }
        Ok(exe)
    }
}

/// Verify an existing installation or fetch exactly the approved package.
/// Only a new install initializes a missing log path. Never execute the download.
pub fn install(root: &Path, expected_bytes: u64, control: &Control<'_>) -> Result<PathBuf> {
    Install {
        root,
        config: &crate::config_dir()?,
        expected_bytes,
        rate: transfers::load(&crate::transfer_settings_path()?)?.bytes_per_second(),
        control,
    }
    .run(
        || crate::resources::ninjalooter(control),
        |asset, rate| crate::github::request(&asset.url, asset.size, rate),
    )
}

fn command(exe: &Path) -> Result<std::process::Command> {
    let mut cmd = crate::independent_command(exe);
    cmd.current_dir(exe.parent().context("Missing NinjaLooter folder.")?);
    Ok(cmd)
}

/// Worker-only. Only a previously unknown installation needs the release feed.
/// Never install here. Closing the launcher leaves NinjaLooter running.
pub fn spawn(root: &Path, control: &Control<'_>) -> Result<std::process::Child> {
    active(control)?;
    let installed = existing(root)?.context("Install NinjaLooter first.")?;
    // Keep the verified image stable through process creation. On Windows
    // deny writes and deletion. Also reject a path swap on either platform.
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let image = same_file::Handle::from_file(options.open(&installed)?)?;
    let exe = verify_existing(root, &crate::config_dir()?, control, || {
        crate::resources::ninjalooter(control).map(Some)
    })?
    .context("Install NinjaLooter first.")?;
    let mut cmd = command(&exe)?;
    ensure!(
        same_file::Handle::from_path(&exe)? == image,
        "NinjaLooter changed before launch."
    );
    active(control)?;
    let child = cmd.spawn().context("Could not start NinjaLooter.")?;
    drop(image);
    Ok(child)
}

/// Standalone launch for callers that do not track the process.
pub fn launch(root: &Path, control: &Control<'_>) -> Result<()> {
    let child = spawn(root, control)?;
    #[cfg(unix)]
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    #[cfg(not(unix))]
    drop(child);
    Ok(())
}
