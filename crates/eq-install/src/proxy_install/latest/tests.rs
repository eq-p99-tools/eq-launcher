use super::*;
use crate::hash_file;
use std::io::Cursor;
use zip::{ZipWriter, write::SimpleFileOptions};

mod upgrades;

fn control() -> Control<'static> {
    static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    Control {
        cancel: &STOP,
        progress: &|_, _| {},
    }
}

#[test]
#[ignore = "Downloads the manifest-selected proxy into a private scratch tree. Does not run it."]
fn live_managed_proxy() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let destination = scratch.path().join("EQ");
    fs::create_dir(&destination)?;
    let ini = destination.join("proxyconfig.ini");
    fs::write(&ini, b"preserve")?;
    let package = latest(&control())?;
    let path = managed(&destination, 60, &control())?;
    ensure!(existing(&destination, &control())? == Some(path.clone()));
    ensure!(fs::read(&ini)? == b"preserve");
    ensure!(managed(&destination, 0, &control())? == path);
    eprintln!(
        "Verified {} from GitHub, {} bytes installed. No executable launched.",
        package.name,
        fs::metadata(path)?.len()
    );
    Ok(())
}

#[test]
fn read_only_version_check_skips_missing_and_unknown_files_and_keeps_offline_versions() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let game = tmp.path().join("game");
    let config = tmp.path().join("profile");
    fs::create_dir(&game)?;
    let exe = game.join(executable_name());
    let no_request = || panic!("Unexpected release request");
    assert_eq!(check_version(&game, &control())?, None);
    fs::write(&exe, b"test")?;
    assert!(check_with(&game, &control(), || Ok(config.clone()), no_request).is_err());
    assert!(!config.exists());
    let local = observed(&game, &control())?;
    const VERSION: &str = "2.0.1";
    let path = receipt_path(&config, &local);
    preferences::save(
        &path,
        &Receipt {
            version: VERSION.into(),
            executable: local.clone(),
        },
    )?;
    let check = |reply| check_with(&game, &control(), || Ok(config.clone()), || reply);
    let expected = |remote: Option<&str>| Some((VERSION.to_owned(), remote.map(str::to_owned)));
    assert_eq!(check(Ok(None))?, expected(None));
    assert_eq!(
        check(Err(anyhow::anyhow!("network failure")))?,
        expected(None)
    );
    let package = |inner: String| Package {
        version: VERSION.into(),
        inner,
        ..Default::default()
    };
    assert_eq!(
        check(Ok(Some(package(local.sha256))))?,
        expected(Some(VERSION))
    );
    assert_eq!(check(Ok(Some(package("0".repeat(64)))))?, expected(None));
    let next = Package {
        version: "2.0.2".into(),
        name: "P99LoginProxy-2.0.2.zip".into(),
        digest: "a".repeat(64),
        ..Default::default()
    };
    assert_eq!(check(Ok(Some(next)))?, expected(Some("2.0.2")));
    assert_eq!(fs::read(&exe)?, b"test");
    assert_eq!(fs::read_dir(&game)?.count(), 1);
    assert!(path.is_file());
    Ok(())
}

#[test]
fn receipt_version_check_detects_changes_and_cancellation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let game = tmp.path().join("game");
    fs::create_dir(&game)?;
    let config = tmp.path().join("profile");
    let exe = game.join(executable_name());
    fs::write(&exe, b"updated")?;
    let receipt = Receipt {
        version: "2.0.2".into(),
        executable: observed(&game, &control())?,
    };
    let path = receipt_path(&config, &receipt.executable);
    assert!(installed_version_in(&game, &config, &control()).is_err());
    preferences::save(&path, &receipt)?;
    assert_eq!(installed_version_in(&game, &config, &control())?, "2.0.2");
    let bytes = fs::read(&path)?;
    let get = || Ok(config.clone());

    assert_eq!(
        check_with(&game, &control(), get, || Ok(None))?,
        Some(("2.0.2".into(), None))
    );
    assert_eq!(
        check_with(&game, &control(), get, || Ok(Some(Package {
            version: "2.0.1".into(),
            ..Default::default()
        })))?,
        Some(("2.0.2".into(), None))
    );
    let stop = std::sync::atomic::AtomicBool::new(false);
    let ctl = Control {
        cancel: &stop,
        ..control()
    };
    assert!(
        check_with(&game, &ctl, get, || {
            stop.store(true, Ordering::Relaxed);
            Ok(None)
        })
        .is_err()
    );
    assert!(
        check_with(&game, &control(), get, || {
            fs::write(&exe, b"changed")?;
            Ok(None)
        })
        .is_err()
    );
    assert_eq!(fs::read(&path)?, bytes);
    let other = observed(&game, &control())?;
    fs::copy(&path, receipt_path(&config, &other))?;
    assert!(installed_version_in(&game, &config, &control()).is_err());
    Ok(())
}

fn package(root: &Path, name: &str) -> Result<(Package, Vec<u8>)> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(name, SimpleFileOptions::default())?;
    zip.write_all(b"synthetic")?;
    let bytes = zip.finish()?.into_inner();
    let path = root.join("test.zip");
    fs::write(&path, &bytes)?;
    Ok((
        Package {
            version: "2.0.2".into(),
            name: "P99LoginProxy-2.0.2.zip".into(),
            digest: hash_file(&path, &control())?,
            size: bytes.len() as u64,
            url: String::new(),
            inner: { crate::trust::sha256(b"synthetic") },
        },
        bytes,
    ))
}

#[test]
fn initial_verification_enrolls_only_the_selected_proxy_and_preserves_settings() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let config = tmp.path().join("profile");
    let folder = tmp.path().join("Selected game");
    let ini = folder.join("proxyconfig.ini");
    let (release, bytes) = package(tmp.path(), "P99LoginProxy-2.0.2.exe")?;
    let install = || {
        let dest = Destination::open(&folder, &control())?;
        qualify(&dest, &config, &release, None, &control(), || {
            Ok((bytes.len() as u64, bytes.as_slice()))
        })
    };
    assert!(install().is_err());
    assert!(!folder.exists());
    fs::create_dir(&folder)?;
    assert!(existing(&folder, &control())?.is_none());
    space::with_available(&[0], || assert!(install().is_err()));
    assert_eq!(fs::read_dir(&folder)?.count(), 0);
    let exe = install()?;
    assert_eq!(exe, folder.join(executable_name()));
    assert!(enrolled_at(&folder, &config)?);
    assert_eq!(cached(&folder, &config, &control())?, exe);
    fs::remove_file(&exe)?;
    assert!(!enrolled_at(&folder, &config)?);
    fs::write(&ini, b"preserve")?;
    assert_eq!(install()?, exe);
    assert_eq!(fs::read(&exe)?, b"synthetic");
    let fresh_profile = tmp.path().join("unseen");
    assert!(cached(&folder, &fresh_profile, &control()).is_err());
    let dest = Destination::open(&folder, &control())?;
    qualify(&dest, &fresh_profile, &release, None, &control(), || {
        Ok((bytes.len() as u64, bytes.as_slice()))
    })?;
    assert_eq!(cached(&folder, &fresh_profile, &control())?, exe);
    fs::write(&exe, b"updated")?;
    assert_eq!(cached(&folder, &config, &control())?, exe);
    assert_eq!(cached(&folder, &fresh_profile, &control())?, exe);
    assert!(cached(&folder, &tmp.path().join("other"), &control()).is_err());
    assert!(install().is_err());
    assert_eq!(fs::read(&exe)?, b"updated");
    assert_eq!(fs::read(&ini)?, b"preserve");
    Ok(())
}

#[test]
fn verified_receipt_enrolls_once_and_an_update_cannot_enroll_another_installation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let config = tmp.path().join("profile");
    let game = tmp.path().join("game");
    fs::create_dir(&game)?;
    let exe = executable(&game);
    fs::write(&exe, b"previous proxy")?;
    let old = observed(&game, &control())?;
    let receipt = receipt_path(&config, &old);
    preferences::save(
        &receipt,
        &Receipt {
            version: "2.1.0".into(),
            executable: old,
        },
    )?;
    assert!(!enrolled_at(&game, &config)?);
    assert_eq!(cached(&game, &config, &control())?, exe);
    assert!(enrolled_at(&game, &config)?);
    fs::remove_file(receipt)?;
    fs::remove_file(&exe)?;
    fs::write(&exe, b"self-updated proxy")?;
    let offline = Control {
        cancel: control().cancel,
        progress: &|_, _| panic!("enrolled proxy must not be rehashed"),
    };
    assert_eq!(cached(&game, &config, &offline)?, exe);
    assert!(!receipt_path(&config, &observed(&game, &control())?).exists());
    let moved = tmp.path().join("moved");
    fs::rename(&game, &moved)?;
    fs::create_dir(&game)?;
    fs::copy(executable(&moved), &exe)?;
    for root in [&game, &moved] {
        assert!(!enrolled_at(root, &config)?);
        assert!(cached(root, &config, &control()).is_err());
    }
    Ok(())
}

#[test]
fn enrollment_never_allows_a_link_or_empty_executable() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let game = tmp.path().join("game");
    let config = tmp.path().join("profile");
    fs::create_dir(&game)?;
    let (_, path) = enrollment(&config, &game)?;
    opt_in::save(&path, &game, true)?;
    let exe = executable(&game);
    fs::write(&exe, [])?;
    assert!(cached(&game, &config, &control()).is_err());
    fs::write(&exe, b"updated")?;
    let alias = tmp.path().join("alias");
    fs::hard_link(&exe, &alias)?;
    assert!(enrolled_at(&game, &config).is_err());
    assert!(cached(&game, &config, &control()).is_err());
    fs::remove_file(&exe)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&alias, &exe)?;
    #[cfg(windows)]
    if std::os::windows::fs::symlink_file(&alias, &exe).is_err() {
        return Ok(());
    }
    assert!(enrolled_at(&game, &config).is_err());
    assert!(cached(&game, &config, &control()).is_err());
    Ok(())
}

#[test]
fn never_publish_bad_member_hash_or_destination_race() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let folder = tmp.path().join("Selected game");
    fs::create_dir(&folder)?;
    let config = tmp.path().join("profile");
    let run = |pkg: &Package, bytes: &[u8], race: bool| {
        let dest = Destination::open(&folder, &control())?;
        qualify(&dest, &config, pkg, None, &control(), || {
            if race {
                fs::write(folder.join(executable_name()), b"winner")?;
            }
            Ok((bytes.len() as u64, bytes))
        })
    };
    let (wrong, bytes) = package(tmp.path(), "other.exe")?;
    assert!(run(&wrong, &bytes, false).is_err());
    let (mut good, bytes) = package(tmp.path(), "P99LoginProxy-2.0.2.exe")?;
    assert!(run(&wrong, &bytes, false).is_err());
    let mut tampered = bytes.clone();
    tampered[0] ^= 1;
    assert!(run(&good, &tampered, false).is_err());
    let digest = std::mem::replace(&mut good.inner, "0".repeat(64));
    assert!(run(&good, &bytes, false).is_err());
    good.inner = digest;
    for body in [
        &bytes[..bytes.len() - 1],
        &[bytes.as_slice(), &[1]].concat(),
    ] {
        let dest = Destination::open(&folder, &control())?;
        assert!(
            qualify(&dest, &config, &good, None, &control(), || {
                Ok((good.size, body))
            })
            .is_err()
        );
    }
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let ctl = Control {
        cancel: &cancel,
        progress: &|_, _| cancel.store(true, Ordering::Relaxed),
    };
    let dest = Destination::open(&folder, &ctl)?;
    assert!(
        qualify(&dest, &config, &good, None, &ctl, || {
            Ok((good.size, bytes.as_slice()))
        })
        .is_err()
    );
    assert!(cancel.load(Ordering::Relaxed));
    assert_eq!(fs::read_dir(&folder)?.count(), 0);
    assert!(run(&good, &bytes, true).is_err());
    assert_eq!(fs::read_dir(&folder)?.count(), 1);
    assert_eq!(fs::read(folder.join(executable_name()))?, b"winner");
    assert!(!config.exists());
    Ok(())
}
