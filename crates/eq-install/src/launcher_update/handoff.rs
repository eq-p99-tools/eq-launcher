//! A verified caller copies its running binary into a private sibling directory.
//! The copy derives the installed program from its actual parent, not arguments.
//! Neither installer nor helper executes anything from the downloaded package
//! until both processes have checked the exact prepared payload.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tempfile::TempDir;

const HELPER: &str = "--eq-launcher-update-helper";
const RESTART: &str = "--eq-launcher-update-restart";
const ACK: &[u8] = b"eq-launcher-ready-1\n";
const WAIT: Duration = Duration::from_secs(60);
const PREFIX: &str = ".eq-launcher-update-";

#[cfg(windows)]
const PRODUCT: &str = "eq-launcher.exe";
#[cfg(target_os = "linux")]
const PRODUCT: &str = "eq-launcher.AppImage";
#[cfg(target_os = "macos")]
const PRODUCT: &str = "EQ Launcher.app";

fn executable(product: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        product.join("Contents/MacOS/eq-launcher")
    }
    #[cfg(not(target_os = "macos"))]
    {
        product.to_owned()
    }
}

pub(super) fn installed(runner: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    let path = runner.to_owned();
    #[cfg(target_os = "macos")]
    let path = runner
        .ancestors()
        .nth(3)
        .context("Missing launcher app bundle")?
        .to_owned();
    #[cfg(target_os = "linux")]
    let path = {
        let _ = runner;
        let path =
            PathBuf::from(env::var_os("APPIMAGE").context("Run from the installed AppImage")?);
        ensure!(
            path.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("eq-launcher") && s.ends_with(".AppImage")),
            "This AppImage was renamed. Rename it to eq-launcher.AppImage and start it again to update."
        );
        path
    };
    #[cfg(not(target_os = "linux"))]
    ensure!(
        same_file::is_same_file(executable(&path), runner)?,
        "Unexpected launcher executable"
    );
    ensure!(path.is_absolute(), "Expected an absolute launcher location");
    Ok(path)
}

fn helper(dir: &Path) -> PathBuf {
    dir.join(format!("handoff{}", env::consts::EXE_SUFFIX))
}

struct Layout {
    current: PathBuf,
    candidate: PathBuf,
    directory: PathBuf,
}

impl Layout {
    fn new(current: &Path, directory: &Path) -> Result<Self> {
        let parent = current
            .parent()
            .context("Missing launcher parent directory")?;
        crate::space::existing_directory(parent)?;
        let directory = crate::space::existing_directory(directory)?;
        let suffix = directory
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix(PREFIX));
        ensure!(
            suffix.is_some_and(|s| s.len() >= 6
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))),
            "Expected a private launcher update directory"
        );
        ensure!(
            same_file::is_same_file(directory.parent().context("Missing update parent")?, parent)?,
            "Update staging must be beside the launcher"
        );
        let prepared = crate::space::existing_directory(&directory.join("prepared"))?;
        Ok(Self {
            current: current.to_owned(),
            candidate: prepared.join(PRODUCT),
            directory,
        })
    }

    fn check(&self, pins: &Pins) -> Result<()> {
        Self::new(&self.current, &self.directory)?;
        ensure!(
            digest(&self.current)? == pins.old && digest(&self.candidate)? == pins.new,
            "Launcher or update changed during handoff"
        );
        Ok(())
    }
}

// Bind all bundle resources as well as the main executable. Reject links,
// special files and ambiguous layouts. Do not invoke either binary to probe it.
fn digest(product: &Path) -> Result<[u8; 32]> {
    fn visit(path: &Path, hash: &mut Sha256, depth: usize) -> Result<()> {
        ensure!(depth < 32, "Unexpected launcher bundle depth");
        let meta = fs::symlink_metadata(path)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                meta.file_attributes() & 0x400 == 0,
                "Redirected launcher file"
            );
        }
        if meta.is_dir() {
            ensure!(cfg!(target_os = "macos"), "Expected a launcher executable");
            let mut children = fs::read_dir(path)?
                .map(|f| f.map(|e| e.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            children.sort();
            hash.update(b"D");
            hash.update((children.len() as u64).to_le_bytes());
            for name in children {
                let bytes = name.as_encoded_bytes();
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
                visit(&path.join(name), hash, depth + 1)?;
            }
        } else {
            ensure!(meta.is_file(), "Expected a regular launcher file");
            hash.update(b"F");
            hash.update(meta.len().to_le_bytes());
            let mut data = File::open(path)?;
            let mut buffer = vec![0; 128 * 1024];
            loop {
                let count = data.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                hash.update(&buffer[..count]);
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    visit(product, &mut hash, 0)?;
    Ok(hash.finalize().into())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pins {
    parent: u32,
    old: [u8; 32],
    new: [u8; 32],
}

fn send_ack() -> Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(ACK)?;
    out.flush()?;
    Ok(())
}

fn acknowledged(child: &mut Child, wait: Duration) -> Result<bool> {
    let output = child.stdout.take().context("Missing handoff channel")?;
    let (send, receive) = mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || {
        let mut line = [0; ACK.len()];
        let ok = output.take(ACK.len() as u64).read_exact(&mut line).is_ok() && line == ACK;
        let _ = send.send(ok);
    })?;
    Ok(receive.recv_timeout(wait) == Ok(true) && child.try_wait()?.is_none())
}

/// Ends the whole process group: an AppImage that runs unpacked starts the
/// launcher as a child of its own.
#[cfg(unix)]
fn kill(child: &mut Child) -> io::Result<()> {
    use rustix::process::{Pid, Signal, kill_process_group};
    Ok(kill_process_group(Pid::from_child(child), Signal::KILL)?)
}

#[cfg(not(unix))]
fn kill(child: &mut Child) -> io::Result<()> {
    child.kill()
}

fn stop(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_none() && kill(child).is_err() {
        ensure!(
            child.try_wait()?.is_some(),
            "Could not stop the unresponsive launcher. The prior copy is retained."
        );
    }
    child.wait()?;
    Ok(())
}

pub(super) fn start(current: &Path, candidate: &Path, directory: TempDir) -> Result<()> {
    let runner = env::current_exe()?;
    let installed = installed(&runner)?;
    let paths = Layout::new(&installed, directory.path())?;
    ensure!(
        current.canonicalize()? == installed.canonicalize()?
            && candidate.canonicalize()? == paths.candidate.canonicalize()?,
        "Unexpected launcher update location"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&paths.directory, fs::Permissions::from_mode(0o700))?;
        ensure!(
            executable(&paths.candidate)
                .metadata()?
                .permissions()
                .mode()
                & 0o111
                != 0,
            "Prepared launcher is not executable"
        );
    }
    let pins = Pins {
        parent: std::process::id(),
        old: digest(&installed)?,
        new: digest(&paths.candidate)?,
    };
    let copy = helper(&paths.directory);
    {
        let mut file = File::create_new(&copy)?;
        io::copy(&mut File::open(&runner)?, &mut file)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    ensure!(
        digest(&copy)? == digest(&runner)?,
        "Launcher helper verification failed"
    );
    let mut child = crate::independent_command(&copy)
        .arg(HELPER)
        .current_dir(&paths.directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| -> Result<()> {
        let mut input = child.stdin.take().context("Missing helper pipe")?;
        serde_json::to_writer(&mut input, &pins)?;
        drop(input);
        ensure!(
            acknowledged(&mut child, WAIT)?,
            "The launcher helper did not confirm the verified update"
        );
        Ok(())
    })();
    if let Err(err) = result {
        stop(&mut child)?;
        return Err(err);
    }
    let _ = directory.keep();
    Ok(())
}

// One namespace operation publishes the new executable or bundle. The old
// launcher remains available throughout, including a crash between steps.
#[cfg(target_os = "macos")]
fn exchange(a: &Path, b: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE)?;
    Ok(())
}

// exFAT, NFS and ntfs-3g have no RENAME_EXCHANGE. With a copy of the old file,
// the first name still changes in one step.
#[cfg(target_os = "linux")]
fn exchange(a: &Path, b: &Path) -> Result<()> {
    let copy = b.with_extension("previous");
    fs::copy(a, &copy)?;
    File::open(&copy)?.sync_all()?;
    fs::rename(b, a)?;
    fs::rename(copy, b)?;
    Ok(())
}

fn link_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)
}

fn activate(paths: &Layout, pins: &Pins, launch: impl FnOnce(&Path) -> Result<bool>) -> Result<()> {
    activate_with(paths, pins, launch, link_file)
}

fn activate_with(
    paths: &Layout,
    pins: &Pins,
    launch: impl FnOnce(&Path) -> Result<bool>,
    link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<()> {
    paths.check(pins)?;
    #[cfg(windows)]
    let backup = {
        let file = paths.directory.join("previous.exe");
        link(&paths.current, &file).with_context(|| {
            format!(
                "Could not back up the launcher. Move eq-launcher.exe from {} to an NTFS folder (which supports hard links) and try again.",
                paths
                    .current
                    .parent()
                    .unwrap_or(paths.current.as_path())
                    .display()
            )
        })?;
        ensure!(digest(&file)? == pins.old, "Invalid launcher backup");
        fs::rename(&paths.candidate, &paths.current)?;
        file
    };
    #[cfg(unix)]
    let backup = {
        let _ = link;
        exchange(&paths.current, &paths.candidate)?;
        paths.candidate.clone()
    };
    let verify = || -> Result<()> {
        ensure!(
            digest(&paths.current)? == pins.new && digest(&backup)? == pins.old,
            "Launcher or backup changed. Both copies retained for manual recovery."
        );
        Ok(())
    };
    verify()?;
    // false means no new process is running. Err means a hung process
    // may still own the file, so never replace it behind its back.
    if launch(&paths.current)? {
        return Ok(());
    }
    verify()?;
    #[cfg(windows)]
    fs::rename(&backup, &paths.current)?;
    #[cfg(unix)]
    exchange(&paths.current, &backup)?;
    anyhow::bail!("Updated launcher failed to start. Previous launcher restored.")
}

fn command(product: &Path) -> Command {
    let mut cmd = crate::independent_command(&executable(product));
    if let Some(parent) = product.parent() {
        cmd.current_dir(parent);
    }
    // --appimage-extract-and-run unpacks here. Without FUSE, a restart needs it too.
    #[cfg(target_os = "linux")]
    if env::var("APPDIR").is_ok_and(|dir| dir.contains("/appimage_extracted_")) {
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1");
    }
    #[cfg(target_os = "linux")]
    for name in [
        "APPDIR",
        "APPIMAGE",
        "LD_LIBRARY_PATH",
        "LD_PRELOAD",
        "OWD",
        "ARGV0",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

fn restart(product: &Path) -> Result<bool> {
    let Ok(mut child) = command(product).arg(RESTART).stdout(Stdio::piped()).spawn() else {
        return Ok(false);
    };
    if acknowledged(&mut child, WAIT).unwrap_or(false) {
        return Ok(true);
    }
    stop(&mut child)?;
    Ok(false)
}

/// Where chmod has no effect, as on exFAT, the update folder is as open as the
/// launcher's own. Whoever can write to that one can replace the launcher anyway.
#[cfg(unix)]
fn check_private(directory: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let open = |path: &Path| {
        path.metadata()
            .map(|meta| meta.permissions().mode() & 0o077)
    };
    let parent = directory.parent().context("Missing update parent")?;
    ensure!(
        open(directory)? & !open(parent)? == 0,
        "Update directory must be private"
    );
    Ok(())
}

fn run_helper() -> Result<()> {
    let own_exe = env::current_exe()?;
    let dir = own_exe
        .parent()
        .context("Missing launcher update directory")?;
    ensure!(own_exe == helper(dir), "Unexpected update helper");
    #[cfg(unix)]
    check_private(dir)?;
    let pins: Pins = serde_json::from_reader(io::stdin().lock().take(4096))?;
    let me = Pid::from_u32(std::process::id());
    let parent = Pid::from_u32(pins.parent);
    let mut system = System::new()?;
    let basic = ProcessRefreshKind::nothing().without_tasks();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[me, parent]),
        true,
        basic.with_exe(UpdateKind::Always),
    );
    ensure!(
        system.process(me).and_then(|p| p.parent()) == Some(parent),
        "Unexpected launcher parent process"
    );
    let process = system.process(parent).context("Launcher is not running")?;
    let started = process.start_time();
    let runner = process.exe().context("Cannot identify launcher")?;
    ensure!(
        digest(runner)? == digest(&own_exe)?,
        "Launcher helper identity mismatch"
    );
    let paths = Layout::new(&installed(runner)?, dir)?;
    paths.check(&pins)?;
    send_ack()?;

    let wait = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(100));
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[parent]), true, basic);
        if !system.process(parent).is_some_and(|p| {
            p.start_time() == started && p.status() != sysinfo::ProcessStatus::Zombie
        }) {
            break;
        }
        ensure!(
            wait.elapsed() < WAIT,
            "Launcher still open. Update not applied."
        );
    }
    drop(system);
    activate_and_restart(&paths, &pins)
}

fn activate_and_restart(paths: &Layout, pins: &Pins) -> Result<()> {
    let result = activate(paths, pins, restart);
    if result.is_err() && digest(&paths.current)? == pins.old {
        drop(command(&paths.current).spawn()?);
    }
    result
}

/// Called before GUI initialization. No target, payload or path arguments.
pub(super) fn handle_args() -> Option<Result<()>> {
    let mut args = env::args_os().skip(1);
    if args.next()? != HELPER {
        return None;
    }
    if args.next().is_some() {
        return Some(Err(anyhow::anyhow!("Unexpected helper arguments")));
    }
    Some(run_helper())
}

/// The replacement acknowledges its first frame via an inherited pipe.
pub(super) fn ready() {
    static SENT: AtomicBool = AtomicBool::new(false);
    if !SENT.swap(true, Ordering::Relaxed) && env::args_os().nth(1).is_some_and(|s| s == RESTART) {
        let _ = send_ack();
    }
}

#[cfg(test)]
mod detached;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Result<(TempDir, Layout, Pins)> {
        let root = tempfile::tempdir()?;
        let parent = root.path().canonicalize()?;
        let dir = tempfile::Builder::new()
            .prefix(PREFIX)
            .tempdir_in(&parent)?
            .keep();
        fs::create_dir(dir.join("prepared"))?;
        let paths = Layout::new(&parent.join(PRODUCT), &dir)?;
        for (file, contents) in [(&paths.current, b"old"), (&paths.candidate, b"new")] {
            let exe = executable(file);
            fs::create_dir_all(exe.parent().unwrap())?;
            fs::write(exe, contents)?;
        }
        let pins = Pins {
            parent: 0,
            old: digest(&paths.current)?,
            new: digest(&paths.candidate)?,
        };
        Ok((root, paths, pins))
    }

    #[test]
    fn ready_keeps_the_verified_backup() -> Result<()> {
        let (_root, paths, pins) = fixture()?;
        activate(&paths, &pins, |file| {
            assert_eq!(digest(file)?, pins.new);
            Ok(true)
        })?;
        assert_eq!(digest(&paths.current)?, pins.new);
        #[cfg(windows)]
        assert_eq!(digest(&paths.directory.join("previous.exe"))?, pins.old);
        #[cfg(unix)]
        assert_eq!(digest(&paths.candidate)?, pins.old);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn the_update_folder_is_no_more_open_than_the_launchers() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir()?;
        let update = root.path().join("update");
        fs::create_dir(&update)?;
        for (own, mode, allowed) in [
            (0o755, 0o700, true),
            (0o755, 0o755, true),
            (0o755, 0o777, false),
            (0o700, 0o755, false),
        ] {
            fs::set_permissions(root.path(), fs::Permissions::from_mode(own))?;
            fs::set_permissions(&update, fs::Permissions::from_mode(mode))?;
            assert_eq!(check_private(&update).is_ok(), allowed, "{own:o} {mode:o}");
        }
        Ok(())
    }

    #[test]
    fn failed_restart_rolls_back() -> Result<()> {
        let (_root, paths, pins) = fixture()?;
        let error = activate(&paths, &pins, |path| {
            assert_eq!(digest(path)?, pins.new);
            Ok(false)
        })
        .unwrap_err();
        assert!(error.to_string().contains("restored"));
        assert_eq!(digest(&paths.current)?, pins.old);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn stopping_a_launcher_stops_its_children() -> Result<()> {
        let mut child = crate::independent_command(Path::new("/bin/sh"))
            .args(["-c", "sleep 60 & echo started; wait"])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut output = child.stdout.take().unwrap();
        output.read_exact(&mut [0; 8])?;
        stop(&mut child)?;
        // The output ends only when no process holds it any more.
        let (send, receive) = mpsc::channel();
        thread::spawn(move || send.send(output.read_to_end(&mut Vec::new())));
        assert_eq!(receive.recv_timeout(Duration::from_secs(10))??, 0);
        Ok(())
    }

    #[test]
    fn unconfirmed_shutdown_retains_both_versions() -> Result<()> {
        let (_root, paths, pins) = fixture()?;
        assert!(activate(&paths, &pins, |_| anyhow::bail!("failed to stop")).is_err());
        assert_eq!(digest(&paths.current)?, pins.new);
        #[cfg(windows)]
        assert_eq!(digest(&paths.directory.join("previous.exe"))?, pins.old);
        #[cfg(unix)]
        assert_eq!(digest(&paths.candidate)?, pins.old);
        Ok(())
    }

    #[test]
    fn no_rollback_over_a_later_edit() -> Result<()> {
        let (_root, paths, pins) = fixture()?;
        assert!(
            activate(&paths, &pins, |path| {
                fs::write(executable(path), b"edited")?;
                Ok(false)
            })
            .is_err()
        );
        assert_eq!(fs::read(executable(&paths.current))?, b"edited");
        Ok(())
    }

    #[test]
    fn require_private_sibling_and_unchanged_payloads() -> Result<()> {
        let (root, paths, pins) = fixture()?;
        assert!(Layout::new(&paths.current, root.path()).is_err());
        assert!(Layout::new(&paths.candidate, &paths.directory).is_err());
        for (path, original) in [(&paths.candidate, b"new"), (&paths.current, b"old")] {
            fs::write(executable(path), b"tampered")?;
            assert!(activate(&paths, &pins, |_| panic!("unverified restart")).is_err());
            assert_eq!(fs::read(executable(path))?, b"tampered");
            fs::write(executable(path), original)?;
        }
        paths.check(&pins)
    }

    #[cfg(windows)]
    #[test]
    fn failed_hard_link_asks_to_move_the_launcher_to_ntfs() -> Result<()> {
        let (_root, paths, pins) = fixture()?;
        let error = activate_with(
            &paths,
            &pins,
            |_| panic!("unverified restart"),
            |_, _| {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "hard links unsupported",
                ))
            },
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("NTFS folder"), "{message}");
        assert_eq!(digest(&paths.current)?, pins.old);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn locked_target_keeps_original() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let (_root, paths, pins) = fixture()?;
        let _lock = File::options()
            .read(true)
            .share_mode(1)
            .open(&paths.current)?;
        assert!(activate(&paths, &pins, |_| panic!("locked launcher was replaced")).is_err());
        paths.check(&pins)
    }

    #[cfg(unix)]
    #[test]
    fn symlink_refused_before_swap() -> Result<()> {
        let (_root, paths, pins) = fixture()?;
        let exe = executable(&paths.candidate);
        let linked = paths.directory.join("linked");
        fs::rename(&exe, &linked)?;
        std::os::unix::fs::symlink(linked, exe)?;
        assert!(activate(&paths, &pins, |_| panic!("link followed")).is_err());
        assert_eq!(digest(&paths.current)?, pins.old);
        Ok(())
    }
}
