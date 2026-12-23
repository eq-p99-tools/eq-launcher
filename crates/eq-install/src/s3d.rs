//! PFS (S3D) texture overlays. The directory is CRC-sorted but the name
//! table follows physical file order. No member is extracted to disk.
use anyhow::{Context, Result, ensure};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use std::{collections::BTreeMap, io::Write};

const BLOCK: usize = 8192;
const MAX_FILES: usize = 65_536;
const MAX_TABLE: usize = 8 << 20;
const MAX_FILE: usize = 128 << 20;
const MAX_TOTAL: usize = 512 << 20;
const NAMES: u32 = 0x6158_0ac9;

fn take<'a>(input: &mut &'a [u8], size: usize) -> Result<&'a [u8]> {
    let (bytes, rest) = input.split_at_checked(size).context("Truncated S3D")?;
    *input = rest;
    Ok(bytes)
}

fn read(input: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(input, 4)?.try_into()?))
}

fn put(out: &mut Vec<u8>, value: usize) {
    // All offsets and lengths are bounded by MAX_TOTAL plus the directory.
    out.extend((value as u32).to_le_bytes());
}

// PFS includes the terminating NUL and uses the non-reflected CRC polynomial.
fn key(name: &str) -> u32 {
    let mut crc = 0;
    for byte in name.bytes().chain([0]) {
        crc ^= u32::from(byte.to_ascii_lowercase()) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

struct Member<'a> {
    packed: &'a [u8],
    size: usize,
}

impl Member<'_> {
    fn unpack(&self) -> Result<Vec<u8>> {
        let mut input = self.packed;
        let mut bytes = Vec::with_capacity(self.size);
        let mut decoder = Decompress::new(true);
        let mut buf = [0; BLOCK + 1];
        while bytes.len() < self.size {
            let packed = read(&mut input)? as usize;
            let n = read(&mut input)? as usize;
            ensure!(
                n > 0 && n <= BLOCK && n <= self.size - bytes.len(),
                "Invalid S3D block length"
            );
            decoder.reset(true);
            let status = decoder.decompress(
                take(&mut input, packed)?,
                &mut buf[..=n],
                FlushDecompress::Finish,
            )?;
            ensure!(
                status == Status::StreamEnd
                    && decoder.total_in() == packed as u64
                    && decoder.total_out() == n as u64,
                "Invalid S3D zlib block"
            );
            bytes.extend_from_slice(&buf[..n]);
        }
        ensure!(input.is_empty(), "Unexpected data after S3D member");
        Ok(bytes)
    }
}

struct Archive<'a> {
    members: Vec<(String, Member<'a>)>,
    table_key: u32,
    footer: &'a [u8],
}

impl<'a> Archive<'a> {
    fn parse(data: &'a [u8]) -> Result<Self> {
        ensure!(data.len() <= MAX_TOTAL, "S3D too large");
        let mut header = data;
        let offset = read(&mut header)? as usize;
        ensure!(
            take(&mut header, 8)? == b"PFS \0\0\x02\0" && offset >= 12,
            "Invalid S3D header"
        );
        let mut dir = data.get(offset..).context("Invalid S3D directory offset")?;
        let count = read(&mut dir)? as usize;
        ensure!((2..=MAX_FILES).contains(&count), "Invalid S3D file count");
        let mut entries = Vec::with_capacity(count);
        let mut total = 0;
        for _ in 0..count {
            let crc = read(&mut dir)?;
            let start = read(&mut dir)? as usize;
            let size = read(&mut dir)? as usize;
            ensure!(size <= MAX_FILE, "S3D member too large");
            total += size;
            ensure!(total <= MAX_TOTAL, "S3D expands too far");
            entries.push((start, crc, size));
        }
        ensure!(
            dir.is_empty() || (dir.len() == 9 && dir.starts_with(b"STEVE")),
            "Invalid S3D footer"
        );
        entries.sort_unstable();
        ensure!(entries[0].0 == 12, "Invalid first S3D member offset");
        let mut table = None;
        let mut files = Vec::with_capacity(count - 1);
        for (i, &(start, crc, size)) in entries.iter().enumerate() {
            let end = entries.get(i + 1).map_or(offset, |next| next.0);
            ensure!(
                end <= offset && start < end && size > 0,
                "Invalid S3D member range"
            );
            let file = Member {
                packed: &data[start..end],
                size,
            };
            if matches!(crc, NAMES | u32::MAX) {
                ensure!(
                    table.is_none() && size <= MAX_TABLE,
                    "Invalid S3D name table"
                );
                table = Some((crc, file.unpack()?));
            } else {
                files.push((crc, file));
            }
        }
        let (table_key, bytes) = table.context("Missing S3D name table")?;
        let mut names = &bytes[..];
        ensure!(
            read(&mut names)? as usize == files.len(),
            "Wrong S3D name count"
        );
        let mut keys = std::collections::BTreeSet::new();
        let mut members = Vec::with_capacity(files.len());
        for (crc, file) in files {
            let len = read(&mut names)? as usize;
            ensure!((2..=256).contains(&len), "Invalid S3D filename length");
            let name = take(&mut names, len)?
                .strip_suffix(&[0])
                .context("Unterminated S3D name")?;
            ensure!(
                name.is_ascii() && !name.contains(&0),
                "Invalid S3D filename"
            );
            let name = std::str::from_utf8(name)?;
            ensure!(
                key(name) == crc && keys.insert(crc),
                "Inconsistent S3D names"
            );
            members.push((name.to_owned(), file));
        }
        ensure!(names.is_empty(), "Unexpected S3D filename data");
        Ok(Self {
            members,
            table_key,
            footer: dir,
        })
    }
}

/// Compare all unpacked members, including non-texture assets, regardless of
/// compression, directory order, timestamp or filename capitalization.
pub fn same_contents(left: &[u8], right: &[u8]) -> Result<bool> {
    let left = Archive::parse(left)?;
    let right = Archive::parse(right)?;
    if left.members.len() != right.members.len() {
        return Ok(false);
    }
    let mut other: BTreeMap<_, _> = right
        .members
        .into_iter()
        .map(|(name, file)| (name.to_ascii_lowercase(), file))
        .collect();
    for (name, file) in left.members {
        let Some(rhs) = other.remove(&name.to_ascii_lowercase()) else {
            return Ok(false);
        };
        if file.size != rhs.size || file.unpack()? != rhs.unpack()? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn compress(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    for block in bytes.chunks(BLOCK) {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(6));
        encoder.write_all(block)?;
        let packed = encoder.finish()?;
        put(out, packed.len());
        put(out, block.len());
        out.extend(packed);
    }
    Ok(())
}

fn validate_texture(name: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        name.len() <= 255
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.- ".contains(&b))
            && (name.ends_with(".bmp") || name.ends_with(".dds")),
        "Expected a local S3D texture name"
    );
    // EQ often stores DDS data in members with a .bmp suffix.
    ensure!(
        bytes.len() <= MAX_FILE
            && ((bytes.starts_with(b"BM") && bytes.len() >= 54)
                || (bytes.starts_with(b"DDS ") && bytes.len() >= 128)),
        "Expected a BMP or DDS texture"
    );
    Ok(())
}

/// Build a new S3D from a verified base and a map of texture names to bytes.
/// Copy unrelated zlib streams verbatim. Output order follows the original
/// members, then newly added names in lowercase lexical order.
pub fn compose(base: &[u8], textures: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    let archive = Archive::parse(base)?;
    ensure!(textures.len() < MAX_FILES, "Too many S3D replacements");
    let mut pending = BTreeMap::new();
    for (name, bytes) in textures {
        let name = name.to_ascii_lowercase();
        validate_texture(&name, bytes)?;
        ensure!(
            pending.insert(name, bytes).is_none(),
            "Duplicate S3D texture"
        );
    }
    let mut out = base[..12].to_vec();
    let mut directory = BTreeMap::new();
    let mut names = vec![0; 4];
    let mut total = 0;
    enum Source<'a> {
        Original(Member<'a>),
        Texture(&'a [u8]),
    }
    let mut add = |name: &str, source: Source<'_>| -> Result<()> {
        let size = match &source {
            Source::Original(file) => file.size,
            Source::Texture(bytes) => bytes.len(),
        };
        let crc = key(name);
        ensure!(
            !matches!(crc, NAMES | u32::MAX) && directory.insert(crc, (out.len(), size)).is_none(),
            "Ambiguous S3D member key"
        );
        total += size;
        ensure!(
            total <= MAX_TOTAL && directory.len() < MAX_FILES,
            "Too many S3D assets"
        );
        put(&mut names, name.len() + 1);
        names.extend_from_slice(name.as_bytes());
        names.push(0);
        ensure!(names.len() <= MAX_TABLE, "S3D name table too large");
        match source {
            Source::Original(file) => out.extend_from_slice(file.packed),
            Source::Texture(bytes) => compress(&mut out, bytes)?,
        }
        Ok(())
    };
    for (name, file) in archive.members {
        if let Some(bytes) = pending.remove(&name.to_ascii_lowercase()) {
            add(&name, Source::Texture(bytes))?;
        } else {
            add(&name, Source::Original(file))?;
        }
    }
    for (name, bytes) in pending {
        add(&name, Source::Texture(bytes))?;
    }
    ensure!(total + names.len() <= MAX_TOTAL, "S3D expands too far");
    names[..4].copy_from_slice(&(directory.len() as u32).to_le_bytes());
    directory.insert(archive.table_key, (out.len(), names.len()));
    compress(&mut out, &names)?;
    let offset = out.len() as u32;
    out[..4].copy_from_slice(&offset.to_le_bytes());
    put(&mut out, directory.len());
    for (crc, (start, size)) in directory {
        out.extend(crc.to_le_bytes());
        put(&mut out, start);
        put(&mut out, size);
    }
    out.extend_from_slice(archive.footer);
    ensure!(out.len() <= MAX_TOTAL, "S3D too large");
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn fixture(table_key: u32, reverse: bool) -> Result<Vec<u8>> {
        let mut bytes = b"\0\0\0\0PFS \0\0\x02\0".to_vec();
        let mut entries = Vec::new();
        let mut names = Vec::new();
        put(&mut names, 2);
        let mut members = [("clk0401.bmp", &b"old"[..]), ("model.wld", &b"model"[..])];
        if reverse {
            members.reverse();
        }
        for (name, member) in members {
            entries.push((key(name), bytes.len(), member.len()));
            compress(&mut bytes, member)?;
            put(&mut names, name.len() + 1);
            names.extend_from_slice(name.as_bytes());
            names.push(0);
        }
        entries.push((table_key, bytes.len(), names.len()));
        compress(&mut bytes, &names)?;
        let offset = bytes.len() as u32;
        bytes[..4].copy_from_slice(&offset.to_le_bytes());
        entries.sort_unstable();
        put(&mut bytes, entries.len());
        for (crc, start, size) in entries {
            bytes.extend(crc.to_le_bytes());
            put(&mut bytes, start);
            put(&mut bytes, size);
        }
        if !reverse {
            bytes.extend_from_slice(b"STEVE\x01\x02\x03\x04");
        }
        Ok(bytes)
    }

    pub(crate) fn texture() -> Vec<u8> {
        let mut bytes = vec![5; BLOCK * 2 + 13];
        bytes[..4].copy_from_slice(b"DDS ");
        bytes
    }

    #[test]
    fn replace_and_add_preserves_other_members_and_footer() -> Result<()> {
        assert_eq!(key("clk0401.bmp"), 0x9deb_d064);
        let mut extra = vec![1; 128];
        extra[..2].copy_from_slice(b"BM");
        let edits = BTreeMap::from([
            ("CLK0401.bmp".into(), texture()),
            ("other.bmp".into(), extra.clone()),
        ]);
        let mut results = Vec::new();
        for (table_key, reverse) in [(NAMES, false), (u32::MAX, true)] {
            let stock = fixture(table_key, reverse)?;
            let original = Archive::parse(&stock)?;
            let output = compose(&stock, &edits)?;
            let parsed = Archive::parse(&output)?;
            assert_eq!(parsed.table_key, table_key);
            assert_eq!(parsed.footer, original.footer);
            let files: BTreeMap<_, _> = parsed.members.into_iter().collect();
            assert_eq!(files.len(), 3);
            assert_eq!(files["clk0401.bmp"].unpack()?, texture());
            assert_eq!(files["other.bmp"].unpack()?, extra);
            assert_eq!(files["model.wld"].unpack()?, b"model");
            assert_eq!(
                files["model.wld"].packed,
                original.members[usize::from(!reverse)].1.packed
            );
            assert!(!same_contents(&stock, &output)?);
            assert_eq!(compose(&output, &edits)?, output);
            results.push(output);
        }
        assert!(same_contents(&results[0], &results[1])?);
        let mut changed = edits;
        changed.get_mut("CLK0401.bmp").unwrap()[BLOCK] ^= 1;
        assert!(!same_contents(
            &results[0],
            &compose(&results[1], &changed)?
        )?);
        Ok(())
    }

    #[test]
    fn only_local_image_members_can_be_patched() -> Result<()> {
        let stock = fixture(NAMES, false)?;
        for name in [
            "model.wld",
            "../x.bmp",
            "x.bmp\0",
            "d/x.bmp",
            "x\\a.dds",
            "C:x.bmp",
        ] {
            assert!(compose(&stock, &BTreeMap::from([(name.into(), texture())])).is_err());
        }
        let duplicate = BTreeMap::from([("x.bmp".into(), texture()), ("X.BMP".into(), texture())]);
        assert!(compose(&stock, &duplicate).is_err());
        assert!(compose(&stock, &BTreeMap::from([("x.bmp".into(), vec![1; 256])])).is_err());
        Ok(())
    }

    #[test]
    fn malformed_tables_and_compressed_streams_fail_closed() -> Result<()> {
        let stock = fixture(NAMES, false)?;
        let dir = read(&mut &stock[..])? as usize;
        for field in [0, dir, dir + 8, dir + 12] {
            let mut corrupt = stock.clone();
            corrupt[field..field + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            assert!(compose(&corrupt, &BTreeMap::new()).is_err());
        }
        for len in 0..stock.len() - 9 {
            assert!(Archive::parse(&stock[..len]).is_err());
        }
        let mut corrupt = stock.clone();
        corrupt[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(same_contents(&corrupt, &stock).is_err());
        let mut corrupt = stock.clone();
        corrupt[20] ^= 1;
        assert!(same_contents(&corrupt, &stock).is_err());
        Ok(())
    }
}
