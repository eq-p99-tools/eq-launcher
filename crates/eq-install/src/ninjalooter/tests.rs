#![cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
use super::*;
use crate::trust::sha256;
use std::{
    io::{Cursor, Write},
    sync::atomic::AtomicBool,
};
use zip::{ZipWriter, write::SimpleFileOptions};

const VERSION: &str = "2.0.0-rc.10";

#[test]
fn launching_only_on_request_leaves_utility_running_after_launcher_exits() -> Result<()> {
    use std::process::Command;
    use std::time::{Duration, Instant};
    // Use an isolated child as the launcher, including its private preferences.
    const CHILD: &str = "EQ_NINJA_LAUNCH_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let root = std::env::current_dir()?;
        let exe = root.join(FOLDER).join(EXE);
        assert!(!exe.with_extension("ready").exists());
        drop(spawn(&root, &control())?);
        return Ok(());
    }
    let base = tempfile::tempdir()?;
    let root = base.path().join("EQ");
    fs::create_dir(&root)?;
    let config = base.path().join("prefs");
    let source = base.path().join("utility.rs");
    let binary = base.path().join("utility.exe");
    fs::write(
        &source,
        r#"
        fn main() {
            assert_eq!(std::env::args_os().count(), 1);
            let exe = std::env::current_exe().unwrap();
            assert_eq!(exe.parent().unwrap().canonicalize().unwrap(),
                       std::env::current_dir().unwrap().canonicalize().unwrap());
            std::fs::write(exe.with_extension("ready"), b"").unwrap();
            for _ in 0..500 {
                if exe.with_extension("finish").exists() {
                    std::fs::write(exe.with_extension("done"), b"").unwrap();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    "#,
    )?;
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    assert!(
        Command::new(rustc)
            .arg(source)
            .arg("-o")
            .arg(&binary)
            .status()?
            .success()
    );
    let app = fs::read(&binary)?;
    let previous = b"earlier release";
    let archive = package(previous)?;
    let size = archive.len() as u64;
    let exe = setup(&root, &config.join("eq-launcher"), size, &control()).run(
        || release(VERSION, size, &sha256(&archive), &sha256(previous)),
        |_, _| Ok(Cursor::new(&archive)),
    )?;
    let profile = config.join("eq-launcher");
    assert_eq!(installed_version_in(&root, &profile, &control())?, VERSION);
    // Emulate NinjaLooter's own update by replacing the original image.
    // The new helper has no launcher receipt and must launch offline.
    fs::rename(&exe, exe.with_extension("previous"))?;
    fs::copy(&binary, &exe)?;
    assert_eq!(fs::read(&exe)?, app);
    assert!(installed_version_in(&root, &profile, &control()).is_err());
    assert_eq!(
        verify_existing(&root, &config.join("eq-launcher"), &control(), || panic!(
            "offline"
        ))?,
        Some(exe.clone())
    );
    assert!(!exe.with_extension("ready").exists());
    let status = Command::new(std::env::current_exe()?)
        .current_dir(&root)
        .env("LOCALAPPDATA", &config).env("XDG_CONFIG_HOME", &config)
        .env(CHILD, "1")
        .args(["--exact","ninjalooter::tests::launching_only_on_request_leaves_utility_running_after_launcher_exits"])
        .status()?;
    assert!(status.success());
    let wait = |event: &str| {
        let start = Instant::now();
        while !exe.with_extension(event).is_file() {
            assert!(start.elapsed() < Duration::from_secs(8), "Missing {event}");
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    wait("ready");
    fs::write(exe.with_extension("finish"), b"")?;
    wait("done");
    Ok(())
}

fn control() -> Control<'static> {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &CANCEL,
        progress: &|_, _| {},
    }
}

fn zip(name: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(name, SimpleFileOptions::default())?;
    zip.write_all(bytes)?;
    Ok(zip.finish()?.into_inner())
}

fn package(bytes: &[u8]) -> Result<Vec<u8>> {
    if cfg!(windows) {
        zip(&format!("ninjalooter-{VERSION}.exe"), bytes)
    } else {
        Ok(bytes.to_vec())
    }
}

fn release(version: &str, size: u64, package: &str, exe: &str) -> Result<(String, Resource)> {
    let suffix = if cfg!(windows) {
        ".zip"
    } else {
        "-x86_64.AppImage"
    };
    let asset = serde_json::from_value(serde_json::json!({
        "url":format!("https://github.com/eq-p99-tools/ninjalooter/releases/download/v{version}/ninjalooter-{version}{suffix}"),
        "size":size, "sha256":package, "executable_sha256":exe,
    }))?;
    Ok((version.to_string(), asset))
}

fn setup<'a>(root: &'a Path, config: &'a Path, size: u64, control: &'a Control<'a>) -> Install<'a> {
    Install {
        root,
        config,
        expected_bytes: size,
        rate: None,
        control,
    }
}

#[test]
fn install_only_initializes_missing_portable_settings() -> Result<()> {
    for before in [
        None,
        Some(&b""[..]),
        Some(&b"[default]\nlogdir = custom\nother = yes\n"[..]),
    ] {
        let game = tempfile::tempdir()?;
        let config = tempfile::tempdir()?;
        let folder = game.path().join(FOLDER);
        fs::create_dir(&folder)?;
        let ini = folder.join("ninjalooter.ini");
        if let Some(contents) = before {
            fs::write(&ini, contents)?;
        }
        let bytes = package(b"test")?;
        let size = bytes.len() as u64;
        setup(game.path(), config.path(), size, &control()).run(
            || release(VERSION, size, &sha256(&bytes), &sha256(b"test")),
            |_, _| Ok(bytes.as_slice()),
        )?;
        let expected = if std::env::var_os("NINJALOOTER_HOME").is_none()
            && before.is_none_or(<[u8]>::is_empty)
        {
            Some(&b"[default]\nlogdir = ../Logs\n"[..])
        } else {
            before
        };
        if let Some(contents) = expected {
            assert_eq!(fs::read(&ini)?, contents);
        } else {
            assert!(!ini.exists());
        }
        assert!(!game.path().join("Logs").exists());
    }
    Ok(())
}

#[test]
fn self_updates_work_offline_and_preserve_settings() -> Result<()> {
    let game = tempfile::tempdir()?;
    let root = game.path();
    let settings = tempfile::tempdir()?;
    let config = settings.path();
    let dir = root.join(FOLDER);
    fs::create_dir(&dir)?;
    let prefs = dir.join("settings.json");
    fs::write(&prefs, b"mine")?;
    let package = package(b"before")?;
    let size = package.len() as u64;
    let first = || release(VERSION, size, &sha256(&package), &sha256(b"before"));
    let running = control();
    let install = || setup(root, config, size, &running);
    assert_eq!(existing(root)?, None);
    let path = install().run(first, |_, _| Ok(package.as_slice()))?;
    assert_eq!(path, dir.join(EXE));
    assert_eq!(fs::read(&path)?, b"before");
    assert_eq!(existing(root)?.as_ref(), Some(&path));
    let cmd = command(&path)?;
    assert_eq!(cmd.get_program(), path.as_os_str());
    assert_eq!(cmd.get_current_dir(), Some(dir.as_path()));
    assert_eq!(cmd.get_args().count(), 0);
    let no_body = |_: &Resource, _: Option<u64>| -> Result<fs::File> { panic!("No download") };
    assert_eq!(
        install().run(|| panic!("No metadata fetch"), no_body)?,
        path
    );
    let ini = dir.join("ninjalooter.ini");
    fs::write(&ini, b"changed")?;
    fs::write(&path, b"new")?;
    assert_eq!(
        verify_existing(root, config, &control(), || panic!("No release check"))?,
        Some(path.clone())
    );
    assert_eq!(
        setup(root, config, 0, &running).run(|| panic!("Already verified"), no_body)?,
        path
    );
    assert_eq!(fs::read(ini)?, b"changed");
    assert_eq!(fs::read(&path)?, b"new");
    assert_eq!(fs::read(&prefs)?, b"mine");
    fs::hard_link(&path, dir.join("other"))?;
    assert!(existing(root).is_err());
    Ok(())
}

#[test]
fn enrollment_binds_both_directories_and_never_comes_from_the_ui_choice() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("EQ");
    let config = temp.path().join("launcher");
    let folder = root.join(FOLDER);
    let exe = folder.join(EXE);
    let create = || -> Result<()> {
        fs::create_dir_all(&folder)?;
        fs::write(&exe, b"initial")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    };
    let offline = || verify_existing(&root, &config, &control(), || Ok(None));
    create()?;
    opt_in::save(&config.join("ninjalooter.json"), &root, true)?;
    assert_eq!(offline()?, None);
    let qualify = |bytes: &[u8]| {
        verify_existing(&root, &config, &control(), || {
            release(VERSION, 7, &sha256(bytes), &sha256(bytes)).map(Some)
        })
    };
    assert!(qualify(b"wrong").is_err());
    assert_eq!(offline()?, None);
    assert_eq!(qualify(b"initial")?, Some(exe.clone()));
    fs::write(&exe, b"self-updated")?;
    assert_eq!(offline()?, Some(exe.clone()));

    // Replacing only the utility directory requires fresh qualification.
    fs::rename(&folder, root.join("old-utility"))?;
    create()?;
    fs::write(&exe, b"unknown")?;
    assert_eq!(offline()?, None);
    // An independently verified older receipt can migrate this folder once.
    fs::write(&exe, b"initial")?;
    assert_eq!(offline()?, Some(exe.clone()));
    fs::write(&exe, b"updated again")?;
    assert_eq!(offline()?, Some(exe.clone()));

    // Moving the same utility back into a replaced game must also fail.
    let old_game = temp.path().join("other");
    fs::rename(&root, &old_game)?;
    fs::create_dir(&root)?;
    fs::rename(old_game.join(FOLDER), &folder)?;
    assert_eq!(offline()?, None);
    Ok(())
}

#[test]
fn refuses_changed_size_bad_hashes_wrong_zip_members_and_concurrent_install() -> Result<()> {
    let game = tempfile::tempdir()?;
    let root = game.path();
    let config = tempfile::tempdir()?;
    let bytes = package(b"good")?;
    let size = bytes.len() as u64;
    let release_for = |body: &[u8], exe: &[u8]| release(VERSION, size, &sha256(body), &sha256(exe));
    let good = || release_for(&bytes, b"good");
    let running = control();
    let install = || setup(root, config.path(), size, &running);
    let panic_fetch = |_: &Resource, _: Option<u64>| -> Result<fs::File> { panic!("No download") };
    assert!(
        setup(root, config.path(), size + 1, &running)
            .run(good, panic_fetch)
            .is_err()
    );
    let cancel = AtomicBool::new(true);
    let stopped = Control {
        cancel: &cancel,
        progress: &|_, _| {},
    };
    assert!(
        Install {
            control: &stopped,
            ..install()
        }
        .run(good, panic_fetch)
        .is_err()
    );
    space::with_available(&[0], || assert!(install().run(good, panic_fetch).is_err()));
    for (body, exe) in [(&b"bad"[..], &b"good"[..]), (&bytes[..], &b"bad"[..])] {
        assert!(
            install()
                .run(|| release_for(body, exe), |_, _| Ok(bytes.as_slice()))
                .is_err()
        );
        assert_eq!(existing(root)?, None);
    }
    let wrong = root.join("wrong.zip");
    fs::write(&wrong, zip("unexpected.exe", b"good")?)?;
    assert!(
        extract(
            &wrong,
            &root.join("bad.exe"),
            VERSION,
            &sha256(b"good"),
            &control()
        )
        .is_err()
    );
    let exe = root.join(FOLDER).join(EXE);
    assert!(
        install()
            .run(good, |_, _| {
                fs::write(&exe, b"concurrent")?;
                Ok(bytes.as_slice())
            })
            .is_err()
    );
    assert_eq!(fs::read(&exe)?, b"concurrent");
    assert!(!root.join(FOLDER).join("ninjalooter.ini").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejects_redirected_app_folder() -> Result<()> {
    let root = tempfile::tempdir()?;
    let elsewhere = tempfile::tempdir()?;
    std::os::unix::fs::symlink(elsewhere.path(), root.path().join(FOLDER))?;
    assert!(existing(root.path()).is_err());
    Ok(())
}

// Uses the platform's release bytes from a private directory. No network,
// no shared settings, no execution of the resulting binary.
#[test]
#[ignore = "requires a reviewed NinjaLooter package and both digest pins"]
fn rehearse_ninjalooter_install() -> Result<()> {
    let trial = PathBuf::from(std::env::var_os("NINJALOOTER_TRIAL").context("trial")?);
    let version = std::env::var("NINJALOOTER_VERSION")?;
    let outer = std::env::var("NINJALOOTER_SHA256")?;
    let inner = std::env::var("NINJALOOTER_EXE_SHA256")?;
    let suffix = if cfg!(windows) {
        ".zip"
    } else {
        "-x86_64.AppImage"
    };
    let archive = trial.join(format!("ninjalooter-{version}{suffix}"));
    let size = fs::metadata(&archive)?.len();
    let game = tempfile::tempdir_in(&trial)?;
    let config = tempfile::tempdir_in(&trial)?;
    let running = control();
    let install = || setup(game.path(), config.path(), size, &running);
    let exe = install().run(
        || release(&version, size, &outer, &inner),
        |_, _| Ok(fs::File::open(&archive)?),
    )?;
    assert_eq!(observed(&exe, &control())?.sha256, inner);
    if std::env::var_os("NINJALOOTER_HOME").is_none() {
        assert_eq!(
            fs::read(game.path().join(FOLDER).join("ninjalooter.ini"))?,
            b"[default]\nlogdir = ../Logs\n"
        );
    }
    assert_eq!(
        verify_existing(game.path(), config.path(), &control(), || panic!(
            "offline reuse"
        ))?,
        Some(exe)
    );
    Ok(())
}

#[test]
fn installed_version_requires_a_matching_receipt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("game");
    let config = tmp.path().join("config");
    fs::create_dir(&root)?;
    let archive = package(b"first")?;
    let exe = setup(&root, &config, archive.len() as u64, &control()).run(
        || {
            release(
                VERSION,
                archive.len() as u64,
                &sha256(&archive),
                &sha256(b"first"),
            )
        },
        |_, _| Ok(Cursor::new(&archive)),
    )?;
    let first = observed(&exe, &control())?;
    fs::write(&exe, b"second")?;
    let second = observed(&exe, &control())?;
    assert!(installed_version_in(&root, &config, &control()).is_err());
    fs::copy(receipt(&config, &first), receipt(&config, &second))?;
    assert!(installed_version_in(&root, &config, &control()).is_err());
    Ok(())
}
