//! Standalone launcher upgrades. A signed index can only select exact artifacts
//! from the launcher repository. Game folders and MA Client state are unrelated.
use crate::{
    Control, github, ma_store, preferences, space,
    titanium::fetch::Pace,
    transfers,
    trust::{
        Checkpoint, Policy, TrustedKey,
        launcher::{self, MAX_BYTES, Package},
    },
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

mod handoff;
mod package;

const INDEX: &str =
    "https://raw.githubusercontent.com/eq-p99-tools/eq-launcher-data/main/launcher/launcher-index";
const REPO: &str = "https://github.com/eq-p99-tools/eq-launcher/releases/download";
#[cfg(target_os = "macos")]
const APPLE_TEAM_ID: &str = "62KHGJT9MM";
const KEYS: &[TrustedKey<'static>] = &[TrustedKey {
    id: "launcher-2026-12",
    public_key: [
        220, 11, 233, 166, 223, 56, 238, 171, 154, 2, 54, 164, 85, 122, 176, 78, 2, 197, 226, 56,
        44, 146, 49, 93, 212, 140, 63, 239, 214, 158, 243, 49,
    ],
}];

pub fn handle_args() -> Option<Result<()>> {
    handoff::handle_args()
}
pub fn ready() {
    handoff::ready()
}

fn active(control: &Control<'_>) -> Result<()> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "Cancelled");
    Ok(())
}
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn state() -> Result<PathBuf> {
    Ok(crate::config_dir()?.join("launcher-update"))
}

#[derive(Debug)]
pub struct Offer {
    release: String,
    package: Package,
    checkpoint: Checkpoint,
    expires: u64,
    current: PathBuf,
}
impl Offer {
    pub fn release(&self) -> &str {
        &self.release
    }
    pub fn size(&self) -> u64 {
        self.package.size
    }
}

fn installation() -> Result<(PathBuf, &'static str)> {
    #[cfg(windows)]
    {
        ensure!(
            cfg!(target_arch = "x86_64"),
            "No Windows package for this architecture"
        );
        Ok((std::env::current_exe()?, launcher::WINDOWS))
    }
    #[cfg(target_os = "linux")]
    {
        ensure!(
            cfg!(target_arch = "x86_64"),
            "No AppImage for this architecture"
        );
        let image =
            PathBuf::from(std::env::var_os("APPIMAGE").context("Not running from an AppImage")?);
        ensure!(
            image.is_absolute()
                && image.extension().is_some_and(|v| v == "AppImage")
                && fs::symlink_metadata(&image)?.is_file(),
            "Expected a regular AppImage"
        );
        Ok((image, launcher::LINUX))
    }
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe()?;
        let app = exe
            .ancestors()
            .nth(3)
            .context("Missing application bundle")?;
        ensure!(
            app.extension().is_some_and(|v| v == "app")
                && app.join("Contents/MacOS/eq-launcher") == exe,
            "Expected an installed application"
        );
        Ok((app.to_owned(), launcher::MAC))
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    anyhow::bail!("Unsupported platform")
}

/// Background check. A missing or offline feed never blocks ordinary play.
pub fn check(control: &Control<'_>) -> Result<Option<Offer>> {
    let (current, suffix) = installation()?;
    let Some(index) = github::fetch_index(INDEX, control)? else {
        return Ok(None);
    };
    let root = state()?;
    let _lock = ma_store::lock(&root)?;
    let path = root.join("stable.json");
    let previous = preferences::load(&path)?;
    let policy = Policy {
        keys: KEYS,
        channel: "stable",
        now: now()?,
        max_lifetime: 30 * 86400,
        previous: previous.as_ref(),
    };
    let (release, expires, checkpoint) = launcher::verify(&policy, &index.doc, &index.sig)?;
    active(control)?;
    if previous.as_ref() != Some(&checkpoint) {
        preferences::save(&path, &checkpoint)?;
    }
    if semver::Version::parse(&release.release)?
        <= semver::Version::parse(env!("CARGO_PKG_VERSION"))?
    {
        return Ok(None);
    }
    let Some(package) = release
        .assets
        .into_iter()
        .find(|a| a.name.ends_with(suffix))
    else {
        // A verified Windows and Linux release has no update for a Mac.
        return Ok(None);
    };
    Ok(Some(Offer {
        release: release.release,
        package,
        expires,
        checkpoint,
        current,
    }))
}

fn receive(
    mut input: impl Read,
    path: &Path,
    package: &Package,
    rate: Option<u64>,
    control: &Control<'_>,
) -> Result<()> {
    active(control)?;
    let mut file = fs::File::create_new(path)?;
    let mut pace = Pace::new(rate)?;
    let mut data = vec![0; 64 * 1024];
    let mut total = 0u64;
    loop {
        active(control)?;
        let limit = pace.limit(
            control,
            data.len().min((package.size - total + 1) as usize),
            std::thread::sleep,
        )?;
        let n = input.read(&mut data[..limit])?;
        if n == 0 {
            break;
        }
        pace.charge(n, control)?;
        total += n as u64;
        ensure!(total <= package.size, "Oversized launcher download");
        file.write_all(&data[..n])?;
        (control.progress)(total as usize, package.size as usize);
    }
    active(control)?;
    ensure!(total == package.size, "Incomplete launcher download");
    file.sync_all()?;
    drop(file);
    ensure!(
        crate::hash_file(path, control)? == package.sha256,
        "Launcher package failed verification"
    );
    Ok(())
}

// Alongside the prepared image we first have the downloaded package, then
// a copy of the old image during activation or the new one during rollback.
fn appimage_scratch(installed: &Path, incoming: u64) -> Result<u64> {
    Ok(incoming.max(fs::metadata(installed)?.len()))
}

impl Offer {
    fn recheck(&self, root: &Path, control: &Control<'_>) -> Result<()> {
        active(control)?;
        ensure!(
            now()? < self.expires
                && preferences::load::<Checkpoint>(&root.join("stable.json"))?.as_ref()
                    == Some(&self.checkpoint)
                && installation()?.0 == self.current,
            "Launcher update changed or expired. Check again."
        );
        Ok(())
    }

    /// Call only after approval. On success exit the GUI promptly to release
    /// the executable. A failure before the handoff drops the private stage.
    pub fn install(self, control: &Control<'_>) -> Result<()> {
        // The handoff checks this too, but only once all is downloaded.
        handoff::installed(&std::env::current_exe()?)?;
        let root = state()?;
        let _lock = ma_store::lock(&root)?;
        self.recheck(&root, control)?;
        let parent = self.current.parent().context("Missing launcher folder")?;
        let helper = fs::metadata(std::env::current_exe()?)?.len();
        let scratch = if cfg!(target_os = "linux") {
            appimage_scratch(&self.current, self.size())?
        } else {
            MAX_BYTES
        };
        let allocation = |bytes| space::Allocation {
            directory: parent.to_owned(),
            bytes,
            present: 0,
        };
        space::check(&space::Plan {
            additions: vec![
                allocation(self.size()),
                allocation(scratch),
                allocation(helper),
            ],
            ..Default::default()
        })?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".eq-launcher-update-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder
            .tempdir_in(parent)
            .context("Cannot stage beside this launcher. Move it to a writable folder first.")?;
        let archive = dir.path().join(if cfg!(target_os = "macos") {
            "package.dmg"
        } else {
            "package"
        });
        let rate = transfers::load(&crate::transfer_settings_path()?)?.bytes_per_second();
        let url = format!("{REPO}/v{}/{}", self.release, self.package.name);
        let response = github::request(&url, self.size(), rate)?;
        receive(response, &archive, &self.package, rate, control)?;
        let staging = dir.path().join("prepared");
        fs::create_dir(&staging)?;
        // Extraction has a different byte count. Keep the download meter complete.
        let candidate = package::prepare(
            &archive,
            &staging,
            &self.package.executable_sha256,
            &Control {
                cancel: control.cancel,
                progress: &|_, _| {},
            },
        )?;
        fs::remove_file(archive)?;
        self.recheck(&root, control)?;
        handoff::start(&self.current, &candidate, dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn appimage_scratch_covers_the_larger_of_both_versions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let installed = temp.path().join("eq-launcher.AppImage");
        fs::write(&installed, b"previous")?;
        assert_eq!(appimage_scratch(&installed, 3)?, 8);
        assert_eq!(appimage_scratch(&installed, 10)?, 10);
        Ok(())
    }

    #[test]
    fn download_rejects_tampering_truncation_extra_bytes_and_cancellation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|_, _| {},
        };
        let asset = Package {
            name: "demo".into(),
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            executable_sha256: String::new(),
        };
        let download = |data: &[u8], name: &str| {
            receive(data, &temp.path().join(name), &asset, None, &control)
        };
        download(b"abc", "valid")?;
        for invalid in ["bad", "ab", "abcd"] {
            assert!(download(invalid.as_bytes(), invalid).is_err());
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(download(b"abc", "cancelled").is_err());
        assert!(!temp.path().join("cancelled").exists());
        Ok(())
    }

    #[test]
    #[ignore = "requires a locally verified preview index and attested draft"]
    fn rehearse_signed_upgrade() -> Result<()> {
        let root = PathBuf::from(std::env::var_os("LAUNCHER_TRIAL").context("missing trial")?);
        let policy = Policy {
            keys: KEYS,
            channel: "preview",
            now: now()?,
            max_lifetime: 30 * 86400,
            previous: None,
        };
        let (release, _, _) = launcher::verify(
            &policy,
            &fs::read(root.join("launcher-index.json"))?,
            &fs::read(root.join("launcher-index.sig"))?,
        )?;
        ensure!(
            release.commit == fs::read_to_string(root.join("SOURCE_COMMIT"))?.trim(),
            "Wrong source"
        );
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|_, _| {},
        };
        let temp = tempfile::tempdir()?;
        for asset in release.assets {
            let archive = temp.path().join(&asset.name);
            receive(
                fs::File::open(root.join(&asset.name))?,
                &archive,
                &asset,
                None,
                &control,
            )?;
            if asset.name.ends_with(installation()?.1) {
                let prepared = temp.path().join("prepared");
                fs::create_dir(&prepared)?;
                let _candidate =
                    package::prepare(&archive, &prepared, &asset.executable_sha256, &control)?;
            }
        }
        Ok(())
    }
}
