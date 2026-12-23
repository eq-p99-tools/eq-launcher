//! Restricted P99 patch ZIPs. No archive permissions, links or programs are
//! applied or executed. Content hashes identify bytes, not their publisher.
use crate::{Control, manifest::validate_path};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering,
};
use zip::ZipArchive;

pub(super) const MAX_FILES: usize = 5_000;
const MAX_ZIP: usize = 64 << 20;
const MAX_FILE: u64 = 32 << 20;
pub(super) const MAX_TOTAL: u64 = 256 << 20;
const BAD: &str = "Unsupported or inconsistent P99 ZIP layout";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Item {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

// The install and update space estimates reserve 128 allocations for
// directories, staging, backups and the lock. Count implicit parents too.
const MAX_DIRECTORIES: usize = 32;

fn permitted(path: &str) -> bool {
    // The signed ZIP digest determines the release contents. Restrict the
    // few non-asset payloads to their intended destinations.
    if matches!(
        path,
        "dsetup.dll"
            | "Launch Titanium.bat"
            | "eqhost.txt"
            | "uifiles/default/AboutSIDL.doc"
            | "uifiles/velious/desktop.ini"
    ) {
        return true;
    }
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    let Some((stem, ext)) = file.split_once('.') else {
        return false;
    };
    if stem.is_empty()
        || ext.contains('.')
        || crate::scan::local_setting(path)
        || crate::scan::local_setting(file)
        || matches!(
            stem.to_ascii_lowercase().as_str(),
            "account"
                | "accounts"
                | "config"
                | "credential"
                | "credentials"
                | "password"
                | "passwords"
                | "setting"
                | "settings"
                | "desktop"
        )
    {
        return false;
    }
    match ext.to_ascii_lowercase().as_str() {
        "cur" | "edd" | "fxo" => true,
        "ini" => dir.starts_with("Resources/") || dir.starts_with("uifiles/"),
        _ => !crate::repair::protected(path) && !crate::repair::protected(file),
    }
}

fn take<'a>(bytes: &mut &'a [u8], count: usize) -> Result<&'a [u8]> {
    let (prefix, rest) = bytes.split_at_checked(count).context(BAD)?;
    *bytes = rest;
    Ok(prefix)
}

// Offsets below are into already length-checked fixed headers.
fn word(b: &[u8], i: usize) -> usize {
    u16::from_le_bytes([b[i], b[i + 1]]) as usize
}
fn dword(b: &[u8], i: usize) -> usize {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize
}

fn extras(mut fields: &[u8]) -> Result<()> {
    // V62 carries Unix UID/GID and extended timestamps. Reject alternate
    // Unicode paths, ZIP64, link fields, and all unrecognized metadata.
    ensure!(fields.len() <= 64, BAD);
    while !fields.is_empty() {
        let header = take(&mut fields, 4)?;
        let data = take(&mut fields, word(header, 2))?;
        ensure!(
            matches!(
                (word(header, 0), data.len()),
                (0x7875, 11) | (0x5455, 5 | 9 | 13)
            ),
            BAD
        );
    }
    Ok(())
}

// Check the index structure before ZipArchive can merge duplicate
// names. Support ordinary contiguous ZIP32 and signed data descriptors (V62).
fn layout(bytes: &[u8]) -> Result<Vec<&str>> {
    ensure!(
        (22..=MAX_ZIP).contains(&bytes.len()),
        "P99 ZIP is truncated or exceeds 64 MiB"
    );
    let (body, end) = bytes.split_at(bytes.len() - 22);
    let count = word(end, 10);
    let start = dword(end, 16);
    ensure!(
        end[..8] == *b"PK\x05\x06\0\0\0\0"
            && word(end, 8) == count
            && count <= MAX_FILES + MAX_DIRECTORIES
            && word(end, 20) == 0
            && start.checked_add(dword(end, 12)) == Some(body.len())
            && !body
                .get(body.len().saturating_sub(20)..)
                .is_some_and(|tail| tail.starts_with(b"PK\x06\x07")),
        BAD
    );
    let (mut local, mut central) = body.split_at(start);
    let mut names = Vec::with_capacity(count);
    let mut seen = HashSet::new();
    let mut directories = HashMap::new();
    let mut files = 0;
    let mut total = 0;
    for _ in 0..count {
        let c = take(&mut central, 46)?;
        let flags = word(c, 8);
        let method = word(c, 10);
        let packed = dword(c, 20);
        let size = dword(c, 24) as u64;
        ensure!(
            c[..4] == *b"PK\x01\x02"
                && matches!(c[5], 0 | 3)
                && flags & !0x80e == 0
                && matches!(method, 0 | 8)
                && (method == 8 || (size == packed as u64 && flags & 6 == 0))
                && word(c, 28) <= 256
                && c[32..36] == [0; 4]
                && word(c, 38) & 0x400 == 0
                && dword(c, 42) == start - local.len(),
            BAD
        );
        let raw = take(&mut central, word(c, 28))?;
        let name = std::str::from_utf8(raw)?;
        let dir = name.ends_with('/');
        let path = name.strip_suffix('/').unwrap_or(name);
        validate_path(path)?;
        ensure!(
            seen.insert(name.to_ascii_lowercase()),
            "Duplicate P99 ZIP path"
        );
        // ZIPs can omit directory entries or declare them after children.
        // Reserve every prefix with a single spelling and type, regardless
        // of the host filesystem's case sensitivity.
        for (end, _) in name.match_indices('/') {
            let prefix = &name[..end];
            let key = prefix.to_ascii_lowercase();
            let part = key.rsplit('/').next().unwrap_or_default();
            ensure!(
                !seen.contains(&key)
                    && !part.starts_with('.')
                    && !matches!(part, "logs" | "screenshots" | "userdata" | "titanium.stock")
                    && key != "maps/player"
                    && *directories.entry(key).or_insert(prefix) == prefix
                    && directories.len() <= MAX_DIRECTORIES,
                "Unsafe or conflicting P99 ZIP directory"
            );
        }
        let kind = word(c, 40) & 0o170000;
        if dir {
            ensure!(
                matches!(kind, 0 | 0o040000) && method == 0 && packed == 0 && dword(c, 16) == 0,
                BAD
            );
        } else {
            ensure!(
                !directories.contains_key(&path.to_ascii_lowercase())
                    && permitted(path)
                    && matches!(kind, 0 | 0o100000)
                    && word(c, 38) & 0x10 == 0,
                "Unexpected P99 patch file {path:?}"
            );
            files += 1;
            total += size;
            ensure!(
                files <= MAX_FILES && (1..=MAX_FILE).contains(&size) && total <= MAX_TOTAL,
                "P99 ZIP exceeds file count or size limits, or contains an empty file"
            );
        }
        extras(take(&mut central, word(c, 30))?)?;
        let l = take(&mut local, 30)?;
        ensure!(
            l[..4] == *b"PK\x03\x04"
                && l[4..14] == c[6..16]
                && take(&mut local, word(l, 26))? == raw,
            BAD
        );
        extras(take(&mut local, word(l, 28))?)?;
        take(&mut local, packed)?;
        if flags & 8 != 0 {
            let descriptor = take(&mut local, 16)?;
            ensure!(
                l[14..26] == [0; 12]
                    && descriptor[..4] == *b"PK\x07\x08"
                    && descriptor[4..] == c[16..28],
                BAD
            );
        } else {
            ensure!(l[14..26] == c[16..28], BAD);
        }
        names.push(name);
    }
    ensure!(files > 0 && local.is_empty() && central.is_empty(), BAD);
    Ok(names)
}

fn check_dir(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && !meta.is_symlink(),
        "Unexpected P99 staging path"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Redirected P99 staging path"
        );
    }
    Ok(())
}

fn staging(dest: &Path) -> Result<PathBuf> {
    ensure!(
        !dest.as_os_str().is_empty() && !dest.components().any(|p| p == Component::ParentDir),
        BAD
    );
    let root = std::path::absolute(dest)?;
    for dir in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        check_dir(dir)?;
    }
    ensure!(
        fs::read_dir(&root)?.next().is_none(),
        "P99 staging folder must be empty"
    );
    Ok(root)
}

fn write_new(root: &Path, path: &str, data: &[u8]) -> Result<()> {
    check_dir(root)?;
    let mut dest = root.to_owned();
    let mut components = path.split('/').peekable();
    while let Some(part) = components.next() {
        dest.push(part);
        if components.peek().is_some() {
            match fs::create_dir(&dest) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => check_dir(&dest)?,
                Err(e) => return Err(e.into()),
            }
        }
    }
    File::create_new(dest)?.write_all(data)?;
    Ok(())
}

fn cancel(control: &Control<'_>) -> Result<()> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(())
}

fn visit(
    bytes: &[u8],
    control: &Control<'_>,
    mut accept: impl FnMut(&Item, &[u8]) -> Result<()>,
) -> Result<()> {
    cancel(control)?;
    let names = layout(bytes)?;
    let mut zip = ZipArchive::new(Cursor::new(bytes))?;
    ensure!(zip.offset() == 0 && zip.len() == names.len(), BAD);
    let mut buffer = Vec::new();
    for (index, name) in names.into_iter().enumerate() {
        cancel(control)?;
        let mut entry = zip.by_index(index)?;
        ensure!(
            entry.name_raw() == name.as_bytes() && !entry.encrypted() && !entry.is_symlink(),
            BAD
        );
        if name.ends_with('/') {
            continue;
        }
        let size = entry.size();
        ensure!(entry.is_file() && size <= MAX_FILE, BAD);
        // Never inflate beyond the declared member length. Force the CRC
        // reader through EOF even if the declared size is exactly satisfied.
        buffer.resize(size as usize, 0);
        let mut hash = Sha256::new();
        for chunk in buffer.chunks_mut(128 * 1024) {
            cancel(control)?;
            entry.read_exact(chunk)?;
            hash.update(&*chunk);
        }
        ensure!(
            entry.read(&mut [0])? == 0,
            "P99 member exceeds declared size"
        );
        use std::fmt::Write as _;
        let mut sha256 = String::with_capacity(64);
        for byte in hash.finalize() {
            write!(sha256, "{byte:02x}")?;
        }
        let item = Item {
            path: name.into(),
            size,
            sha256,
        };
        cancel(control)?;
        accept(&item, &buffer)?;
    }
    cancel(control)
}

pub(super) fn inspect(bytes: &[u8]) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    visit(
        bytes,
        &Control {
            cancel: &std::sync::atomic::AtomicBool::new(false),
            progress: &|_, _| {},
        },
        |item, _| {
            items.push(item.clone());
            Ok(())
        },
    )?;
    Ok(items)
}

/// Caller supplies a newly created private directory and discards the entire
/// staging tree on any error. No output path comes from the supplied inventory.
pub(super) fn extract(
    bytes: &[u8],
    dest: &Path,
    items: &[Item],
    control: &Control<'_>,
) -> Result<()> {
    cancel(control)?;
    let root = staging(dest)?;
    ensure!((1..=MAX_FILES).contains(&items.len()), BAD);
    let mut expected: HashMap<_, _> = items.iter().map(|i| (i.path.as_str(), i)).collect();
    ensure!(
        expected.len() == items.len(),
        "Duplicate P99 inventory entries"
    );
    visit(bytes, control, |item, data| {
        ensure!(
            expected.remove(item.path.as_str()) == Some(item),
            "P99 patch changed since inspection"
        );
        write_new(&root, &item.path, data)?;
        (control.progress)(items.len() - expected.len(), items.len());
        Ok(())
    })?;
    ensure!(expected.is_empty(), "Incomplete P99 patch");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    fn control() -> Control<'static> {
        static CANCEL: AtomicBool = AtomicBool::new(false);
        Control {
            cancel: &CANCEL,
            progress: &|_, _| {},
        }
    }

    fn fixture(names: &[&str]) -> Vec<u8> {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for &path in names {
            if path.ends_with('/') {
                w.add_directory(path, opts).unwrap();
            } else {
                w.start_file(path, opts).unwrap();
                w.write_all(b"abc").unwrap();
            }
        }
        w.finish().unwrap().into_inner()
    }

    fn central(bytes: &[u8]) -> usize {
        dword(bytes, bytes.len() - 6)
    }

    #[test]
    fn exact_inventory_and_create_new_only() -> Result<()> {
        let bytes = fixture(&[
            "eqhost.txt",
            "Resources/",
            "Resources/Sky/test.dds",
            "Launch Titanium.bat",
            "dsetup.dll",
        ]);
        let mut items = inspect(&bytes)?;
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].path, "eqhost.txt");
        assert_eq!(items[0].size, 3);
        assert_eq!(
            items[0].sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        items.reverse();
        let temp = tempfile::tempdir()?;
        let dest = temp.path().canonicalize()?;
        extract(&bytes, &dest, &items, &control())?;
        for item in &items {
            assert_eq!(fs::read(dest.join(&item.path))?, b"abc");
        }
        fs::write(dest.join("eqhost.txt"), b"custom")?;
        assert!(extract(&bytes, &dest, &items, &control()).is_err());
        assert_eq!(fs::read(dest.join("eqhost.txt"))?, b"custom");
        Ok(())
    }

    #[test]
    fn parse_v62_style_descriptor_and_unix_metadata() -> Result<()> {
        let original = fixture(&["eqhost.txt"]);
        let c = central(&original);
        let local_extra = 30 + word(&original, 26);
        let mut local = original[..c].to_vec();
        let mut directory = original[c..original.len() - 22].to_vec();
        let mut footer = original[original.len() - 22..].to_vec();
        let mut attrs = vec![
            0x75, 0x78, 11, 0, 1, 4, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0x55, 0x54, 5, 0, 1, 0, 0, 0, 0,
        ];
        directory[8] |= 8;
        directory[30] = 24;
        directory.extend_from_slice(&attrs);
        attrs[17] = 13;
        attrs[19] = 7;
        attrs.extend_from_slice(&[0; 8]);
        local[6] |= 8;
        local[14..26].fill(0);
        local[28] = 32;
        local.splice(local_extra..local_extra, attrs);
        local.extend_from_slice(b"PK\x07\x08");
        local.extend_from_slice(&directory[16..28]);
        footer[12..16].copy_from_slice(&(directory.len() as u32).to_le_bytes());
        footer[16..20].copy_from_slice(&(local.len() as u32).to_le_bytes());
        let mut zip = [local, directory, footer].concat();
        assert_eq!(inspect(&zip)?, inspect(&original)?);
        let c = central(&zip);
        zip[c - 1] ^= 1;
        assert!(inspect(&zip).is_err());
        Ok(())
    }

    #[test]
    fn new_asset_paths_and_explicit_or_implicit_parents() -> Result<()> {
        let bytes = fixture(&[
            "newzone.s3d",
            "newzone_EnvironmentEmitters.txt",
            "Effects/Night/cloud.DDS",
            "Effects/Night/",
            "uifiles/newskin/Pane.xml",
            "uifiles/newskin/defaults.ini",
        ]);
        let items = inspect(&bytes)?;
        assert_eq!(items.len(), 5);
        let temp = tempfile::tempdir()?;
        let dest = temp.path().canonicalize()?;
        extract(&bytes, &dest, &items, &control())?;
        for item in items {
            assert_eq!(fs::read(dest.join(item.path))?, b"abc");
        }
        Ok(())
    }

    #[test]
    fn reject_conflicting_parents_and_limit_implicit_directories() {
        for paths in [
            ["Resources/Sky/a.dds", "resources/Sky/b.dds"],
            ["Resources/Sky/a.dds", "Resources/sky/"],
            ["Resources/sky/", "Resources/Sky/b.dds"],
            ["world.s3d", "world.s3d/file.xml"],
            ["world.s3d/file.xml", "WORLD.s3d"],
            ["world.s3d/", "world.s3d"],
        ] {
            assert!(inspect(&fixture(&paths)).is_err(), "{paths:?}");
        }
        let paths: Vec<_> = (0..=MAX_DIRECTORIES)
            .map(|i| format!("folder{i}/item.xml"))
            .collect();
        let names: Vec<_> = paths.iter().map(String::as_str).collect();
        assert!(inspect(&fixture(&names[..MAX_DIRECTORIES])).is_ok());
        assert!(inspect(&fixture(&names)).is_err());
    }

    #[test]
    fn reject_personal_files_aliases_and_executables() {
        for path in [
            "eqgame.exe",
            "DSETUP.dll",
            "uifiles/default/dsetup.dll",
            "Launch Titanium.cmd",
            "eqclient.ini",
            "log.ini",
            "local_accounts.csv",
            "proxyconfig.ini",
            "eqhost.txt.bak",
            "uifiles/velious/account.ini",
            "uifiles/default/unsafe.doc",
            "Resources/Sky/evil.ps1",
            "Resources/Sky/evil.exe.dds",
            "Resources/Sky/CON.dds",
            "uifiles/other/desktop.ini",
            "Resources/Sky/eqclient.ini",
            "Resources/Sky/UI_Player_Server.ini",
            "Resources/Sky/accounts.xml",
            "eqlog_Player_Server.txt",
            "login-servers.txt",
            "maps/player/labels.txt",
            "screenshots/private.bmp",
            "Logs/test.txt",
            "Titanium.stock/gear.s3d",
            ".hidden/file.txt",
            "uifiles/custom/Launch Titanium.bat",
            "Resources/Sky/../eqhost.txt",
            "../eqhost.txt",
            "/eqhost.txt",
            ".eq-launcher-graphics/original/test.dds",
            "uifiles/default/.git/bad.xml",
            "Resources/Sky/a.dds:bad",
            r"Resources\Sky\a.dds",
        ] {
            assert!(inspect(&fixture(&[path])).is_err(), "{path}");
        }
        assert!(inspect(&fixture(&["Resources/Sky/a.dds", "Resources/Sky/A.dds"])).is_err());
        let mut duplicate = fixture(&["Resources/Sky/a.dds", "Resources/Sky/b.dds"]);
        for i in 0..duplicate.len() - 5 {
            if &duplicate[i..i + 5] == b"b.dds" {
                duplicate[i] = b'a';
            }
        }
        assert!(inspect(&duplicate).is_err());
    }

    #[test]
    fn reject_malformed_headers_huge_entries_bad_crc_and_unexpected_expansion() {
        let zip = fixture(&["eqhost.txt"]);
        let c = central(&zip);
        for offset in [0, 30, c + 8, c + 10, c + 42, zip.len() - 12, zip.len() - 1] {
            let mut bad = zip.clone();
            bad[offset] ^= 1;
            assert!(inspect(&bad).is_err(), "offset {offset}");
        }
        let mut link = zip.clone();
        link[c + 40..c + 42].copy_from_slice(&0o120777u16.to_le_bytes());
        assert!(inspect(&link).is_err());
        for size in [0, 2, 4, u32::MAX] {
            let mut bad = zip.clone();
            for offset in [22, c + 24] {
                bad[offset..offset + 4].copy_from_slice(&size.to_le_bytes());
            }
            assert!(inspect(&bad).is_err());
        }
        let mut corrupt = zip.clone();
        corrupt[14] ^= 1;
        corrupt[c + 16] ^= 1;
        assert!(inspect(&corrupt).is_err());
        for n in 0..zip.len() {
            assert!(inspect(&zip[..n]).is_err());
        }
    }

    #[test]
    fn enforce_aggregate_budget_before_inflation() {
        let paths: Vec<_> = (0..9)
            .map(|i| format!("Resources/Sky/test{i}.dds"))
            .collect();
        let mut bytes = fixture(&paths.iter().map(String::as_str).collect::<Vec<_>>());
        let mut c = central(&bytes);
        for i in 0..paths.len() {
            let local = dword(&bytes, c + 42);
            for offset in [local + 22, c + 24] {
                bytes[offset..offset + 4].copy_from_slice(&(MAX_FILE as u32).to_le_bytes());
            }
            c += 46 + word(&bytes, c + 28);
            assert_eq!(layout(&bytes).is_ok(), i < 7);
        }
    }

    #[test]
    fn tampered_reviews_and_cancellation_cannot_publish_a_file() -> Result<()> {
        let bytes = fixture(&["eqhost.txt"]);
        let items = inspect(&bytes)?;
        let temp = tempfile::tempdir()?;
        let dest = temp.path().canonicalize()?;
        let mut bad = items.clone();
        bad[0].sha256.clear();
        assert!(extract(&bytes, &dest, &bad, &control()).is_err());
        let mut bad = items.clone();
        bad[0].size += 1;
        assert!(extract(&bytes, &dest, &bad, &control()).is_err());
        let mut bad = items.clone();
        bad[0].path = "../outside.txt".into();
        assert!(extract(&bytes, &dest, &bad, &control()).is_err());
        let stop = AtomicBool::new(true);
        let stopped = Control {
            cancel: &stop,
            ..control()
        };
        assert!(extract(&bytes, &dest, &items, &stopped).is_err());
        assert_eq!(fs::read_dir(&dest)?.count(), 0);
        Ok(())
    }

    #[test]
    fn never_replace_a_file_appearing_during_extraction() -> Result<()> {
        let bytes = fixture(&["eqhost.txt", "dsetup.dll"]);
        let items = inspect(&bytes)?;
        let temp = tempfile::tempdir()?;
        let dest = temp.path().canonicalize()?;
        let late = dest.join("dsetup.dll");
        let progress = |done, _| {
            if done == 1 {
                fs::write(&late, b"mine").unwrap()
            }
        };
        let ctl = Control {
            progress: &progress,
            ..control()
        };
        assert!(extract(&bytes, &dest, &items, &ctl).is_err());
        assert_eq!(fs::read(late)?, b"mine");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reject_redirected_destinations() -> Result<()> {
        let bytes = fixture(&["eqhost.txt"]);
        let temp = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let link = temp.path().join("redirect");
        std::os::unix::fs::symlink(outside.path(), &link)?;
        assert!(extract(&bytes, &link, &inspect(&bytes)?, &control()).is_err());
        assert_eq!(fs::read_dir(outside.path())?.count(), 0);
        Ok(())
    }
}
