//! Run the post-exit half of the handoff in a separate process. Two tiny
//! native programs stand in for the installed launcher and its replacement.
//! No GUI, package, user profile or network is involved.
use super::*;

const CHILD: &str = "EQ_TEST_LAUNCHER_HANDOFF_CHILD";
const INSTALL: &str = "Portable launcher";
const STAGE: &str = ".eq-launcher-update-fixture";

const RECORDER: &str = r#"
#![cfg_attr(windows, windows_subsystem = "windows")]
use std::{env, fs, io::{self, Write}, path::Path, thread, time::{Duration, Instant}};

fn main() {
    let role = env!("EQ_RECORDER_ROLE");
    let id = std::process::id().to_string();
    let mut args = env::args_os().skip(1);
    if role == "new" {
        assert_eq!(args.next().unwrap(), "--eq-launcher-update-restart");
        fs::write("attempt", &id).unwrap();
        if Path::new("reject").exists() {
            return; // No acknowledgement. The real helper must perform rollback.
        }
        let mut pipe = io::stdout().lock();
        pipe.write_all(b"eq-launcher-ready-1\n").unwrap();
        pipe.flush().unwrap();
    }
    assert!(args.next().is_none());
    #[cfg(target_os = "linux")]
    {
        assert!(env::var_os("APPIMAGE").is_none());
        let unpacked = env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_some();
        assert_eq!(unpacked, !Path::new("reject").exists());
    }
    let until = Instant::now() + Duration::from_secs(20);
    while !Path::new("probe").exists() {
        if Instant::now() >= until || !Path::new("attempt").exists() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    fs::write(format!("{role}.alive"), id).unwrap();
}
"#;

fn recorder(source: &Path, product: &Path, role: &str) -> Result<()> {
    let exe = executable(product);
    fs::create_dir_all(exe.parent().unwrap())?;
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = Command::new(rustc)
        .arg("--edition=2024")
        .arg(source)
        .arg("-o")
        .arg(&exe)
        .env("EQ_RECORDER_ROLE", role)
        .status()?;
    ensure!(status.success(), "Could not compile {role} recorder");
    #[cfg(target_os = "macos")]
    fs::write(product.join("Contents/fixture"), role)?;
    Ok(())
}

fn handoff_child(reject: bool) -> Result<()> {
    // The test child always creates its own fresh installation and builds
    // both recorders itself. Never accept executable paths from the caller.
    let base = env::current_dir()?.join(INSTALL);
    fs::create_dir(&base)?;
    let directory = base.join(STAGE);
    fs::create_dir(&directory)?;
    fs::create_dir(directory.join("prepared"))?;
    let paths = Layout::new(&base.join(PRODUCT), &directory)?;
    let source = base.join("recorder.rs");
    fs::write(&source, RECORDER)?;
    recorder(&source, &paths.current, "old")?;
    recorder(&source, &paths.candidate, "new")?;
    let pins = Pins {
        parent: std::process::id(),
        old: digest(&paths.current)?,
        new: digest(&paths.candidate)?,
    };
    ensure!(pins.old != pins.new, "Recorders must have distinct bytes");
    fs::write(base.join("pins"), serde_json::to_vec(&pins)?)?;
    if reject {
        fs::write(base.join("reject"), b"")?;
    }
    let result = activate_and_restart(&paths, &pins);
    if reject {
        ensure!(result.unwrap_err().to_string().contains("restored"));
    } else {
        result?;
    }
    Ok(())
}

fn wait_for(mut ready: impl FnMut() -> bool) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(10);
    while !ready() {
        ensure!(Instant::now() < until, "Timed out waiting for recorder");
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn native_restart_and_rollback() -> Result<()> {
    if let Some(mode) = env::var_os(CHILD) {
        ensure!(mode == "reject" || mode == "ready");
        return handoff_child(mode == "reject");
    }
    let test = format!(
        "{}::native_restart_and_rollback",
        module_path!().split_once("::").unwrap().1
    );
    for mode in ["ready", "reject"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let mut child = Command::new(env::current_exe()?);
        child
            .args(["--exact", &test, "--nocapture"])
            .current_dir(&root)
            .env(CHILD, mode);
        #[cfg(target_os = "linux")]
        child
            .env_remove("APPIMAGE_EXTRACT_AND_RUN")
            .env("APPIMAGE", "stale-parent.AppImage")
            .env(
                "APPDIR",
                if mode == "ready" {
                    "/tmp/appimage_extracted_0"
                } else {
                    "/tmp/.mount_eq-lau0"
                },
            );
        ensure!(child.status()?.success(), "Handoff child failed ({mode})");

        // No probe exists until the helper has exited. Merely creating a
        // process or receiving the first-frame acknowledgement isn't enough.
        let base = root.join(INSTALL);
        let paths = Layout::new(&base.join(PRODUCT), &base.join(STAGE))?;
        let pins: Pins = serde_json::from_slice(&fs::read(base.join("pins"))?)?;
        let attempt = fs::read_to_string(base.join("attempt"))?;
        let (role, expected) = if mode == "ready" {
            #[cfg(windows)]
            let backup = paths.directory.join("previous.exe");
            #[cfg(unix)]
            let backup = paths.candidate;
            assert_eq!(digest(&backup)?, pins.old);
            ("new", pins.new)
        } else {
            #[cfg(unix)]
            assert_eq!(digest(&paths.candidate)?, pins.new);
            ("old", pins.old)
        };
        assert_eq!(digest(&paths.current)?, expected);
        fs::write(base.join("probe"), b"")?;
        let alive = base.join(format!("{role}.alive"));
        wait_for(|| fs::read_to_string(&alive).is_ok_and(|id| !id.is_empty()))?;
        if mode == "ready" {
            assert_eq!(fs::read_to_string(&alive)?, attempt);
        } else {
            assert!(!base.join("new.alive").exists());
        }
        #[cfg(windows)]
        wait_for(|| fs::remove_file(&paths.current).is_ok())?;
        tmp.close()?;
    }
    Ok(())
}
