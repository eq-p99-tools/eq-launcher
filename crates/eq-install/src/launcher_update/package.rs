//! Extract a previously authenticated, size-checked release into private
//! staging. No artifact is run. The caller owns the temporary directory.
use crate::{Control, trust::valid_pin};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

const LIMIT: u64 = 512 << 20;

fn active(control: &Control<'_>) -> Result<()> {
    ensure!(
        !control.cancel.load(Ordering::Relaxed),
        "Launcher update cancelled"
    );
    Ok(())
}

fn regular(path: &Path) -> Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file(), "Expected a regular launcher package file");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0
                && winapi_util::file::information(&File::open(path)?)?.number_of_links() == 1,
            "Linked launcher file"
        );
    }
    #[cfg(unix)]
    ensure!(
        std::os::unix::fs::MetadataExt::nlink(&meta) == 1,
        "Linked launcher file"
    );
    Ok(meta.len())
}

pub(super) fn prepare(
    package: &Path,
    directory: &Path,
    executable_sha256: &str,
    control: &Control<'_>,
) -> Result<PathBuf> {
    active(control)?;
    ensure!(
        valid_pin(executable_sha256),
        "Invalid launcher executable pin"
    );
    let package = std::path::absolute(package)?;
    crate::space::existing_directory(package.parent().context("Invalid launcher package path")?)?;
    ensure!(regular(&package)? > 0, "Empty launcher package");
    let directory = crate::space::existing_directory(directory)?;
    ensure!(
        directory.read_dir()?.next().is_none(),
        "Launcher staging directory must be empty"
    );

    #[cfg(windows)]
    return windows(&package, &directory, executable_sha256, control);
    #[cfg(target_os = "linux")]
    return appimage(&package, &directory, executable_sha256, control);
    #[cfg(target_os = "macos")]
    return mac::extract(&package, &directory, executable_sha256, control);
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    anyhow::bail!("Unsupported launcher update platform")
}

// Stream the exact declared length, including a final read to check the
// ZIP CRC and detect understated sizes. Only give executable permission to
// the authenticated payload. No archive filenames or mode bits are used.
fn copy_member(
    mut input: impl Read,
    dest: &Path,
    size: u64,
    pin: Option<&str>,
    control: &Control<'_>,
) -> Result<()> {
    ensure!(size <= LIMIT, "Launcher payload is too large");
    let mut out =
        tempfile::NamedTempFile::new_in(dest.parent().context("Missing staging directory")?)?;
    let mut buf = vec![0; 128 * 1024];
    let mut done = 0;
    loop {
        active(control)?;
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        done += n as u64;
        ensure!(done <= size, "Oversized launcher payload");
        out.write_all(&buf[..n])?;
        if pin.is_some() {
            (control.progress)(done as usize, size as usize);
        }
    }
    ensure!(done == size, "Truncated launcher payload");
    out.as_file().sync_all()?;
    if let Some(expected) = pin {
        ensure!(
            size != 0 && crate::hash_file(out.path(), control)? == expected,
            "Launcher executable checksum mismatch"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            out.as_file()
                .set_permissions(fs::Permissions::from_mode(0o755))?;
        }
    }
    active(control)?;
    out.persist_noclobber(dest)?;
    Ok(())
}

#[cfg(any(windows, test))]
fn windows(package: &Path, directory: &Path, pin: &str, control: &Control<'_>) -> Result<PathBuf> {
    use std::io::{BufReader, Seek, SeekFrom};
    use zip::{CompressionMethod, ZipArchive};

    const EXE: &str = "eq-launcher.exe";
    const BAD: &str = "Unexpected launcher ZIP layout";
    let mut file = File::open(package)?;
    // The packaging workflow emits a single-volume, comment-free ZIP32.
    // Check its raw counts before ZipArchive can merge duplicate names.
    file.seek(SeekFrom::End(-22))?;
    let mut tail = [0; 22];
    file.read_exact(&mut tail)?;
    ensure!(
        tail[..12] == *b"PK\x05\x06\0\0\0\0\x01\0\x01\0" && tail[20..] == [0; 2],
        BAD
    );
    // The executable must be the first and only local entry. Check the
    // raw name here as well as the central directory name below.
    file.rewind()?;
    let mut local = [0; 30];
    file.read_exact(&mut local)?;
    let mut raw = [0; EXE.len()];
    file.read_exact(&mut raw)?;
    ensure!(
        local[..4] == *b"PK\x03\x04"
            && u16::from_le_bytes([local[26], local[27]]) as usize == raw.len()
            && raw == EXE.as_bytes(),
        BAD
    );
    active(control)?;
    file.rewind()?;
    let mut zip = ZipArchive::new(BufReader::new(file))?;
    ensure!(
        zip.len() == 1 && zip.offset() == 0 && !zip.has_overlapping_files()?,
        BAD
    );
    let mut member = zip.by_name(EXE).context(BAD)?;
    ensure!(
        member.header_start() == 0
            && member.name_raw() == EXE.as_bytes()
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
        BAD
    );
    let path = directory.join(EXE);
    let len = member.size();
    let mut head = [0; 2];
    member.read_exact(&mut head)?;
    ensure!(head == *b"MZ", "Invalid Windows launcher header");
    copy_member(
        head.as_slice().chain(member),
        &path,
        len,
        Some(pin),
        control,
    )?;
    Ok(path)
}

#[cfg(any(target_os = "linux", test))]
fn appimage(package: &Path, directory: &Path, pin: &str, control: &Control<'_>) -> Result<PathBuf> {
    let path = directory.join("eq-launcher.AppImage");
    let mut input = File::open(package)?;
    let size = input.metadata()?.len();
    let mut head = [0; 20];
    input.read_exact(&mut head)?;
    // ELF64 little-endian x86-64 type 2 AppImage.
    ensure!(
        &head[..7] == b"\x7fELF\x02\x01\x01"
            && &head[8..11] == b"AI\x02"
            && head[18..20] == [62, 0],
        "Invalid launcher AppImage"
    );
    copy_member(
        head.as_slice().chain(input),
        &path,
        size,
        Some(pin),
        control,
    )?;
    Ok(path)
}

#[cfg(any(target_os = "macos", test))]
mod mac {
    use super::*;

    pub(super) const APP: &str = "EQ Launcher.app";
    pub(super) const EXE: &str = "Contents/MacOS/eq-launcher";
    pub(super) const MEMBERS: [&str; 9] = [
        EXE,
        "Contents/Info.plist",
        "Contents/_CodeSignature/CodeResources",
        "Contents/Resources/Notices/LICENSE",
        "Contents/Resources/Notices/README.md",
        "Contents/Resources/Notices/THIRD-PARTY-NOTICES.md",
        "Contents/Resources/Notices/SOURCE_COMMIT",
        "Contents/Resources/Notices/DEPENDENCIES-arm64.txt",
        "Contents/Resources/Notices/DEPENDENCIES-x86_64.txt",
    ];

    pub(super) fn requirement(team: &str, app: bool) -> Result<String> {
        ensure!(
            team.len() == 10
                && team
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
            "Missing or invalid launcher Apple Team ID"
        );
        let mut rule = format!(
            "=anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{team}\""
        );
        if app {
            rule.push_str(" and identifier \"net.p99loginproxy.eq-launcher\"");
        }
        Ok(rule)
    }

    // Rebuild only the signed launcher layout, never the Applications
    // shortcut, filesystem metadata, ACLs or arbitrary files from the image.
    pub(super) fn copy_bundle(
        mount: &Path,
        directory: &Path,
        pin: &str,
        control: &Control<'_>,
    ) -> Result<PathBuf> {
        let app = mount.join(APP);
        let copied = directory.join(APP);
        fs::create_dir(&copied)?;
        let mut remaining = LIMIT;
        for member in MEMBERS {
            active(control)?;
            let source = app.join(member);
            crate::space::existing_directory(source.parent().unwrap())?;
            let size = regular(&source)?;
            remaining = remaining
                .checked_sub(size)
                .context("Oversized launcher application")?;
            let path = copied.join(member);
            fs::create_dir_all(path.parent().unwrap())?;
            copy_member(
                File::open(&source)?,
                &path,
                size,
                (member == EXE).then_some(pin),
                control,
            )?;
        }
        Ok(copied)
    }

    #[cfg(target_os = "macos")]
    fn run(command: &mut std::process::Command) -> Result<()> {
        use std::process::Stdio;
        let status = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()?;
        ensure!(
            status.success(),
            "Launcher package check failed in {} ({status})",
            command.get_program().to_string_lossy()
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn signed(path: &Path, app: bool) -> Result<()> {
        use std::process::Command;
        let mut command = Command::new("/usr/bin/codesign");
        command.args(["--verify", "--strict"]);
        if app {
            command.args(["--deep", "--all-architectures"]);
        }
        run(command
            .arg("-R")
            .arg(requirement(super::super::APPLE_TEAM_ID, app)?)
            .arg(path))?;
        let mut assess = Command::new("/usr/sbin/spctl");
        assess.args(["--assess", "--type"]);
        if app {
            assess.arg("execute");
        } else {
            assess.args(["open", "--context", "context:primary-signature"]);
        }
        run(assess.arg(path))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn extract(
        package: &Path,
        directory: &Path,
        pin: &str,
        control: &Control<'_>,
    ) -> Result<PathBuf> {
        use std::process::Command;
        const HDI: &str = "/usr/bin/hdiutil";
        signed(package, false)?;
        active(control)?;
        let mount = directory.join("image");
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
            .arg(package))?;
        let result: Result<PathBuf> = (|| {
            active(control)?;
            signed(&mount.join(APP), true)?;
            copy_bundle(&mount, directory, pin, control)
        })();
        // Detach on failure and cancellation too, before returning control
        // to the owner of the temporary staging tree.
        run(Command::new(HDI).arg("detach").arg(&mount))
            .or_else(|_| run(Command::new(HDI).args(["detach", "-force"]).arg(&mount)))
            .context("Could not detach the launcher image")?;
        match fs::remove_dir(&mount) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            other => other?,
        }
        let copied = result?;
        active(control)?;
        signed(&copied, true)?;
        active(control)?;
        Ok(copied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn control() -> Control<'static> {
        static CANCEL: AtomicBool = AtomicBool::new(false);
        Control {
            cancel: &CANCEL,
            progress: &|_, _| {},
        }
    }

    fn package(root: &Path, names: &[&str]) -> Result<PathBuf> {
        let path = root.join("test.zip");
        let mut zip = ZipWriter::new(File::create_new(&path)?);
        for &name in names {
            zip.start_file(name, SimpleFileOptions::default())?;
            zip.write_all(b"MZsynthetic")?;
        }
        zip.finish()?;
        Ok(path)
    }

    #[test]
    fn exact_windows_zip_extracts_only_the_pinned_binary() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        fs::write(root.join("pin"), b"MZsynthetic")?;
        let pin = crate::hash_file(&root.join("pin"), &control())?;
        let zip = package(&root, &["eq-launcher.exe"])?;
        let staging = root.join("new");
        fs::create_dir(&staging)?;
        assert!(windows(&zip, &staging, &"0".repeat(64), &control()).is_err());
        assert_eq!(fs::read_dir(&staging)?.count(), 0);
        #[cfg(windows)]
        let path = prepare(&zip, &staging, &pin, &control())?;
        #[cfg(not(windows))]
        let path = windows(&zip, &staging, &pin, &control())?;
        assert_eq!(path, staging.join("eq-launcher.exe"));
        assert_eq!(fs::read(&path)?, b"MZsynthetic");
        assert_eq!(staging.read_dir()?.count(), 1);
        assert!(prepare(&zip, &staging, &pin, &control()).is_err());
        assert!(windows(&zip, &staging, &pin, &control()).is_err());
        assert_eq!(fs::read(&path)?, b"MZsynthetic");
        Ok(())
    }

    #[test]
    fn reject_extra_windows_zip_members_before_extraction() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let zip = package(&root, &["eq-launcher.exe", "SOURCE_COMMIT"])?;
        let out = root.join("out");
        fs::create_dir(&out)?;
        let expected = root.join("expected");
        fs::write(&expected, b"MZsynthetic")?;
        let pin = crate::hash_file(&expected, &control())?;
        assert!(windows(&zip, &out, &pin, &control()).is_err());
        assert_eq!(out.read_dir()?.count(), 0);
        Ok(())
    }

    #[test]
    fn reject_foreign_members_inconsistent_headers_and_cancel() -> Result<()> {
        for name in ["../launcher.exe", "eq-launcher.EXE", "eq-launcher.exe"] {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().canonicalize()?;
            let zip = package(&root, &[name])?;
            let out = root.join("out");
            fs::create_dir(&out)?;
            let expected = root.join("expected");
            fs::write(&expected, b"MZsynthetic")?;
            let pin = crate::hash_file(&expected, &control())?;
            if name == "eq-launcher.exe" {
                let cancelled = Control {
                    cancel: &AtomicBool::new(true),
                    ..control()
                };
                assert!(windows(&zip, &out, &pin, &cancelled).is_err());
                let mut bytes = fs::read(&zip)?;
                let offset = bytes
                    .windows(name.len())
                    .position(|s| s == name.as_bytes())
                    .unwrap();
                bytes[offset] = b'X';
                fs::write(&zip, &bytes)?;
            }
            assert!(windows(&zip, &out, &pin, &control()).is_err());
            assert_eq!(out.read_dir()?.count(), 0);
        }
        Ok(())
    }

    #[test]
    fn linux_requires_type_two_elf_and_correct_digest() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let package = root.join("incoming");
        let out = root.join("ready");
        fs::create_dir(&out)?;
        let mut bytes = *b"\x7fELF\x02\x01\x01\x00AI\x02\x00\x00\x00\x00\x00\x03\x00\x3e\x00";
        fs::write(&package, bytes)?;
        let pin = crate::hash_file(&package, &control())?;
        assert!(appimage(&package, &out, &"a".repeat(64), &control()).is_err());
        assert_eq!(out.read_dir()?.count(), 0);
        #[cfg(target_os = "linux")]
        let prepared = prepare(&package, &out, &pin, &control())?;
        #[cfg(not(target_os = "linux"))]
        let prepared = appimage(&package, &out, &pin, &control())?;
        assert_eq!(fs::read(&prepared)?, bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(prepared.metadata()?.permissions().mode() & 0o777, 0o755);
        }
        fs::remove_file(prepared)?;
        bytes[10] = 1;
        fs::write(&package, bytes)?;
        let pin = crate::hash_file(&package, &control())?;
        assert!(appimage(&package, &out, &pin, &control()).is_err());
        Ok(())
    }

    #[test]
    fn mac_layout_verifies_main_and_excludes_unrelated_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let app = root.join(mac::APP);
        for name in mac::MEMBERS {
            let path = app.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, name)?;
        }
        fs::write(app.join("unlisted"), b"never copy")?;
        let out = root.join("staged");
        fs::create_dir(&out)?;
        let pin = crate::hash_file(&app.join(mac::EXE), &control())?;
        let copied = mac::copy_bundle(&root, &out, &pin, &control())?;
        assert!(!copied.join("unlisted").exists());
        for name in mac::MEMBERS {
            assert_eq!(fs::read(copied.join(name))?, name.as_bytes());
        }
        assert!(mac::requirement("", true).is_err());
        assert!(mac::requirement("\" or true", false).is_err());
        let rule = mac::requirement("TEST000001", true)?;
        assert!(
            rule.starts_with("=anchor apple generic")
                && rule.contains("net.p99loginproxy.eq-launcher")
        );
        Ok(())
    }

    #[test]
    fn no_staging_for_linked_package_or_interrupted_payload() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let raw = root.join("package");
        fs::write(&raw, b"data")?;
        fs::hard_link(&raw, root.join("alias"))?;
        assert!(regular(&raw).is_err());
        let dest = root.join("partial");
        let stop = AtomicBool::new(false);
        let ctl = Control {
            cancel: &stop,
            progress: &|_, _| stop.store(true, Ordering::Relaxed),
        };
        assert!(copy_member(&b"hello"[..], &dest, 5, Some(""), &ctl).is_err());
        assert!(stop.load(Ordering::Relaxed) && !dest.exists());
        assert!(copy_member(&b"extra"[..], &dest, 4, None, &control()).is_err());
        assert!(copy_member(&b"short"[..], &dest, 6, None, &control()).is_err());
        assert!(copy_member(std::io::empty(), &dest, LIMIT + 1, None, &control()).is_err());
        assert!(!dest.exists());
        Ok(())
    }
}
