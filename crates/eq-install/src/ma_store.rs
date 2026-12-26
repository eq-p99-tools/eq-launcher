//! Private MA Client store for a trusted, idle, per-user directory outside EQ.
//! The caller authenticates release metadata and supplies the raw executable.
//! This module never downloads or executes anything. The local pointer is
//! trusted state, not a substitute for authenticating a release.
//!
//! A crash before pointer publication can leave a verified, inactive release.
//! Reinstalling the exact release verifies and reuses it without overwriting.
use crate::{
    Control, hash_file,
    lock::Lock,
    preferences::{self, Preference},
    space,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering,
};

pub fn host_target() -> Result<&'static str> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Ok("x86_64-pc-windows-msvc")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Ok("x86_64-unknown-linux-gnu")
    } else {
        anyhow::bail!("Managed MA Client downloads require x86-64 Windows or Linux")
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub release: String,
    pub target: String,
    pub sha256: String,
    pub size: u64,
}

impl Asset {
    // A rollback pointer can refer to either channel. Channel eligibility
    // belongs to the signed offer. Store paths require canonical SemVer
    // without build metadata, with the same length bound as signed assets.
    fn version(&self) -> Result<semver::Version> {
        ensure!(self.target == host_target()?, "Wrong MA Client platform");
        ensure!(
            (1..=512 * 1024 * 1024).contains(&self.size)
                && self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "Invalid MA Client asset"
        );
        crate::trust::validate_release(&self.release, "preview")?;
        Ok(semver::Version::parse(&self.release)?)
    }

    fn path(&self, root: &Path) -> PathBuf {
        root.join(format!(
            "ma-client-{}{}",
            self.release,
            std::env::consts::EXE_SUFFIX
        ))
    }

    fn verify(&self, path: &Path, control: &Control<'_>) -> Result<()> {
        ensure!(
            regular(path)? == Some(self.size),
            "Missing or wrong-sized MA Client"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(path)?.permissions().mode();
            ensure!(
                mode & 0o7022 == 0 && mode & 0o100 != 0,
                "Unsafe or non-executable MA Client"
            );
        }
        ensure!(
            hash_file(path, control)? == self.sha256,
            "MA Client SHA-256 mismatch"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    active: Asset,
    previous: Option<Asset>,
    highest: Asset,
    #[serde(default)]
    started: bool,
}

impl Preference for Pointer {
    const MAX_BYTES: u64 = 4096;
    fn validate(&self) -> Result<()> {
        let active = self.active.version()?;
        let highest = self.highest.version()?;
        ensure!(
            self.active == self.highest || (active < highest && self.previous.is_none()),
            "Invalid MA Client current release"
        );
        if let Some(previous) = &self.previous {
            ensure!(
                previous.version()? < active,
                "Invalid MA Client rollback release"
            );
        }
        Ok(())
    }
}

fn state(root: &Path) -> Result<Option<Pointer>> {
    ensure!(
        root.is_absolute()
            && root.file_name().is_some()
            && !root.components().any(|c| c == Component::ParentDir),
        "Choose an absolute private MA Client directory"
    );
    // The preference reader checks all existing ancestors and refuses
    // symlinks, junctions, a linked pointer, oversized JSON or invalid data.
    preferences::load(&root.join("current.json"))
}

fn regular(path: &Path) -> Result<Option<u64>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    ensure!(
        meta.is_file() && !meta.is_symlink(),
        "Expected a regular MA Client file"
    );
    #[cfg(windows)]
    let links = {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Refusing a redirected MA Client file"
        );
        winapi_util::file::information(&fs::File::open(path)?)?.number_of_links()
    };
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&meta);
    #[cfg(any(windows, unix))]
    ensure!(links == 1, "Refusing a hard-linked MA Client file");
    Ok(Some(meta.len()))
}

// An antivirus program can remove the file. With no previous release to restore,
// that counts as not installed, so that the client can be installed again.
fn installed(root: &Path) -> Result<Option<Pointer>> {
    let pointer = state(root)?;
    if let Some(Pointer {
        active,
        previous: None,
        ..
    }) = &pointer
        && regular(&active.path(root))?.is_none()
    {
        return Ok(None);
    }
    Ok(pointer)
}

// For the Play confirmation label only. Never authorize launch or update
// from metadata. The worker must still call current() to verify the bytes.
pub(super) fn has_installation(root: &Path) -> Result<bool> {
    let Some(pointer) = installed(root)? else {
        return Ok(false);
    };
    ensure!(
        regular(&pointer.active.path(root))? == Some(pointer.active.size),
        "Installed MA Client is missing or damaged. Check MA Client options in More."
    );
    Ok(true)
}

fn check_cancel(control: &Control<'_>) -> Result<()> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(())
}

// Budget all missing directories, the lock and temporary pointer, and
// exactly one binary. The binary publishes in place on the same volume.
fn budget(root: &Path, bytes: Option<u64>) -> Result<()> {
    let mut dir = root;
    let mut counts = vec![0, Pointer::MAX_BYTES];
    while !dir.try_exists()? {
        counts.push(0);
        dir = dir.parent().context("Missing MA Client storage volume")?;
    }
    counts.extend(bytes);
    let additions = counts
        .into_iter()
        .map(|bytes| space::Allocation {
            directory: dir.to_owned(),
            bytes,
            present: 0,
        })
        .collect();
    space::check(&space::Plan {
        additions,
        ..Default::default()
    })?;
    Ok(())
}

/// Suppress downgrade offers even after a rollback. An equal version still
/// needs preflight's exact asset comparison before any download.
pub(super) fn below_version_floor(root: &Path, asset: &Asset) -> Result<bool> {
    let incoming = asset.version()?;
    let Some(existing) = state(root)? else {
        return Ok(false);
    };
    Ok(incoming < existing.highest.version()?)
}

/// Check the release, platform, version floor and available space before a
/// download. Does not create the directory, reserve bytes or trust a cache hit.
pub fn preflight(root: &Path, asset: &Asset) -> Result<()> {
    let incoming = asset.version()?;
    if let Some(existing) = state(root)? {
        ensure!(
            asset == &existing.highest || incoming > existing.highest.version()?,
            "Older or conflicting MA Client release"
        );
    }
    let size = regular(&asset.path(root))?;
    ensure!(
        size.is_none_or(|len| len == asset.size),
        "Conflicting cached MA Client"
    );
    budget(root, size.is_none().then_some(asset.size))
}

// Hold a cooperative OS lock through the whole read-modify-publish cycle.
// A lock file left after interruption is harmless: the OS releases its lock.
pub(super) fn lock(root: &Path) -> Result<Lock> {
    let mut dirs = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.recursive(true).create(root)?;
    space::existing_directory(root)?;
    let path = root.join("update.lock");
    regular(&path)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    Lock::exclusive(file).context("Another update is in progress")
}

pub(super) fn previous(root: &Path) -> Result<Option<Asset>> {
    Ok(state(root)?.and_then(|p| p.previous))
}

/// Called under the same lock as the final prelaunch verification. This
/// records OS process creation only, not login or a successful play session.
pub(super) fn record_start(root: &Path) -> Result<()> {
    let mut pointer = state(root)?.context("Missing managed client pointer")?;
    if !pointer.started {
        pointer.started = true;
        preferences::save(&root.join("current.json"), &pointer)?;
    }
    Ok(())
}

pub fn current(root: &Path, control: &Control<'_>) -> Result<Option<(Asset, PathBuf)>> {
    check_cancel(control)?;
    let Some(pointer) = installed(root)? else {
        return Ok(None);
    };
    let path = pointer.active.path(root);
    pointer.active.verify(&path, control)?;
    Ok(Some((pointer.active, path)))
}

fn publish(
    root: &Path,
    asset: &Asset,
    mut input: impl Read,
    control: &Control<'_>,
) -> Result<PathBuf> {
    let path = asset.path(root);
    if regular(&path)?.is_some() {
        asset.verify(&path, control)?;
        return Ok(path);
    }
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    let total = usize::try_from(asset.size)?;
    let mut buf = vec![0; 128 * 1024];
    let mut done = 0;
    (control.progress)(0, total);
    while done < total {
        check_cancel(control)?;
        let count = buf.len().min(total - done);
        let n = input.read(&mut buf[..count])?;
        ensure!(n > 0, "Truncated MA Client download");
        tmp.write_all(&buf[..n])?;
        done += n;
        (control.progress)(done, total);
    }
    check_cancel(control)?;
    ensure!(input.read(&mut [0])? == 0, "Oversized MA Client download");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    tmp.as_file().sync_all()?;
    asset.verify(tmp.path(), control)?;
    check_cancel(control)?;
    crate::play::check_ma_store_idle(root)?;
    tmp.persist_noclobber(&path).map_err(|e| e.error)?;
    Ok(path)
}

/// Publish an immutable release and atomically switch the active pointer.
/// Exact cache hits are reverified without consuming the input.
pub fn install(
    root: &Path,
    asset: &Asset,
    input: impl Read,
    control: &Control<'_>,
) -> Result<PathBuf> {
    install_checked(root, asset, input, control, || Ok(()))
}

pub(super) fn install_checked(
    root: &Path,
    asset: &Asset,
    input: impl Read,
    control: &Control<'_>,
    validate: impl Fn() -> Result<()>,
) -> Result<PathBuf> {
    check_cancel(control)?;
    crate::play::check_ma_store_idle(root)?;
    preflight(root, asset)?;
    let _lock = lock(root)?;
    validate()?;
    preflight(root, asset)?;
    let active = current(root, control)?.map(|(asset, _)| asset);
    if active.as_ref() == Some(asset) {
        return Ok(asset.path(root));
    }
    // Preserve an earlier fallback through failed or untried upgrades.
    // When none exists the verified active file is the best available.
    let previous = match state(root)? {
        Some(Pointer {
            started: false,
            previous: Some(prior),
            ..
        }) if prior.verify(&prior.path(root), control).is_ok() => Some(prior),
        _ => active,
    };
    check_cancel(control)?;
    let path = publish(root, asset, input, control)?;
    validate()?;
    let next = Pointer {
        active: asset.clone(),
        previous,
        highest: asset.clone(),
        started: false,
    };
    budget(root, None)?;
    check_cancel(control)?;
    crate::play::check_ma_store_idle(root)?;
    preferences::save(&root.join("current.json"), &next)?;
    Ok(path)
}

/// Restore the previous verified release once. Keep the highest version
/// accepted so a subsequent ordinary update cannot silently downgrade it.
pub fn rollback(root: &Path, control: &Control<'_>) -> Result<PathBuf> {
    check_cancel(control)?;
    crate::play::check_ma_store_idle(root)?;
    let mut next = state(root)?.context("No installed MA Client")?;
    let previous = next
        .previous
        .take()
        .context("No previous MA Client release")?;
    budget(root, None)?;
    let _lock = lock(root)?;
    let before = state(root)?.context("Missing MA Client pointer")?;
    ensure!(
        before.active == next.active && before.previous.as_ref() == Some(&previous),
        "MA Client changed during rollback"
    );
    let path = previous.path(root);
    previous.verify(&path, control)?;
    next.active = previous;
    next.started = false;
    check_cancel(control)?;
    crate::play::check_ma_store_idle(root)?;
    preferences::save(&root.join("current.json"), &next)?;
    Ok(path)
}

#[cfg(all(test, target_arch = "x86_64", any(windows, target_os = "linux")))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{fmt::Write as _, sync::atomic::AtomicBool};

    fn asset(release: &str, data: &[u8]) -> Asset {
        let mut sha256 = String::new();
        for byte in Sha256::digest(data) {
            write!(sha256, "{byte:02x}").unwrap();
        }
        Asset {
            release: release.into(),
            target: host_target().unwrap().into(),
            sha256,
            size: data.len() as u64,
        }
    }

    fn control() -> Control<'static> {
        static STOP: AtomicBool = AtomicBool::new(false);
        Control {
            cancel: &STOP,
            progress: &|_, _| {},
        }
    }

    #[test]
    fn installation_hint_does_not_replace_verification() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        assert!(!has_installation(root)?);
        let exe = install(root, &asset("1.0.0", b"test"), &b"test"[..], &control())?;
        assert!(has_installation(root)?);
        fs::write(&exe, b"fake")?;
        assert!(has_installation(root)?);
        assert!(current(root, &control()).is_err());
        fs::remove_file(exe)?;
        assert!(!has_installation(root)?);
        Ok(())
    }

    #[test]
    fn a_client_whose_file_is_gone_can_be_installed_again() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let c = &control();
        let item = asset("1.0.0", b"abc");
        let path = install(root, &item, &b"abc"[..], c)?;
        fs::remove_file(&path)?;
        assert_eq!(current(root, c)?, None);
        assert_eq!(install(root, &item, &b"abc"[..], c)?, path);
        assert_eq!(current(root, c)?, Some((item, path)));
        Ok(())
    }

    #[test]
    fn upgrade_rollback_and_reactivate_preserve_version_floor() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = &tmp.path().join("prefs/ma-client");
        let old = asset("0.9.0", b"old");
        let new = asset("0.10.0", b"new");
        let c = &control();
        assert_eq!(current(root, c)?, None);
        preflight(root, &old)?;
        assert!(!root.exists());
        let first = install(root, &old, &b"old"[..], c)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&first)?.permissions().mode() & 0o777, 0o700);
        }
        let second = install(root, &new, &b"new"[..], c)?;
        assert_eq!(fs::read(&first)?, b"old");
        assert_eq!(current(root, c)?, Some((new.clone(), second.clone())));
        assert!(preflight(root, &old).is_err());
        assert!(preflight(root, &asset("0.10.0", b"alt")).is_err());
        assert_eq!(rollback(root, c)?, first);
        assert_eq!(current(root, c)?, Some((old, first)));
        assert!(rollback(root, c).is_err());
        assert!(preflight(root, &asset("0.9.1", b"mid")).is_err());
        assert_eq!(install(root, &new, std::io::empty(), c)?, second);
        assert_eq!(install(root, &new, std::io::empty(), c)?, second);
        Ok(())
    }

    #[test]
    fn prereleases_use_semver_order_and_keep_the_highest_floor_after_rollback() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let c = &control();
        let early = asset("1.1.0-rc.2", b"early");
        let later = asset("1.1.0-rc.10", b"later");
        let stable = asset("1.1.0", b"final");
        assert!(!below_version_floor(root, &early)?);
        let first = install(root, &early, &b"early"[..], c)?;
        assert!(!below_version_floor(root, &later)?);
        let second = install(root, &later, &b"later"[..], c)?;
        assert_ne!(first, second);
        assert!(below_version_floor(root, &early)?);
        assert!(below_version_floor(root, &asset("1.0.9", b"old"))?);
        assert!(!below_version_floor(root, &later)?);
        assert!(preflight(root, &asset("1.1.0-rc.10", b"other")).is_err());

        assert_eq!(rollback(root, c)?, first);
        let between = asset("1.1.0-rc.9", b"mid");
        assert!(below_version_floor(root, &between)?);
        assert!(preflight(root, &between).is_err());
        assert_eq!(install(root, &later, std::io::empty(), c)?, second);
        assert!(!below_version_floor(root, &stable)?);
        {
            let _lock = lock(root)?;
            record_start(root)?;
        }
        install(root, &stable, &b"final"[..], c)?;
        assert_eq!(rollback(root, c)?, second);
        assert!(below_version_floor(root, &asset("1.1.0-rc.11", b"rc"))?);
        assert!(!below_version_floor(root, &asset("1.2.0-beta.1", b"next"))?);
        Ok(())
    }

    #[test]
    fn untried_updates_preserve_the_fallback_until_process_creation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let c = &control();
        let add = |release: &str| install(root, &asset(release, b"ok"), &b"ok"[..], c);
        add("1.0.0")?;
        add("2.0.0")?;
        let third = add("3.0.0")?;
        assert_eq!(previous(root)?.unwrap().release, "1.0.0");
        {
            let _lock = lock(root)?;
            record_start(root)?;
        }
        add("4.0.0")?;
        assert_eq!(rollback(root, c)?, third);
        Ok(())
    }

    #[test]
    fn a_missing_older_fallback_does_not_displace_a_verified_active_file() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let c = &control();
        let add = |release: &str| install(root, &asset(release, b"ok"), &b"ok"[..], c);
        let first = add("1.0.0")?;
        let second = add("2.0.0")?;
        fs::remove_file(first)?;
        add("3.0.0")?;
        assert_eq!(rollback(root, c)?, second);
        Ok(())
    }

    #[test]
    fn invalid_and_cancelled_downloads_leave_active_release_unchanged() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let old = asset("1.0.0", b"old");
        let new = asset("2.0.0", b"new");
        let path = install(root, &old, &b"old"[..], &control())?;
        let before = fs::read(root.join("current.json"))?;
        for bytes in [&b"ne"[..], b"new!", b"bad"] {
            assert!(install(root, &new, bytes, &control()).is_err());
        }
        let stop = AtomicBool::new(false);
        let cancel = Control {
            cancel: &stop,
            progress: &|n, _| stop.store(n > 0, Ordering::Relaxed),
        };
        assert!(install(root, &new, &b"new"[..], &cancel).is_err());
        assert!(stop.load(Ordering::Relaxed));
        assert_eq!(before, fs::read(root.join("current.json"))?);
        assert_eq!(current(root, &control())?, Some((old, path)));
        assert!(!new.path(root).exists());
        assert_eq!(fs::read_dir(root)?.count(), 3);
        Ok(())
    }

    #[test]
    fn rechecks_previous_active_and_inactive_files_without_overwriting() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let c = &control();
        let old = install(root, &asset("1.0.0", b"old"), &b"old"[..], c)?;
        let new = asset("2.0.0", b"new");
        let active = install(root, &new, &b"new"[..], c)?;
        fs::write(&old, b"bad")?;
        assert!(rollback(root, c).is_err());
        assert_eq!(current(root, c)?.unwrap().0, new);
        fs::write(&old, b"old")?;
        fs::write(&active, b"bad")?;
        assert!(current(root, c).is_err());
        assert_eq!(rollback(root, c)?, old);
        assert!(install(root, &new, &b"new"[..], c).is_err());
        assert_eq!(fs::read(active)?, b"bad");
        assert_eq!(current(root, c)?.unwrap().1, old);
        Ok(())
    }

    #[test]
    fn invalid_metadata_fails_before_any_write() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = &tmp.path().join("store");
        for release in [
            "../1.0.0",
            "0.1.0-beta.01",
            "0.1.0-rc..1",
            "0.1.0-rc/1",
            "0.1.0-rc.1+build",
            "0.1.0+build",
            "1.0.0-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "00.0.1",
            "1.2",
            "1.2.3.4",
            "+1.2.3",
        ] {
            assert!(preflight(root, &asset(release, b"x")).is_err());
        }
        let valid = asset("1.2.3", b"x");
        for bad in [
            Asset {
                target: "other".into(),
                ..valid.clone()
            },
            Asset {
                sha256: "A".repeat(64),
                ..valid.clone()
            },
            Asset {
                size: 0,
                ..valid.clone()
            },
            Asset {
                size: 512 * 1024 * 1024 + 1,
                ..valid.clone()
            },
        ] {
            assert!(install(root, &bad, &b"x"[..], &control()).is_err());
        }
        assert!(!root.exists());
        Ok(())
    }

    #[test]
    fn refuses_concurrent_updates_corrupt_pointers_and_linked_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let item = asset("1.0.0", b"abc");
        let writer = lock(root)?;
        assert!(install(root, &item, &b"abc"[..], &control()).is_err());
        drop(writer);
        let path = install(root, &item, &b"abc"[..], &control())?;
        fs::hard_link(path, root.join("alias"))?;
        assert!(current(root, &control()).is_err());
        let pointer = root.join("current.json");
        fs::write(&pointer, b"{")?;
        assert!(install(root, &asset("2.0.0", b"new"), &b"new"[..], &control()).is_err());
        assert_eq!(fs::read(pointer)?, b"{");
        Ok(())
    }
}
