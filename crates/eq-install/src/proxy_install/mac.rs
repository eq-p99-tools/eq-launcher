//! Install only the signed proxy app from a privately downloaded, authenticated
//! DMG. Never copy the image's Applications link, attributes or helper files.
use super::{active, publish};
use crate::{Control, hash_file, repair::Root, space};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) const APP: &str = "P99 Login Proxy.app";
const EXE: &str = "Contents/MacOS/P99LoginProxy";
const DIRS: [&str; 4] = [
    "Contents",
    "Contents/MacOS",
    "Contents/Resources",
    "Contents/_CodeSignature",
];
const FILES: [&str; 4] = [
    EXE,
    "Contents/Info.plist",
    "Contents/Resources/icon.icns",
    "Contents/_CodeSignature/CodeResources",
];
const LIMIT: u64 = 128 << 20;
const HDI: &str = "/usr/bin/hdiutil";

fn run(command: &mut Command) -> Result<()> {
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()?;
    ensure!(
        status.success(),
        "Proxy verification failed in {} ({status})",
        command.get_program().to_string_lossy()
    );
    Ok(())
}

fn signed(path: &Path, app: bool, control: &Control<'_>) -> Result<()> {
    active(control)?;
    // Assess the stapled outer image before checking the inner app. Do not
    // depend on localized spctl text, the display name or the user's overrides.
    let mut gatekeeper = Command::new("/usr/sbin/spctl");
    gatekeeper.args(["--assess", "--type"]);
    if app {
        gatekeeper.arg("execute");
    } else {
        gatekeeper.args(["open", "--context", "context:primary-signature"]);
    }
    run(gatekeeper.arg(path)).context("Gatekeeper rejected the proxy")?;
    active(control)?;
    let mut requirement = String::from(
        "=anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"62KHGJT9MM\" and notarized",
    );
    let mut check = Command::new("/usr/bin/codesign");
    check.args(["--verify", "--strict"]);
    if app {
        requirement.push_str(" and identifier \"com.p99loginproxy.app\"");
        check.args(["--deep", "--all-architectures"]);
    }
    run(check.arg("-R").arg(requirement).arg(path))
        .context("Proxy signature, notarization or developer identity check failed")?;
    active(control)
}

fn regular(path: &Path) -> Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && (1..=LIMIT).contains(&meta.len()),
        "Invalid proxy file"
    );
    #[cfg(unix)]
    ensure!(
        std::os::unix::fs::MetadataExt::nlink(&meta) == 1,
        "Linked proxy file"
    );
    #[cfg(windows)]
    ensure!(
        winapi_util::file::information(&File::open(path)?)?.number_of_links() == 1,
        "Linked proxy file"
    );
    Ok(meta.len())
}

fn check_pin(pin: &str) -> Result<()> {
    ensure!(
        pin.len() == 64
            && pin
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Invalid proxy executable pin"
    );
    Ok(())
}

// Reject unknown resources too. Never descend into a directory until its
// fixed path and all ancestors have been checked without following links.
fn checked_layout(base: &Path, control: &Control<'_>) -> Result<PathBuf> {
    active(control)?;
    let app = base.join(APP);
    let mut remaining = LIMIT;
    let mut count = 0;
    for dir in std::iter::once("").chain(DIRS) {
        let directory = if dir.is_empty() {
            app.clone()
        } else {
            app.join(dir)
        };
        space::existing_directory(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                fs::metadata(&directory)?.dev() == fs::metadata(base)?.dev(),
                "Mounted proxy subdirectory"
            );
        }
        for item in directory.read_dir()? {
            let path = item?.path();
            let rel = path.strip_prefix(&app)?;
            if FILES.iter().any(|f| rel == Path::new(f)) {
                remaining = remaining
                    .checked_sub(regular(&path)?)
                    .context("Oversized proxy app")?;
            } else {
                ensure!(
                    DIRS.iter().any(|d| rel == Path::new(d)),
                    "Unexpected proxy bundle member"
                );
            }
            count += 1;
        }
    }
    ensure!(count == FILES.len() + DIRS.len(), "Incomplete proxy bundle");
    let executable = app.join(EXE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = fs::metadata(&executable)?.mode();
        ensure!(
            mode & 0o6100 == 0o100,
            "Invalid proxy executable permissions"
        );
    }
    Ok(executable)
}

fn layout(base: &Path, pin: &str, control: &Control<'_>) -> Result<PathBuf> {
    check_pin(pin)?;
    let executable = checked_layout(base, control)?;
    ensure!(
        hash_file(&executable, control)? == pin,
        "Proxy executable checksum mismatch"
    );
    Ok(executable)
}

// The publisher, app identifier, notarization, bundle shape and link checks
// remain mandatory when the proxy replaces its own signed app.
pub(super) fn verify_enrolled(game: &Path, control: &Control<'_>) -> Result<()> {
    let game = Root::open(game)?;
    checked_layout(&game.path, control)?;
    signed(&game.path.join(APP), true, control)?;
    game.check()
}

pub(super) fn verify(game: &Path, exe_sha256: &str, control: &Control<'_>) -> Result<PathBuf> {
    active(control)?;
    let game = Root::open(game)?;
    let executable = layout(&game.path, exe_sha256, control)?;
    signed(&game.path.join(APP), true, control)?;
    game.check()?;
    Ok(executable)
}

fn stage(mount: &Path, stage: &Path, control: &Control<'_>) -> Result<()> {
    let source = mount.join(APP);
    let dest = stage.join(APP);
    fs::create_dir(&dest)?;
    for dir in DIRS {
        fs::create_dir(dest.join(dir))?;
    }
    let mut buf = vec![0; 128 * 1024];
    for file in FILES {
        active(control)?;
        let path = source.join(file);
        let mut remaining = regular(&path)?;
        let mut input = File::open(path)?;
        let mut out = File::create_new(dest.join(file))?;
        loop {
            active(control)?;
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            remaining = remaining
                .checked_sub(n as u64)
                .context("Oversized proxy member")?;
            out.write_all(&buf[..n])?;
        }
        ensure!(remaining == 0, "Truncated proxy member");
        #[cfg(unix)]
        if file == EXE {
            use std::os::unix::fs::PermissionsExt;
            out.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        out.sync_all()?;
    }
    Ok(())
}

pub(super) fn install(
    package: &Path,
    game: &Path,
    exe_sha256: &str,
    control: &Control<'_>,
) -> Result<PathBuf> {
    active(control)?;
    check_pin(exe_sha256)?;
    let game = Root::open(game)?;
    let destination = game.path.join(APP);
    match fs::symlink_metadata(&destination) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
        Ok(_) => anyhow::bail!("Proxy app already installed"),
    }
    let package = std::path::absolute(package)?;
    space::existing_directory(package.parent().context("Invalid proxy package path")?)?;
    regular(&package)?;
    signed(&package, false, control)?;
    run(Command::new(HDI).arg("verify").arg(&package))?;
    active(control)?;
    game.check()?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".eq-launcher-proxy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let mut work = builder.tempdir_in(&game.path)?;
    let mount = work.path().join("image");
    fs::create_dir(&mount)?;
    run(Command::new(HDI)
        .args([
            "attach",
            "-readonly",
            "-nobrowse",
            "-noautoopen",
            "-mountpoint",
        ])
        .arg(&mount)
        .arg(&package))?;
    // Never recursively clean up an attached volume if both detach attempts fail.
    work.disable_cleanup(true);
    let result =
        verify(&mount, exe_sha256, control).and_then(|_| stage(&mount, work.path(), control));
    run(Command::new(HDI).arg("detach").arg(&mount))
        .or_else(|_| run(Command::new(HDI).args(["detach", "-force"]).arg(&mount)))
        .context("Could not detach the proxy image")?;
    work.disable_cleanup(false);
    result?;
    verify(work.path(), exe_sha256, control)?;
    game.check()?;
    active(control)?;
    // Existing proxy installation primitive uses renameat_with(NOREPLACE).
    publish(&work.path().join(APP), &destination)?;
    Ok(destination.join(EXE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn control() -> Control<'static> {
        static STOP: AtomicBool = AtomicBool::new(false);
        Control {
            cancel: &STOP,
            progress: &|_, _| {},
        }
    }

    fn fixture(root: &Path) -> Result<String> {
        let app = root.join(APP);
        for name in FILES {
            let path = app.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, name.as_bytes())?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(app.join(EXE), fs::Permissions::from_mode(0o755))?;
        }
        hash_file(&app.join(EXE), &control())
    }

    #[test]
    fn pinned_bundle_only_and_publish_refuses_existing_folder() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let pin = fixture(&root)?;
        for member in FILES {
            assert!(crate::scan::local_setting(&format!("{APP}/{member}")));
        }
        fs::write(root.join("Applications"), b"unrelated")?;
        let work = root.join("stage");
        fs::create_dir(&work)?;
        layout(&root, &pin, &control())?;
        stage(&root, &work, &control())?;
        assert_eq!(layout(&work, &pin, &control())?, work.join(APP).join(EXE));
        assert_eq!(work.read_dir()?.count(), 1);
        assert!(stage(&root, &work, &control()).is_err());
        let dst = root.join("existing");
        fs::create_dir(&dst)?;
        assert!(publish(&work.join(APP), &dst).is_err());
        assert_eq!(dst.read_dir()?.count(), 0);
        assert!(
            install(&root.join("missing"), &root, &pin, &control())
                .unwrap_err()
                .to_string()
                .contains("already installed")
        );
        Ok(())
    }

    #[test]
    fn reject_changed_unknown_missing_and_linked_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let pin = fixture(&root)?;
        let app = root.join(APP);
        let unexpected = app.join("Contents/MacOS/helper");
        fs::write(&unexpected, b"foreign")?;
        assert!(layout(&root, &pin, &control()).is_err());
        fs::remove_file(unexpected)?;
        let link = root.join("alias");
        fs::hard_link(app.join(EXE), &link)?;
        assert!(layout(&root, &pin, &control()).is_err());
        fs::remove_file(link)?;
        fs::write(app.join(EXE), b"modified")?;
        assert!(
            verify(&root, &pin, &control())
                .unwrap_err()
                .to_string()
                .contains("checksum mismatch")
        );
        let pin = fixture(&root)?;
        fs::remove_file(app.join(FILES[1]))?;
        assert!(layout(&root, &pin, &control()).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reject_bundle_directory_link() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let pin = fixture(&root)?;
        let dir = root.join(APP).join("Contents/MacOS");
        fs::rename(&dir, root.join("elsewhere"))?;
        std::os::unix::fs::symlink(root.join("elsewhere"), dir)?;
        assert!(layout(&root, &pin, &control()).is_err());
        Ok(())
    }

    #[test]
    fn no_tools_or_writes_on_invalid_pin_or_pre_cancel() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let package = root.join("example.dmg");
        fs::write(&package, b"synthetic")?;
        let cancel = Control {
            cancel: &AtomicBool::new(true),
            ..control()
        };
        assert!(install(&package, &root, &"a".repeat(64), &cancel).is_err());
        assert!(verify(&root, &"a".repeat(64), &cancel).is_err());
        for pin in ["", &"F".repeat(64), &"1".repeat(63)] {
            assert!(
                install(&package, &root, pin, &control())
                    .unwrap_err()
                    .to_string()
                    .contains("pin")
            );
        }
        assert_eq!(root.read_dir()?.count(), 1);
        Ok(())
    }
}
