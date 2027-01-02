//! A signed package or an existing verified receipt enrolls one installation.
//! The proxy owns subsequent updates at that exact location. Never turn an
//! update into a verified receipt for a different installation.
use super::*;
use crate::{
    Fingerprint,
    installation::opt_in,
    preferences::{self, Preference},
    trust::valid_pin,
};
use semver::Version;
use serde::{Deserialize, Serialize};

mod update;
pub use update::update;

const LIMIT: u64 = 128 << 20;

#[derive(Debug, Default)]
struct Package {
    version: String,
    name: String,
    digest: String,
    url: String,
    size: u64,
    inner: String,
}

pub(super) fn executable(folder: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        folder.join("P99 Login Proxy.app/Contents/MacOS/P99LoginProxy")
    } else {
        folder.join(executable_name())
    }
}

fn latest(control: &Control<'_>) -> Result<Package> {
    selected(&crate::resources::load(control)?)
}
fn selected(resources: &crate::resources::Resources) -> Result<Package> {
    let (version, file) = resources.proxy()?;
    Ok(Package {
        version: version.to_owned(),
        name: file
            .url
            .rsplit('/')
            .next()
            .context("Missing proxy filename")?
            .into(),
        digest: file.sha256.clone(),
        url: file.url.clone(),
        size: file.size,
        inner: file
            .executable_sha256
            .clone()
            .context("Missing proxy executable hash")?,
    })
}

#[derive(Eq, PartialEq, Serialize, Deserialize)]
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
            Version::parse(&self.version)?.major == 2
                && (1..=LIMIT).contains(&self.executable.size)
                && valid_pin(&self.executable.sha256),
            "Invalid proxy release receipt"
        );
        Ok(())
    }
}

fn receipt_path(config: &Path, exe: &Fingerprint) -> PathBuf {
    config
        .join("verified-proxies")
        .join(format!("{}.json", exe.sha256))
}

fn checked_path(destination: &Path) -> Result<PathBuf> {
    space::existing_directory(destination)?;
    let exe = executable(destination);
    let size = fs::symlink_metadata(&exe)
        .context("Missing proxy executable. Existing files preserved.")?
        .len();
    ensure!((1..=LIMIT).contains(&size), "Unexpected proxy size");
    regular(&exe, size)?;
    Ok(exe)
}

fn observed(destination: &Path, control: &Control<'_>) -> Result<Fingerprint> {
    active(control)?;
    fingerprint(&checked_path(destination)?, control)
}

fn verified_receipt(config: &Path, exe: &Fingerprint) -> Result<Receipt> {
    let receipt = preferences::load::<Receipt>(&receipt_path(config, exe))?
        .context("Unrecognized proxy executable. Verify this release online first.")?;
    ensure!(
        exe == &receipt.executable,
        "The proxy changed. Verify it online first."
    );
    Ok(receipt)
}

// Bind the private record to the directory identity before verification.
// A replacement directory cannot inherit the record, even during a save.
fn enrollment(config: &Path, destination: &Path) -> Result<(crate::repair::Root, PathBuf)> {
    check_folder(destination)?;
    let (folder, _, id) = preferences::identity(destination)?;
    Ok((
        folder,
        config
            .join("proxy-installations")
            .join(format!("{id}.json")),
    ))
}

/// Fast local availability hint. The launch path rechecks the file and, on
/// macOS, the signed bundle. Legacy receipt migration happens on the worker.
pub fn enrolled(root: &Path) -> Result<bool> {
    if !supported() {
        return Ok(false);
    }
    enrolled_at(root, &crate::config_dir()?)
}

fn enrolled_at(root: &Path, config: &Path) -> Result<bool> {
    let (folder, path) = enrollment(config, root)?;
    if opt_in::load(&path, root)? != Some(true) {
        return Ok(false);
    }
    if let Err(e) = fs::symlink_metadata(executable(root))
        && e.kind() == ErrorKind::NotFound
    {
        return Ok(false);
    }
    checked_path(root)?;
    folder.check()?;
    Ok(true)
}

pub(super) fn cached(destination: &Path, config: &Path, control: &Control<'_>) -> Result<PathBuf> {
    active(control)?;
    let (folder, path) = enrollment(config, destination)?;
    let exe = checked_path(destination)?;
    let enrolled = opt_in::load(&path, destination)? == Some(true);
    if !enrolled {
        let installed = fingerprint(&exe, control)?;
        verified_receipt(config, &installed)?;
        folder.check()?;
        #[cfg(target_os = "macos")]
        super::mac::verify(destination, &installed.sha256, control)?;
        active(control)?;
        opt_in::save(&path, destination, true)?;
    }
    #[cfg(target_os = "macos")]
    if enrolled {
        super::mac::verify_enrolled(destination, control)?;
    }
    folder.check()?;
    Ok(exe)
}

pub(crate) fn installed_version(root: &Path, control: &Control<'_>) -> Result<String> {
    installed_version_in(root, &crate::config_dir()?, control)
}

fn installed_version_in(root: &Path, config: &Path, control: &Control<'_>) -> Result<String> {
    let local = observed(root, control)?;
    Ok(verified_receipt(config, &local)?.version)
}

/// Read-only scan. Missing files return None. Unknown executables fail before
/// any network request. A verified local version can still be shown when
/// the signed resource list is unavailable or inconsistent.
pub fn check_version(
    root: &Path,
    control: &Control<'_>,
) -> Result<Option<(String, Option<String>)>> {
    require_supported()?;
    check_with(root, control, crate::config_dir, || {
        latest(control).map(Some)
    })
}

fn check_with(
    root: &Path,
    control: &Control<'_>,
    config: impl FnOnce() -> Result<PathBuf>,
    fetch: impl FnOnce() -> Result<Option<Package>>,
) -> Result<Option<(String, Option<String>)>> {
    active(control)?;
    space::existing_directory(root)?;
    // A partial app is an invalid installation, not an absent program.
    #[cfg(target_os = "macos")]
    let installed_path = root.join(super::mac::APP);
    #[cfg(not(target_os = "macos"))]
    let installed_path = executable(root);
    match fs::symlink_metadata(installed_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        entry => {
            entry?;
        }
    }
    let local = observed(root, control)?;
    let installed = verified_receipt(&config()?, &local)?.version;
    // The receipt covers the inner binary only. Check the signed bundle too.
    #[cfg(target_os = "macos")]
    super::mac::verify(root, &local.sha256, control)?;
    active(control)?;
    // A failed metadata lookup must never turn a recognized installation
    // into an unknown one. Only trust the canonical platform assets.
    let version = Version::parse(&installed)?;
    let remote = fetch().ok().flatten().filter(|package| {
        if package.version == installed {
            return package.inner == local.sha256;
        }
        Version::parse(&package.version).is_ok_and(|v| v > version)
    });
    active(control)?;
    ensure!(
        observed(root, control)? == local,
        "Proxy changed during the version check. Verify again."
    );
    Ok(Some((installed, remote.map(|package| package.version))))
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn partial_mac_bundle_cannot_report_a_verified_version() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let game = tmp.path().canonicalize()?;
    let config = game.join("config");
    let control = Control {
        cancel: &std::sync::atomic::AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let check = || {
        check_with(
            &game,
            &control,
            || Ok(config.clone()),
            || panic!("invalid app must not request metadata"),
        )
    };
    assert_eq!(check()?, None);
    let exe = executable(&game);
    fs::create_dir_all(exe.parent().unwrap())?;
    assert!(check().is_err());
    fs::write(&exe, b"synthetic")?;
    let fingerprint = observed(&game, &control)?;
    preferences::save(
        &receipt_path(&config, &fingerprint),
        &Receipt {
            version: "2.1.0-rc.2".into(),
            executable: fingerprint,
        },
    )?;
    assert!(check().is_err());
    Ok(())
}

fn budget(parent: &Path, package: u64, executable: u64, config: Option<&Path>) -> Result<()> {
    let cost = |bytes| space::Allocation {
        directory: parent.to_path_buf(),
        bytes,
        present: 0,
    };
    let mut plan = space::Plan {
        zip: vec![cost(package)],
        additions: vec![cost(executable)],
        scratch: vec![cost(0); 2],
        ..Default::default()
    };
    if let Some(config) = config {
        let mut existing = config;
        while !existing.try_exists()? {
            existing = existing.parent().context("Missing proxy settings volume")?;
        }
        // The hash receipt and the private, one-installation enrollment
        // each need a directory and a small settings file.
        for bytes in [0, 0, Receipt::MAX_BYTES, 0, 1024] {
            plan.additions.push(space::Allocation {
                directory: existing.to_path_buf(),
                bytes,
                present: 0,
            });
        }
    }
    space::check(&plan)?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn extract(
    package: &Path,
    exe: &Path,
    version: &str,
    windows: bool,
    control: &Control<'_>,
) -> Result<()> {
    if !windows {
        fs::rename(package, exe)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(exe, fs::Permissions::from_mode(0o755))?;
        }
        return Ok(());
    }
    let name = format!("P99LoginProxy-{version}.exe");
    let mut archive = windows_member(File::open(package)?, &name)?;
    let mut member = archive.by_index(0)?;
    ensure!(
        member.name_raw() == name.as_bytes()
            && member.header_start() == 0
            && member.is_file()
            && !member.encrypted()
            && member
                .unix_mode()
                .is_none_or(|mode| matches!(mode & 0o170000, 0 | 0o100000))
            && matches!(
                member.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            )
            && (1..=LIMIT).contains(&member.size()),
        "Unexpected proxy ZIP executable"
    );
    let mut out = File::create_new(exe)?;
    let mut buf = vec![0; 128 * 1024];
    let mut remaining = member.size();
    while remaining > 0 {
        active(control)?;
        let n = buf.len().min(remaining as usize);
        member.read_exact(&mut buf[..n])?;
        out.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    ensure!(
        member.read(&mut [0])? == 0,
        "Unexpected proxy executable size"
    );
    out.sync_all()?;
    Ok(())
}

// The proxy detects EQ beside its own executable. Bind publication to the
// selected existing game directory and never replace a pre-existing file.
struct Destination<'a> {
    folder: &'a Path,
    identity: Handle,
    previous: Option<Fingerprint>,
}

fn check_folder(folder: &Path) -> Result<()> {
    ensure!(
        folder.is_absolute()
            && folder.file_name().is_some()
            && !folder.components().any(|c| c == Component::ParentDir)
            && !folder.ancestors().any(|p| p
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(".git"))),
        "Choose an existing game directory"
    );
    Ok(())
}

impl<'a> Destination<'a> {
    fn open(folder: &'a Path, control: &Control<'_>) -> Result<Self> {
        active(control)?;
        check_folder(folder)?;
        let identity = Handle::from_path(space::existing_directory(folder)?)?;
        let previous = match fs::symlink_metadata(executable(folder)) {
            Ok(_) => Some(observed(folder, control)?),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            folder,
            identity,
            previous,
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn finish(
        &self,
        payload: &Path,
        verified: &Fingerprint,
        control: &Control<'_>,
    ) -> Result<PathBuf> {
        active(control)?;
        ensure!(
            Handle::from_path(space::existing_directory(self.folder)?)? == self.identity,
            "Game directory changed"
        );
        let exe = executable(self.folder);
        if let Some(before) = &self.previous {
            ensure!(
                before == verified && observed(self.folder, control)? == *before,
                "Existing proxy differs from the latest official release. Files preserved."
            );
        } else {
            tempfile::TempPath::try_from_path(payload.join(executable_name()))?
                .persist_noclobber(&exe)?;
        }
        Ok(exe)
    }
}

fn qualify<R: Read>(
    dest: &Destination<'_>,
    config: &Path,
    package: &Package,
    rate: Option<u64>,
    control: &Control<'_>,
    fetch: impl FnOnce() -> Result<(u64, R)>,
) -> Result<PathBuf> {
    let (folder, path) = enrollment(config, dest.folder)?;
    ensure!(
        Handle::from_path(&folder.path)? == dest.identity,
        "Game directory changed"
    );
    // Reject malformed or in-game private settings before publication.
    let _ = opt_in::load(&path, dest.folder)?;
    let exe = qualify_package(dest, config, package, rate, control, fetch)?;
    folder.check()?;
    opt_in::save(&path, dest.folder, true)?;
    folder.check()?;
    Ok(exe)
}

fn qualify_package<R: Read>(
    dest: &Destination<'_>,
    config: &Path,
    package: &Package,
    rate: Option<u64>,
    control: &Control<'_>,
    fetch: impl FnOnce() -> Result<(u64, R)>,
) -> Result<PathBuf> {
    active(control)?;
    let expected = package.inner.as_str();
    let verified = if let Some(before) = &dest.previous {
        ensure!(
            before.sha256 == expected,
            "Existing proxy differs from the signed release. Files preserved."
        );
        #[cfg(target_os = "macos")]
        super::mac::verify(dest.folder, expected, control)?;
        before.clone()
    } else {
        let output = if package.name.ends_with("AppImage") {
            package.size
        } else {
            LIMIT
        };
        budget(dest.folder, package.size, output, Some(config))?;
        let work = tempfile::Builder::new()
            .prefix(".eq-launcher-verified-proxy-")
            .tempdir_in(dest.folder)?;
        let raw = work.path().join(if cfg!(target_os = "macos") {
            "package.dmg"
        } else {
            "package"
        });
        let (size, body) = fetch()?;
        ensure!(
            size == package.size && (1..=LIMIT).contains(&size),
            "Incorrect proxy download size"
        );
        let asset = Asset {
            name: "proxy package",
            size,
            sha256: package.digest.clone(),
        };
        copy_verified(body, &raw, &asset, rate, 0, size as usize, control)?;
        budget(dest.folder, 0, output, Some(config))?;
        ensure!(
            Handle::from_path(space::existing_directory(dest.folder)?)? == dest.identity,
            "Game directory changed"
        );
        #[cfg(target_os = "macos")]
        {
            super::mac::install(&raw, dest.folder, expected, control)?;
            observed(dest.folder, control)?
        }
        #[cfg(not(target_os = "macos"))]
        {
            let payload = work.path().join("payload");
            fs::create_dir(&payload)?;
            extract(
                &raw,
                &payload.join(executable_name()),
                &package.version,
                package.name.ends_with(".zip"),
                control,
            )?;
            let verified = observed(&payload, control)?;
            ensure!(
                verified.sha256 == expected,
                "Proxy executable does not match the signed manifest"
            );
            check_payload(
                &payload,
                &Asset {
                    name: executable_name(),
                    size: verified.size,
                    sha256: verified.sha256.clone(),
                },
            )?;
            dest.finish(&payload, &verified, control)?;
            verified
        }
    };
    ensure!(
        verified.sha256 == expected && observed(dest.folder, control)? == verified,
        "Proxy changed during verification"
    );
    {
        let path = receipt_path(config, &verified);
        preferences::save(
            &path,
            &Receipt {
                version: package.version.clone(),
                executable: verified,
            },
        )?;
    }
    Ok(executable(dest.folder))
}

fn download_rate(max_download_mb_per_sec: u32) -> Result<Option<u64>> {
    let settings = Settings {
        max_download_mb_per_sec,
        ..Settings::default()
    };
    settings.validate()?;
    Ok(settings.bytes_per_second())
}

fn download(package: &Package, rate: Option<u64>) -> Result<(u64, reqwest::blocking::Response)> {
    let response = crate::github::request(&package.url, package.size, rate)
        .context("Could not download the signed proxy release. It may not be published yet.")?;
    Ok((package.size, response))
}

/// Worker-only setup in an existing EQ folder. Verify the initial install
/// once, then leave updates and settings to the proxy.
pub fn managed(
    destination: &Path,
    max_download_mb_per_sec: u32,
    control: &Control<'_>,
) -> Result<PathBuf> {
    require_supported()?;
    if let Ok(Some(exe)) = existing(destination, control) {
        return Ok(exe);
    }
    let dest = Destination::open(destination, control)?;
    let rate = download_rate(max_download_mb_per_sec)?;
    budget(dest.folder, 0, 0, None)?;
    let package = latest(control)?;
    qualify(
        &dest,
        &crate::config_dir()?,
        &package,
        rate,
        control,
        || download(&package, rate),
    )
}

#[cfg(test)]
#[test]
#[ignore = "requires a verified signed proxy draft and its resource feed"]
fn rehearse_proxy_install() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("RESOURCE_TRIAL").context("resources")?);
    let dir = PathBuf::from(std::env::var_os("PROXY_TRIAL").context("proxy draft")?);
    let (resources, _) = crate::resources::verify(
        &fs::read(root.join("index.json"))?,
        &fs::read(root.join("index.sig"))?,
        None,
    )?;
    let package = selected(&resources)?;
    let temp = tempfile::tempdir()?;
    let game = temp.path().join("game");
    let config = temp.path().join("config");
    fs::create_dir(&game)?;
    let control = Control {
        cancel: &std::sync::atomic::AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let dest = Destination::open(&game, &control)?;
    let exe = qualify(&dest, &config, &package, None, &control, || {
        Ok((package.size, File::open(dir.join(&package.name))?))
    })?;
    assert_eq!(cached(&game, &config, &control)?, exe);
    assert_eq!(crate::hash_file(&exe, &control)?, package.inner);
    Ok(())
}

#[cfg(all(test, target_arch = "x86_64", any(windows, target_os = "linux")))]
mod tests;
