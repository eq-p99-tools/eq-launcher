//! Stage authenticated publisher ZIPs or individual pack files privately.
//! No archive-supplied name, mode, command or link is applied to disk.
mod cursor_cache;
mod layout;
#[cfg(test)]
mod tests;

pub use cursor_cache::{cache_cursor, cursor_cached, stage_cached_cursor};

use crate::{
    Control, Entry,
    manifest::{Archive, validate_path},
    repair::{Root, check_mounts, torrent},
    space::{self, Allocation},
    titanium::fetch::Pace,
    transfers::Settings,
};
use anyhow::{Context, Result, ensure};
use reqwest::{
    StatusCode,
    blocking::{Client, Response},
    dns::{Addrs, Name, Resolve, Resolving},
    header::{self, HeaderMap},
    redirect,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    io::{Read, Write},
    net::IpAddr,
    path::Path,
    sync::{Arc, OnceLock, atomic::Ordering},
    time::Duration,
};

fn active(control: &Control<'_>) -> Result<()> {
    ensure!(
        !control.cancel.load(Ordering::Relaxed),
        "Pack installation cancelled"
    );
    Ok(())
}

/// Only transport failures and unavailable publisher responses permit the
/// reviewed alternative. Never downgrade a bad signature, digest, ZIP or write.
#[derive(Debug)]
pub struct Unavailable;

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The publisher download is unavailable")
    }
}

fn headers(status: StatusCode, h: &HeaderMap, size: u64) -> Result<()> {
    if status != StatusCode::OK {
        return Err(anyhow::anyhow!("Publisher returned HTTP {status}").context(Unavailable));
    }
    if h.get_all(header::CONTENT_TYPE).iter().any(|v| {
        v.as_bytes()
            .get(..9)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"text/html"))
    }) {
        anyhow::bail!(Unavailable);
    }
    ensure!(
        !h.contains_key(header::CONTENT_RANGE)
            && h.get_all(header::CONTENT_ENCODING)
                .iter()
                .all(|v| v == "identity"),
        "Expected a complete publisher response"
    );
    for value in h.get_all(header::CONTENT_LENGTH) {
        ensure!(
            value.to_str()?.parse::<u64>()? == size,
            "Unexpected publisher file length"
        );
    }
    Ok(())
}

// A canonical public name can still resolve to a LAN address. Filter the
// addresses used by the connector itself so there is no second DNS lookup.
struct PublisherDns;

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_documentation()
                && !matches!(
                    v4.octets(),
                    [0 | 224..=255, ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18..=19, ..]
                )
        }
        IpAddr::V6(v6) => {
            // Global unicast, excluding transition tunnels and documentation.
            let [first, second, ..] = v6.segments();
            (0x2000..=0x3fff).contains(&first)
                && first != 0x2002
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

impl Resolve for PublisherDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| public_address(addr.ip()))
                .collect();
            if addresses.is_empty() {
                return Err("Publisher has no public address".into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

// Keep HTTPS connections pooled across all selected pack members. Timeouts
// remain per request because signed lengths and saved speed limits can differ.
pub(crate) fn client() -> Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    #[allow(deprecated, reason = "Use the existing TLS provider when configured")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = Client::builder()
        .https_only(true)
        .dns_resolver(Arc::new(PublisherDns))
        .no_proxy()
        .referer(false)
        .redirect(redirect::Policy::none())
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .no_zstd()
        .connect_timeout(Duration::from_secs(12))
        .build()?;
    Ok(CLIENT.get_or_init(|| client))
}

fn request(source: &str, size: u64, settings: Settings, control: &Control<'_>) -> Result<Response> {
    active(control)?;
    let response = client()?
        .get(source)
        .timeout(Duration::from_secs(
            120 + size / settings.bytes_per_second().unwrap_or(256 * 1024),
        ))
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
        .map_err(|e| e.without_url())
        .context(Unavailable)?;
    active(control)?;
    headers(response.status(), response.headers(), size)?;
    Ok(response)
}

fn valid_pin(pin: &str) -> bool {
    pin.len() == 64
        && pin
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn hex(digest: Sha256) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

// Read at most one extra byte to force EOF (including the ZIP CRC check).
// Don't publish partially verified files even inside the staging directory.
fn copy_verified(
    mut input: impl Read,
    out: &mut impl Write,
    size: u64,
    pin: &str,
    control: &Control<'_>,
    mut transfer: Option<(&mut Pace, &mut space::Plan)>,
) -> Result<()> {
    let mut buf = vec![0; 128 * 1024];
    let mut hash = Sha256::new();
    let mut done = 0u64;
    let mut checked = 0;
    let mut reported = 0;
    loop {
        active(control)?;
        let left = size - done;
        let mut n = left.saturating_add(1).min(buf.len() as u64) as usize;
        if let Some((pace, plan)) = &mut transfer {
            if done - checked >= 8 << 20 {
                plan.zip[0].present = done;
                space::check(plan)?;
                checked = done;
            }
            n = pace.limit(control, n, std::thread::sleep)?;
        }
        let read = input.read(&mut buf[..n]);
        let n = if transfer.is_some() {
            read.context(Unavailable)?
        } else {
            read?
        };
        active(control)?;
        if n == 0 {
            if transfer.is_some() && done < size {
                anyhow::bail!(Unavailable);
            }
            break;
        }
        if let Some((pace, _)) = &mut transfer {
            pace.charge(n, control)?;
        }
        ensure!(n as u64 <= left, "Pack data exceeds the expected length");
        out.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
        done += n as u64;
        if transfer.is_some() && done - reported >= 256 * 1024 {
            (control.progress)(done as usize, size as usize);
            reported = done;
        }
    }
    ensure!(
        done == size && hex(hash) == pin,
        "Pack size or SHA-256 mismatch"
    );
    out.flush()?;
    active(control)
}

fn selection<'a>(
    archive: &Archive,
    wanted: &'a [Entry],
    root: &Root,
    control: &Control<'_>,
) -> Result<(BTreeMap<String, &'a Entry>, space::Plan)> {
    ensure!(!wanted.is_empty(), "Empty pack selection");
    let allocation = |bytes| Allocation {
        directory: root.path.clone(),
        bytes,
        present: 0,
    };
    let mut plan = space::Plan {
        zip: vec![allocation(archive.size)],
        ..Default::default()
    };
    let mut names = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut selected = BTreeMap::new();
    let target = format!("{}/", archive.destination);
    for entry in wanted {
        active(control)?;
        validate_path(&entry.path)?;
        ensure!(
            archive.covers(entry)
                && names.insert(entry.path.to_ascii_lowercase())
                && valid_pin(&entry.sha256),
            "Invalid or duplicate pack selection"
        );
        let suffix = entry
            .path
            .strip_prefix(&target)
            .context("Selected file lies outside the pack")?;
        let name = if archive.strip_prefix.is_empty() {
            suffix.to_owned()
        } else {
            format!("{}/{suffix}", archive.strip_prefix)
        };
        check_mounts(root, entry)?;
        ensure!(
            root.size(entry, false)?.is_none(),
            "Pack staging path already exists"
        );
        selected.insert(name, entry);
        plan.scratch.push(allocation(entry.size));
        for (i, _) in entry.path.match_indices('/') {
            if dirs.insert(&entry.path[..i]) {
                plan.scratch.push(allocation(0));
            }
        }
    }
    Ok((selected, plan))
}

/// Call on a blocking worker after approval. Supply an authenticated manifest
/// and only the selected files assigned to this ZIP. The caller owns the
/// private stage returned by Plan::create_stage and must discard it on error.
pub fn stage(
    archive: &Archive,
    wanted: &[Entry],
    stage: &Path,
    settings: Settings,
    control: &Control<'_>,
) -> Result<()> {
    run(archive, wanted, stage, settings, control, || {
        request(&archive.url, archive.size, settings, control)
    })
}

/// Stage one approved raw pack file. The caller must authenticate the
/// URL/entry pair against the selected release and own the private stage.
/// Use [stage_cached_cursor] instead if no download was approved.
pub fn stage_file(
    source: &str,
    entry: &Entry,
    stage: &Path,
    settings: Settings,
    control: &Control<'_>,
) -> Result<()> {
    if crate::manifest::is_cursor(entry) {
        settings.validate()?;
        crate::manifest::validate_publisher_url(source)?;
        if cursor_cache::stage_if_cached(&crate::config_dir()?, entry, stage, control)? {
            return Ok(());
        }
    }
    run_file(source, entry, stage, settings, control, || {
        request(source, entry.size, settings, control)
    })
}

fn run_file<R: Read>(
    source: &str,
    entry: &Entry,
    stage: &Path,
    settings: Settings,
    control: &Control<'_>,
    open: impl FnOnce() -> Result<R>,
) -> Result<()> {
    active(control)?;
    settings.validate()?;
    crate::manifest::validate_publisher_url(source)?;
    stage_raw_file(entry, stage, settings, control, open)
}

fn stage_raw_file<R: Read>(
    entry: &Entry,
    stage: &Path,
    settings: Settings,
    control: &Control<'_>,
    open: impl FnOnce() -> Result<R>,
) -> Result<()> {
    active(control)?;
    validate_path(&entry.path)?;
    crate::packs::validate_pack_id(&entry.component)?;
    let prefix = format!("graphics/packs/{}/", entry.component);
    ensure!(
        entry.kind == crate::Kind::Skin
            && torrent::eligible(entry)
            && (crate::manifest::is_cursor(entry)
                || entry.path.strip_prefix(&prefix).is_some_and(|file| {
                    !file.starts_with('.')
                        && !file.contains('/')
                        && file.to_ascii_lowercase().ends_with(".s3d")
                }))
            && (1..=512 << 20).contains(&entry.size)
            && valid_pin(&entry.sha256),
        "Expected a pinned graphics or cursor file in the selected pack"
    );
    let root = Root::open(stage)?;
    let allocation = |bytes| Allocation {
        directory: root.path.clone(),
        bytes,
        present: 0,
    };
    let mut budget = space::Plan {
        // The shared transfer budget tracks incoming bytes in the ZIP slot.
        zip: vec![allocation(entry.size)],
        scratch: vec![allocation(0); 3],
        ..Default::default()
    };
    let total = usize::try_from(entry.size)?;
    (control.progress)(0, total);
    active(control)?;
    root.check()?;
    check_mounts(&root, entry)?;
    ensure!(
        root.size(entry, false)?.is_none(),
        "Pack staging path already exists"
    );
    space::check(&budget)?;
    let mut pace = Pace::new(settings.bytes_per_second())?;
    let mut temp = tempfile::NamedTempFile::new_in(&root.path)?;
    active(control)?;
    copy_verified(
        open()?,
        temp.as_file_mut(),
        entry.size,
        &entry.sha256,
        control,
        Some((&mut pace, &mut budget)),
    )?;
    temp.as_file().sync_all()?;
    (control.progress)(total, total);
    active(control)?;
    root.check()?;
    check_mounts(&root, entry)?;
    budget.zip.clear();
    space::check(&budget)?;
    // Check that the temporary name still refers to the verified regular file.
    let meta = temp.path().symlink_metadata()?;
    #[cfg(windows)]
    let links = {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Redirected graphics file"
        );
        winapi_util::file::information(temp.as_file())?.number_of_links()
    };
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&meta);
    #[cfg(any(windows, unix))]
    ensure!(links == 1, "Linked graphics file");
    ensure!(
        meta.is_file()
            && meta.len() == entry.size
            && same_file::Handle::from_file(temp.as_file().try_clone()?)?
                == same_file::Handle::from_path(temp.path())?,
        "Staged graphics file changed"
    );
    ensure!(
        root.size(entry, true)?.is_none(),
        "Pack staging path changed"
    );
    active(control)?;
    temp.persist_noclobber(root.path.join(&entry.path))?;
    Ok(())
}

fn run<R: Read>(
    archive: &Archive,
    wanted: &[Entry],
    stage: &Path,
    settings: Settings,
    control: &Control<'_>,
    open: impl FnOnce() -> Result<R>,
) -> Result<()> {
    active(control)?;
    archive.validate()?;
    settings.validate()?;
    let total = usize::try_from(archive.size)?;
    let root = Root::open(stage)?;
    let (selected, mut budget) = selection(archive, wanted, &root, control)?;
    space::check(&budget)?;
    (control.progress)(0, total);
    active(control)?;
    let mut zip = tempfile::NamedTempFile::new_in(&root.path)?;
    let body = open()?;
    let mut pace = Pace::new(settings.bytes_per_second())?;
    copy_verified(
        body,
        zip.as_file_mut(),
        archive.size,
        &archive.sha256,
        control,
        Some((&mut pace, &mut budget)),
    )?;
    (control.progress)(total, total);
    active(control)?;
    root.check()?;
    budget.zip.clear(); // The authenticated ZIP is now reflected in free space.
    space::check(&budget)?;
    let (mut reader, jobs) = layout::inspect(&mut zip, selected, control)?;
    let mut done = Vec::with_capacity(jobs.len());
    for (index, entry) in jobs {
        active(control)?;
        let member = reader.by_index(index)?;
        let mut temp = tempfile::NamedTempFile::new_in(&root.path)?;
        copy_verified(
            member,
            temp.as_file_mut(),
            entry.size,
            &entry.sha256,
            control,
            None,
        )
        .with_context(|| format!("Cannot verify {}", entry.path))?;
        done.push((entry, temp.into_temp_path()));
    }
    drop(reader);
    zip.close()?;
    active(control)?;
    for (entry, temp) in done {
        active(control)?;
        root.check()?;
        check_mounts(&root, entry)?;
        ensure!(
            root.size(entry, true)?.is_none(),
            "Pack staging path changed"
        );
        temp.persist_noclobber(root.path.join(&entry.path))?;
    }
    active(control)
}
