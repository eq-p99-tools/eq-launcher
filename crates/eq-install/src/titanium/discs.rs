//! Extract only the game group from the qualified five-disc Titanium set.
//! The caller authenticates the ordered images and owns both private scratch
//! directories. No path here targets the user's live installation.
use crate::{Control, Entry, Kind, fingerprint, manifest::validate_path};
use anyhow::{Context, Result, ensure};
use cabriolet::installshield::{InstallShieldCabinet, InstallShieldFile, parse_header_file};
use iso9660::{DirectoryEntry, ISO9660, ISO9660Reader};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use super::{FILE_COUNT as FILES, GAME_BYTES as EXPANDED};
mod physical;

/// Read mounted CDs into the caller's empty private payload. The callback
/// selects one disc at a time and may recheck space against bytes written.
pub(super) fn extract_cds(
    payload: &Path,
    control: &Control<'_>,
    next: &mut physical::NextDisc<'_>,
) -> Result<Vec<Entry>> {
    physical::extract(payload, control, next)
}

const EMPTY_MD5: [u8; 16] = [
    0xd4, 0x1d, 0x8c, 0xd9, 0x8f, 0x00, 0xb2, 0x04, 0xe9, 0x80, 0x09, 0x98, 0xec, 0xf8, 0x42, 0x7e,
];
// Only these root files are copied. Never materialize arbitrary ISO paths.
const DISCS: &[&[(&str, u32)]] = &[
    &[
        ("data1.hdr", 507_434),
        ("data1.cab", 3_104_920),
        ("data2.cab", 687_126_528),
    ],
    &[("data3.cab", 732_160_000)],
    &[("data4.cab", 732_160_000)],
    &[("data5.cab", 732_160_000)],
    &[("data6.cab", 670_902_441)],
];

pub(super) fn cabinet_sizes() -> impl Iterator<Item = u64> {
    DISCS
        .iter()
        .flat_map(|files| files.iter().map(|&(_, size)| u64::from(size)))
}

struct Disc<'a, R> {
    src: R,
    len: u64,
    cancel: &'a AtomicBool,
}

impl<R: Read + Seek> ISO9660Reader for Disc<'_, R> {
    fn read_at(&mut self, buf: &mut [u8], lba: u64) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        // ISOFileReader ignores short read counts. Always fill the sector or fail.
        let offset = lba
            .checked_mul(2048)
            .filter(|&n| {
                buf.len() == 2048 && n.checked_add(2048).is_some_and(|end| end <= self.len)
            })
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "ISO sector out of bounds")
            })?;
        self.src.seek(SeekFrom::Start(offset))?;
        self.src.read_exact(buf)?;
        if lba == 16 && &buf[..7] == b"\x01CD001\x01" {
            // These discs encode the last hundredths digit as NUL. Adjust only
            // the in-memory creation/modification dates before parsing.
            for start in [813, 830] {
                if buf[start..start + 15].iter().all(u8::is_ascii_digit) && buf[start + 15] == 0 {
                    buf[start + 15] = b'0';
                }
            }
        }
        Ok(buf.len())
    }
}

fn stage(iso: &Path, expected: &[(&str, u32)], work: &Path, control: &Control<'_>) -> Result<()> {
    let src = File::open(iso)?;
    let len = src.metadata()?.len();
    let image = ISO9660::new(Disc {
        src,
        len,
        cancel: control.cancel,
    })?;
    let Some(DirectoryEntry::Directory(root)) = image.open("/")? else {
        anyhow::bail!("missing disc root")
    };
    let mut copied = 0;
    for (i, entry) in root.contents().enumerate() {
        ensure!(i < 4096, "unexpected disc root size");
        let DirectoryEntry::File(file) = entry? else {
            continue;
        };
        let Some(&(name, size)) = expected
            .iter()
            .find(|(name, _)| file.identifier.eq_ignore_ascii_case(name))
        else {
            continue;
        };
        ensure!(file.size() == size, "unexpected cabinet length for {name}");
        // create_new also fails on a duplicate ISO root entry.
        let mut out = File::create_new(work.join(name))?;
        ensure!(
            io::copy(&mut file.read(), &mut out)? == u64::from(size),
            "incomplete cabinet {name}"
        );
        out.sync_all()?;
        copied += 1;
    }
    ensure!(copied == expected.len(), "missing cabinet");
    Ok(())
}

fn check_links<'a>(
    file: &'a InstallShieldFile,
    by_id: &BTreeMap<usize, &'a InstallShieldFile>,
) -> Result<&'a InstallShieldFile> {
    let mut src = file;
    // Bound the recursive link traversal in cabriolet to the measured maximum.
    for _ in 0..12 {
        if !src.is_linked() {
            break;
        }
        src = by_id
            .get(&(src.link_previous as usize))
            .context("link leaves game group")?;
        ensure!(
            src.expanded_size == file.expanded_size
                && src.md5 == file.md5
                && src.is_compressed() == file.is_compressed(),
            "mismatched linked file"
        );
    }
    ensure!(!src.is_linked(), "invalid cabinet link chain");
    Ok(src)
}

fn game_files(cab: &InstallShieldCabinet) -> Result<BTreeMap<String, &InstallShieldFile>> {
    ensure!(
        cab.major_version == 7 && cab.raw_file_count == 4897 && cab.files.len() == 4887,
        "unsupported InstallShield directory"
    );
    let mut groups = cab.file_groups.iter().filter(|g| g.name == "EQ Files");
    let group = groups.next().context("missing EQ Files group")?;
    ensure!(
        groups.next().is_none() && group.first_file == 30 && group.last_file == 4896,
        "unexpected EQ Files group"
    );
    // Indices refer to raw descriptors, not offsets in the filtered files vector.
    let by_id = cab
        .files
        .iter()
        .filter(|f| group.includes(f.index))
        .map(|f| (f.index, f))
        .collect::<BTreeMap<_, _>>();
    ensure!(by_id.len() == FILES, "incomplete game group");
    let mut files = BTreeMap::new();
    let mut names = BTreeMap::new();
    let mut total = 0;
    for &f in by_id.values() {
        ensure!(
            (1..=6).contains(&f.volume)
                && f.expanded_size <= 45_506_212
                && f.compressed_size <= 45_520_529
                && f.md5 != [0; 16],
            "unexpected descriptor {}",
            f.index
        );
        check_links(f, &by_id)?;
        if f.expanded_size == 0 {
            ensure!(
                f.compressed_size == 0 && f.md5 == EMPTY_MD5,
                "bad empty file record"
            );
        }
        let path = f.name.replace('\\', "/");
        register(&mut names, &path)?;
        files.insert(path, f);
        total += f.expanded_size;
    }
    ensure!(total == EXPANDED, "unexpected expanded size");
    Ok(files)
}

// Validate the complete namespace before creating any payload files.
fn register(names: &mut BTreeMap<String, Option<String>>, path: &str) -> Result<()> {
    validate_path(path)?;
    for (i, _) in path.match_indices('/') {
        let dir = &path[..i];
        let previous = names
            .entry(dir.to_ascii_lowercase())
            .or_insert_with(|| Some(dir.to_owned()));
        ensure!(
            previous.as_deref() == Some(dir),
            "conflicting game directory"
        );
    }
    ensure!(
        names.insert(path.to_ascii_lowercase(), None).is_none(),
        "duplicate game path"
    );
    Ok(())
}

pub(crate) fn kind(path: &str) -> Kind {
    match path
        .split_once('/')
        .map(|(dir, _)| dir.to_ascii_lowercase())
        .as_deref()
    {
        Some("maps") => Kind::Map,
        Some("uifiles") => Kind::Skin,
        _ => Kind::Required,
    }
}

fn empty_root(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "reparse point in staging"
        );
    }
    ensure!(
        meta.is_dir() && fs::read_dir(dir)?.next().is_none(),
        "expected empty staging directory"
    );
    Ok(())
}

pub(super) fn extract(
    isos: &[PathBuf],
    work: &Path,
    payload: &Path,
    control: &Control<'_>,
    before_payload: impl FnOnce() -> Result<()>,
) -> Result<Vec<Entry>> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    ensure!(isos.len() == DISCS.len(), "expected five Titanium images");
    empty_root(work)?;
    empty_root(payload)?;
    ensure!(
        !same_file::is_same_file(work, payload)?,
        "separate staging directories required"
    );
    for (i, (image, expected)) in isos.iter().zip(DISCS).enumerate() {
        stage(image, expected, work, control)
            .with_context(|| format!("reading Titanium disc {}", i + 1))?;
    }
    let cab = parse_header_file(&work.join("data1.hdr"))?;
    let files = game_files(&cab)?;
    // Only the enclosing plan knows whether a server patch must also fit.
    before_payload()?;
    let mut entries = Vec::with_capacity(FILES);
    (control.progress)(0, FILES);
    for (path, file) in files {
        ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
        let target = payload.join(&path);
        let parent = target.parent().context("missing staging directory")?;
        fs::create_dir_all(parent)?;
        // cabriolet overwrites its output and buffers one record. Decode
        // serially into our own fresh temporary file. Each nonempty v7 record
        // is MD5-checked by cabriolet, including the target of a link chain.
        let temp = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
        if file.expanded_size != 0 {
            let size = cab
                .extract_file(file.index, &temp, None)
                .with_context(|| format!("extracting record {}", file.index))?;
            ensure!(size == file.expanded_size, "decoder length mismatch");
        }
        let actual = fingerprint(&temp, control)?;
        ensure!(actual.size == file.expanded_size, "staged length mismatch");
        temp.persist_noclobber(target)?;
        entries.push(Entry {
            kind: kind(&path),
            path,
            size: actual.size,
            sha256: actual.sha256,
            component: "titanium".to_owned(),
        });
        (control.progress)(entries.len(), FILES);
    }
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn sectors_must_be_complete_and_inside_the_image() {
        let cancel = AtomicBool::new(false);
        let mut disc = Disc {
            src: Cursor::new(vec![1; 4095]),
            len: 4096,
            cancel: &cancel,
        };
        let mut buf = [0; 2048];
        assert_eq!(disc.read_at(&mut buf, 0).unwrap(), 2048);
        assert_eq!(
            disc.read_at(&mut buf, 1).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        for lba in [2, u64::MAX / 2048, u64::MAX] {
            assert!(disc.read_at(&mut buf, lba).is_err());
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(disc.read_at(&mut buf, 0).is_err());
    }

    #[test]
    fn date_repair_only_affects_the_primary_descriptor_in_memory() {
        let mut image = vec![0; 17 * 2048];
        let descriptor = &mut image[16 * 2048..];
        descriptor[..7].copy_from_slice(b"\x01CD001\x01");
        descriptor[813..828].fill(b'1');
        descriptor[830..844].fill(b'2'); // one digit short
        let mut disc = Disc {
            len: image.len() as u64,
            src: Cursor::new(&image),
            cancel: &AtomicBool::new(false),
        };
        let mut buf = [0; 2048];
        disc.read_at(&mut buf, 16).unwrap();
        assert_eq!(buf[828], b'0');
        assert_eq!(buf[845], 0);
        assert_eq!(image[16 * 2048 + 828], 0);
    }

    #[test]
    fn refuse_path_aliases_and_directory_conflicts() {
        let mut names = BTreeMap::new();
        register(&mut names, "maps/a.txt").unwrap();
        register(&mut names, "maps/b.txt").unwrap();
        for path in [
            "../x",
            "/abs",
            "maps/aux.txt",
            "MAPS/b.txt",
            "maps",
            "maps/a.txt/c",
        ] {
            assert!(register(&mut names.clone(), path).is_err(), "{path}");
        }
        assert!(register(&mut names, "maps/A.TXT").is_err());
    }

    #[test]
    fn use_descriptor_ids_and_bound_link_chains() {
        use cabriolet::installshield::LINK_PREV;
        let base = InstallShieldFile {
            index: 31,
            name: "x".into(),
            filename: "x".into(),
            directory: String::new(),
            directory_index: 0,
            name_offset: 0,
            flags: 0,
            expanded_size: 1,
            compressed_size: 1,
            data_offset: 0,
            md5: [1; 16],
            volume: 2,
            link_previous: 0,
            link_next: 0,
            link_flags: 0,
        };
        let link = InstallShieldFile {
            index: 4000,
            link_previous: 31,
            link_flags: LINK_PREV,
            ..base.clone()
        };
        check_links(&link, &BTreeMap::from([(31, &base)])).unwrap();
        assert!(check_links(&link, &BTreeMap::new()).is_err());
        assert!(check_links(&link, &BTreeMap::from([(31, &link)])).is_err());
        let changed = InstallShieldFile {
            expanded_size: 2,
            ..base
        };
        assert!(check_links(&link, &BTreeMap::from([(31, &changed)])).is_err());
    }

    #[test]
    fn untouched_nonempty_staging_and_early_cancel() {
        let work = tempfile::tempdir().unwrap();
        let payload = tempfile::tempdir().unwrap();
        let marker = payload.path().join("existing");
        fs::write(&marker, b"existing").unwrap();
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|_, _| panic!("unexpected extraction"),
        };
        let discs = vec![PathBuf::new(); 5];
        let error = extract(
            &discs,
            work.path(),
            payload.path(),
            &control,
            || unreachable!(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("empty staging"));
        assert_eq!(fs::read(marker).unwrap(), b"existing");
        let error = extract(
            &discs,
            work.path(),
            work.path(),
            &control,
            || unreachable!(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("separate staging"));
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            extract(&[], work.path(), work.path(), &control, || unreachable!())
                .unwrap_err()
                .to_string(),
            "cancelled"
        );
    }
}

#[cfg(test)]
mod spanned;
