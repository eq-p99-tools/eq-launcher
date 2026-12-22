//! Authenticate one mounted CD at a time, then decode in physical order.
//! cabriolet's file API reopens cabinet paths per record and requires all
//! volumes at once. Here only validated bytes reach its header and MSZIP
//! decoders. No cabinet paths or drive handles survive a disc change.
use super::*;
use crate::{
    repair::Root,
    space,
    titanium::{CABINET_SHA256, active},
};
use cabriolet::{cab::mszip::decode_folder_limited, installshield::parse_header_data};
use sha2::{Digest, Sha256};
use std::io::Write;

#[cfg(test)]
mod tests;

pub(in crate::titanium) type NextDisc<'a> =
    dyn FnMut(usize, Option<&str>, u64) -> Result<PathBuf> + 'a;

const BLOCK: usize = 1024 * 1024;

fn hex(hash: &[u8]) -> String {
    use std::fmt::Write;
    hash.iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            write!(out, "{byte:02x}").unwrap();
            out
        })
}

// First pass checks the whole published SHA-256 and retains only a small
// digest table. Authenticate every block on the second pass too: even a
// writable directory standing in for a CD cannot swap in unverified bytes.
struct Cabinet {
    file: File,
    size: usize,
    hashes: Vec<[u8; 32]>,
    cached: Option<usize>,
    block: Vec<u8>,
}

impl Cabinet {
    fn open(path: &Path, size: usize, pin: &str, control: &Control<'_>) -> Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        ensure!(
            meta.is_file() && meta.len() == size as u64,
            "Missing cabinet or wrong size"
        );
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            ensure!(meta.file_attributes() & 0x400 == 0, "Redirected disc file");
            options.share_mode(1); // FILE_SHARE_READ
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::OFlags;
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
        }
        let mut file = options.open(path)?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.len() == size as u64,
            "Disc file changed"
        );
        let mut block = vec![0; BLOCK];
        let mut hashes = Vec::with_capacity(size.div_ceil(BLOCK));
        let mut digest = Sha256::new();
        for start in (0..size).step_by(BLOCK) {
            active(control)?;
            let part = &mut block[..BLOCK.min(size - start)];
            file.read_exact(part)?;
            digest.update(&*part);
            hashes.push(Sha256::digest(&*part).into());
            (control.progress)(start + part.len(), size);
        }
        active(control)?;
        ensure!(hex(&digest.finalize()) == pin, "Cabinet checksum mismatch");
        file.rewind()?;
        Ok(Self {
            file,
            size,
            hashes,
            cached: None,
            block,
        })
    }

    fn append(
        &mut self,
        buf: &mut Vec<u8>,
        offset: u64,
        count: u64,
        control: &Control<'_>,
    ) -> Result<()> {
        let mut pos = usize::try_from(offset)?;
        let end = pos
            .checked_add(usize::try_from(count)?)
            .filter(|&end| end <= self.size)
            .context("Cabinet range out of bounds")?;
        while pos < end {
            active(control)?;
            let index = pos / BLOCK;
            if self.cached != Some(index) {
                ensure!(
                    index == self.cached.map_or(0, |i| i + 1),
                    "Nonsequential cabinet record"
                );
                let n = BLOCK.min(self.size - index * BLOCK);
                self.file.read_exact(&mut self.block[..n])?;
                ensure!(
                    <[u8; 32]>::from(Sha256::digest(&self.block[..n])) == self.hashes[index],
                    "Disc changed during extraction"
                );
                self.cached = Some(index);
            }
            let start = pos % BLOCK;
            let n = (end - pos).min(BLOCK - start);
            buf.extend_from_slice(&self.block[start..start + n]);
            pos += n;
            (control.progress)(pos, self.size);
        }
        Ok(())
    }
}

fn media(
    root: &Path,
    expected: &[(&str, u32)],
    pins: &[&str],
    control: &Control<'_>,
) -> Result<Vec<Cabinet>> {
    let root = space::existing_directory(root)?;
    let mut paths = BTreeMap::new();
    for (i, entry) in fs::read_dir(root)?.enumerate() {
        active(control)?;
        ensure!(i < 4096, "Unexpected disc root size");
        let entry = entry?;
        for &(name, _) in expected {
            if entry.file_name().eq_ignore_ascii_case(name) {
                ensure!(
                    paths.insert(name, entry.path()).is_none(),
                    "Duplicate cabinet {name}"
                );
            }
        }
    }
    ensure!(pins.len() == expected.len(), "Missing cabinet pins");
    ensure!(
        paths.len() == expected.len(),
        "Required Titanium files are missing"
    );
    // Disc one has several cabinets. Count their first pass together, then
    // the second pass over the game cabinet, so progress never restarts.
    let total = expected.iter().map(|&(_, n)| n as usize).sum::<usize>();
    let mut verified = 0;
    let mut cabinets = Vec::with_capacity(expected.len());
    for (&(name, size), pin) in expected.iter().zip(pins) {
        let progress = Control {
            cancel: control.cancel,
            progress: &|done, _| (control.progress)(verified + done, total),
        };
        cabinets.push(
            Cabinet::open(&paths[name], size as usize, pin, &progress)
                .with_context(|| format!("Cannot verify {name}"))?,
        );
        verified += size as usize;
    }
    Ok(cabinets)
}

fn request(
    disc: usize,
    written: u64,
    next: &mut NextDisc<'_>,
    control: &Control<'_>,
    mut qualify: impl FnMut(&Path) -> Result<Vec<Cabinet>>,
) -> Result<Vec<Cabinet>> {
    let mut reason = None;
    loop {
        active(control)?;
        let path = next(disc, reason.as_deref(), written)?;
        active(control)?;
        match qualify(&path) {
            Ok(files) => return Ok(files),
            Err(error) => reason = Some(format!("{error:#}")),
        }
    }
}

// Resolve the whole link chain before scheduling. All names referring to
// a source are emitted with it, including links declared on later discs.
struct Record {
    file: InstallShieldFile,
    paths: Vec<String>,
}

fn records(files: BTreeMap<String, &InstallShieldFile>) -> Result<Vec<Record>> {
    let by_id = files.values().map(|&f| (f.index, f)).collect();
    let mut groups = BTreeMap::new();
    for (path, file) in files {
        let src = check_links(file, &by_id)?;
        ensure!(
            (2..=6).contains(&src.volume) && src.is_compressed() && !src.is_obfuscated(),
            "Unexpected CD compression or volume"
        );
        groups
            .entry((src.volume, src.data_offset, src.index))
            .or_insert_with(|| Record {
                file: src.clone(),
                paths: Vec::new(),
            })
            .paths
            .push(path);
    }
    Ok(groups.into_values().collect())
}

// Replace the InstallShield length prefixes in-place with MSZIP signatures.
// A prefix itself may straddle discs, so frame only after reassembly.
fn decode(file: &InstallShieldFile, stream: &mut [u8]) -> Result<Vec<u8>> {
    ensure!(
        stream.len() as u64 == file.compressed_size,
        "Incomplete compressed record"
    );
    let mut frames = Vec::new();
    let mut rest = stream;
    while !rest.is_empty() {
        if rest == [0, 0, 255, 255] {
            break;
        }
        let len =
            u16::from_le_bytes(rest.get(..2).context("Truncated frame")?.try_into()?) as usize;
        ensure!(len > 0 && len + 2 <= rest.len(), "Invalid frame size");
        let (frame, next) = rest.split_at_mut(len + 2);
        frame[..2].copy_from_slice(b"CK");
        frames.push(&*frame);
        rest = next;
    }
    let bytes = decode_folder_limited(&frames, usize::try_from(file.expanded_size)?)?;
    ensure!(
        bytes.len() as u64 == file.expanded_size && md5::compute(&bytes).0 == file.md5,
        "Record {} failed its length or MD5 check",
        file.index
    );
    Ok(bytes)
}

struct Output {
    root: Root,
    entries: Vec<Entry>,
    written: u64,
}

impl Output {
    fn emit(&mut self, record: Record, mut stream: Vec<u8>, control: &Control<'_>) -> Result<()> {
        active(control)?;
        let bytes = decode(&record.file, &mut stream)?;
        let sha256 = hex(&Sha256::digest(&bytes));
        for path in record.paths {
            active(control)?;
            let entry = Entry {
                kind: kind(&path),
                path,
                component: "titanium".into(),
                size: bytes.len() as u64,
                sha256: sha256.clone(),
            };
            self.root.check()?;
            ensure!(
                self.root.size(&entry, true)?.is_none(),
                "Staging path exists"
            );
            let mut out = File::create_new(self.root.path.join(&entry.path))?;
            for part in bytes.chunks(BLOCK) {
                active(control)?;
                out.write_all(part)?;
            }
            out.flush()?;
            self.written += entry.size;
            self.entries.push(entry);
        }
        Ok(())
    }
}

type Carry = (Record, Vec<u8>);

fn volume(
    mut cab: Cabinet,
    records: impl Iterator<Item = Record>,
    carry: Option<Carry>,
    out: &mut Output,
    control: &Control<'_>,
) -> Result<Option<Carry>> {
    // Fixed InstallShield v7 volume header: 20 common bytes, then 64 bytes
    // specifying the first/last split descriptors and their local ranges.
    let mut header = Vec::new();
    cab.append(&mut header, 0, 84, control)?;
    let v = &header[20..];
    let id = |p: usize| u32::from_le_bytes(v[p..p + 4].try_into().unwrap()) as usize;
    let field = |p: usize| u64::from_le_bytes(v[p..p + 8].try_into().unwrap());
    if let Some((record, mut stream)) = carry {
        ensure!(
            id(8) == record.file.index
                && field(32) > 0
                && (stream.len() as u64).checked_add(field(32))
                    == Some(record.file.compressed_size),
            "Invalid cabinet continuation"
        );
        cab.append(&mut stream, field(16), field(32), control)?;
        out.emit(record, stream, control)?;
    }
    let mut records = records.peekable();
    while let Some(record) = records.next() {
        let file = &record.file;
        let mut stream = Vec::new();
        if file.is_split() {
            ensure!(
                records.peek().is_none()
                    && id(12) == file.index
                    && field(40) == file.data_offset
                    && field(56) > 0
                    && field(56) < file.compressed_size,
                "Invalid split record"
            );
            cab.append(&mut stream, field(40), field(56), control)?;
            return Ok(Some((record, stream)));
        }
        cab.append(&mut stream, file.data_offset, file.compressed_size, control)?;
        out.emit(record, stream, control)?;
    }
    Ok(None)
}

pub(super) fn extract(
    payload: &Path,
    control: &Control<'_>,
    next: &mut NextDisc<'_>,
) -> Result<Vec<Entry>> {
    active(control)?;
    empty_root(payload)?;
    let mut out = Output {
        root: Root::open(payload)?,
        entries: Vec::with_capacity(FILES),
        written: 0,
    };
    let mut carry = None;
    let mut pending = Vec::new().into_iter().peekable();
    let mut pins = CABINET_SHA256.as_slice();
    for (i, expected) in DISCS.iter().enumerate() {
        let (current, rest) = pins.split_at(expected.len());
        pins = rest;
        let check_bytes = expected.iter().map(|&(_, n)| n as usize).sum::<usize>();
        let read_bytes = expected.last().context("Missing game cabinet")?.1 as usize;
        let total = check_bytes + read_bytes;
        let checking = Control {
            cancel: control.cancel,
            progress: &|done, _| (control.progress)(done, total),
        };
        let mut media = request(i + 1, out.written, next, control, |root| {
            media(root, expected, current, &checking)
        })?;
        let cabinet = media.pop().context("Missing game cabinet")?;
        if i == 0 {
            let mut bytes = Vec::new();
            let header = Control {
                cancel: control.cancel,
                progress: &|_, _| {},
            };
            media[0].append(&mut bytes, 0, expected[0].1.into(), &header)?;
            let header = parse_header_data(&bytes, None)?;
            pending = records(game_files(&header)?)?.into_iter().peekable();
        }
        let records =
            std::iter::from_fn(|| pending.next_if(|record| record.file.volume as usize == i + 2));
        let reading = Control {
            cancel: control.cancel,
            progress: &|done, _| (control.progress)(check_bytes + done, total),
        };
        carry = volume(cabinet, records, carry, &mut out, &reading)?;
        (control.progress)(total, total);
    }
    active(control)?;
    ensure!(
        carry.is_none()
            && pending.next().is_none()
            && out.entries.len() == FILES
            && out.written == EXPANDED,
        "Incomplete Titanium game group"
    );
    out.entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(out.entries)
}
