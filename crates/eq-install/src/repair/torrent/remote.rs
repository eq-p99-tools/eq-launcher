//! Authenticate repair metadata before reading a layer's inventory or contacting
//! peers. The release directory and catalog pin come from trusted configuration,
//! never from a torrent, a redirect or a neighboring checksum file.
//!
//! Call on a blocking worker. Progress counts verified metadata documents.
//! Cancellation is checked between bounded blocking requests and reads.
mod cache;

use super::{
    Root,
    catalog::{Catalog, Layer},
    check_cancel, linked,
};
use crate::{Control, Entry, titanium::fetch::Pace, transfers::Settings};
use anyhow::{Context, Result, ensure};
use reqwest::{
    StatusCode, Url,
    blocking::Client,
    header::{self, HeaderMap},
    redirect,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt::{self, Write},
    fs::{self, File},
    io::Read,
    path::PathBuf,
    time::Duration,
};

const MAX_DOCUMENT: usize = 16 << 20;
const MAX_SELECTED: usize = 64 << 20;

type Bundle = &'static [(&'static str, &'static [u8])];

#[derive(Clone)]
pub enum Source {
    /// HTTPS release directory. A trailing slash is optional.
    Https(String),
    /// Trusted local release directory. Keep it free of concurrent edits.
    Local(PathBuf),
    /// Embedded `catalog.json` and `<id>.torrent` files keyed by exact filename.
    Bundled(Bundle),
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Https(_) => f.write_str("Https(..)"),
            Self::Local(_) => f.write_str("Local(..)"),
            Self::Bundled(files) => f.debug_tuple("Bundled").field(&files.len()).finish(),
        }
    }
}

impl Source {
    fn network_rate(&self, settings: Settings) -> Option<u64> {
        match self {
            Self::Https(_) => settings.bytes_per_second(),
            Self::Bundled(_) | Self::Local(_) => None,
        }
    }

    /// Fetch a signed data release with one shared rate limiter. Only the
    /// verifier receives the unauthenticated bytes, never the transfer engine.
    pub(crate) fn signed_data(
        &self,
        settings: Settings,
        control: &Control<'_>,
        previous: Option<[&[u8]; 4]>,
    ) -> Result<[Vec<u8>; 4]> {
        let mut reader = Reader::open(self, settings, control)?;
        let mut files: [Vec<u8>; 4] = Default::default();
        report(control, 0, 4)?;
        files[0] = reader.read("index.json", crate::trust::MAX_INDEX_BYTES, control)?;
        report(control, 1, 4)?;
        files[1] = reader.read("index.sig", 64, control)?;
        report(control, 2, 4)?;
        let reuse = if let Some([index, signature, manifest, catalog]) = previous {
            if files[0] == index && files[1] == signature {
                files[2] = manifest.to_vec();
                files[3] = catalog.to_vec();
                report(control, 4, 4)?;
                return Ok(files);
            }
            crate::trust::data_reuse_hints(&files[0], manifest, catalog)
        } else {
            [None; 2]
        };
        for (i, name) in ["manifest.json", "catalog.json"].into_iter().enumerate() {
            files[i + 2] = match reuse[i] {
                Some(bytes) => bytes.to_vec(),
                None => reader.read(name, MAX_DOCUMENT, control)?,
            };
            report(control, i + 3, 4)?;
        }
        Ok(files)
    }

    /// Return the exact pinned bytes. Parse these bytes with [super::catalog::parse]
    /// or pass them to the transfer engine's release authenticator.
    pub fn catalog(&self, pin: &str, settings: Settings, control: &Control<'_>) -> Result<Vec<u8>> {
        ensure!(
            pin.len() == 64
                && pin
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "Expected a lowercase SHA-256 catalog pin"
        );
        let mut reader = Reader::open(self, settings, control)?;
        report(control, 0, 1)?;
        let data = reader.read("catalog.json", MAX_DOCUMENT, control)?;
        let mut actual = String::with_capacity(64);
        for byte in Sha256::digest(&data) {
            write!(actual, "{byte:02x}")?;
        }
        ensure!(actual == pin, "Catalog SHA-256 mismatch");
        report(control, 1, 1)?;
        Ok(data)
    }

    /// Read one layer from an authenticated catalog. This checks the published
    /// torrent SHA-256. The engine still validates torrent format and membership.
    pub fn metainfo(
        &self,
        layer: &Layer,
        settings: Settings,
        control: &Control<'_>,
    ) -> Result<Vec<u8>> {
        let mut reader = Reader::open(self, settings, control)?;
        report(control, 0, 1)?;
        let bytes = reader.layer(layer, MAX_DOCUMENT, control)?;
        report(control, 1, 1)?;
        Ok(bytes)
    }

    /// Warm only HTTPS descriptors from an authenticated catalog. No engine,
    /// tracker, peer, or game file is involved. A failure leaves earlier
    /// verified descriptors usable and must not block the foreground job.
    pub fn prefetch(
        &self,
        catalog: &Catalog,
        settings: Settings,
        control: &Control<'_>,
    ) -> Result<()> {
        if !matches!(self, Self::Https(_)) {
            return Ok(());
        }
        let mut reader = Reader::open(self, settings, control)?;
        let groups = catalog.group(catalog.available())?;
        let mut remaining = MAX_SELECTED;
        report(control, 0, groups.len())?;
        for (i, group) in groups.iter().enumerate() {
            remaining -= reader.layer(group.layer, remaining, control)?.len();
            report(control, i + 1, groups.len())?;
        }
        Ok(())
    }

    /// Supply an authenticated catalog and the approved plan's additions.
    /// The result is keyed by layer ID. No partial result survives failure.
    pub fn selected(
        &self,
        catalog: &Catalog,
        additions: &[Entry],
        settings: Settings,
        control: &Control<'_>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        check_cancel(control)?;
        let groups = catalog.group(additions)?;
        let mut reader = Reader::open(self, settings, control)?;
        let mut remaining = MAX_SELECTED;
        let mut torrents = BTreeMap::new();
        let total = groups.len();
        if total > 0 {
            report(control, 0, total)?;
        }
        for group in groups {
            let data = reader.layer(group.layer, remaining, control)?;
            remaining -= data.len();
            torrents.insert(group.layer.id().to_owned(), data);
            report(control, torrents.len(), total)?;
        }
        Ok(torrents)
    }
}

fn report(control: &Control<'_>, completed: usize, total: usize) -> Result<()> {
    (control.progress)(completed, total);
    check_cancel(control)
}

enum Base {
    Https(Url, Client),
    Local(Root),
    Bundled(Bundle),
}

struct Reader {
    base: Base,
    pace: Pace,
}

impl Reader {
    fn open(source: &Source, settings: Settings, control: &Control<'_>) -> Result<Self> {
        check_cancel(control)?;
        settings.validate()?;
        let base = match source {
            Source::Bundled(files) => Base::Bundled(files),
            Source::Local(path) => Base::Local(Root::open(path)?),
            Source::Https(address) => {
                let url = directory_url(address)?;
                #[allow(deprecated, reason = "Use the launcher's existing TLS provider")]
                let _ = rustls::crypto::ring::default_provider().install_default();
                let client = Client::builder()
                    .https_only(true)
                    .no_proxy()
                    .referer(false)
                    .no_gzip()
                    .no_deflate()
                    .no_brotli()
                    .no_zstd()
                    .redirect(redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(10))
                    .timeout(Duration::from_secs(25))
                    .build()?;
                Base::Https(url, client)
            }
        };
        Ok(Self {
            base,
            pace: Pace::new(source.network_rate(settings))?,
        })
    }

    fn layer(&mut self, layer: &Layer, remaining: usize, control: &Control<'_>) -> Result<Vec<u8>> {
        ensure!(remaining > 0, "Selected torrent metadata exceeds 64 MiB");
        let cap = remaining.min(MAX_DOCUMENT);
        if matches!(self.base, Base::Https(..))
            && let Ok(config) = crate::config_dir()
        {
            return cache::get(&config, layer, cap, control, || {
                self.read(layer.torrent(), cap, control)
            });
        }
        let bytes = self.read(layer.torrent(), cap, control)?;
        layer.verify(&bytes)?;
        Ok(bytes)
    }

    // The only names are fixed metadata files and validated single-component names
    // from catalog::Layer. No layer path is interpreted as an arbitrary URL.
    fn read(&mut self, name: &str, cap: usize, control: &Control<'_>) -> Result<Vec<u8>> {
        check_cancel(control)?;
        match &self.base {
            Base::Bundled(files) => {
                let mut matches = files.iter().filter(|(key, _)| *key == name);
                let (_, data) = matches
                    .next()
                    .with_context(|| format!("Missing bundled metadata: {name}"))?;
                ensure!(
                    matches.next().is_none(),
                    "Duplicate bundled metadata: {name}"
                );
                body(*data, Some(data.len()), cap, &mut self.pace, control)
            }
            Base::Local(root) => {
                root.check()?;
                let path = root.path.join(name);
                let meta = fs::symlink_metadata(&path)
                    .with_context(|| format!("Missing release metadata: {name}"))?;
                ensure!(
                    meta.is_file() && !linked(&meta),
                    "Expected unlinked metadata file: {name}"
                );
                let length = usize::try_from(meta.len())?;
                body(
                    File::open(path)?,
                    Some(length),
                    cap,
                    &mut self.pace,
                    control,
                )
            }
            Base::Https(base, client) => {
                let mut url = base.clone();
                url.path_segments_mut()
                    .map_err(|_| anyhow::anyhow!("Invalid metadata directory"))?
                    .pop_if_empty()
                    .push(name);
                let response = client
                    .get(url)
                    .header(header::ACCEPT_ENCODING, "identity")
                    .send()
                    .map_err(|err| err.without_url())?;
                let length = response_length(response.status(), response.headers())?;
                body(response, length, cap, &mut self.pace, control)
            }
        }
    }
}

fn directory_url(address: &str) -> Result<Url> {
    ensure!(
        address.starts_with("https://") && !address.starts_with("https:///"),
        "Expected an HTTPS metadata directory"
    );
    let url = Url::parse(address)?;
    ensure!(
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none()
            && !address.contains(['\\', '@'])
            && !address.chars().any(char::is_whitespace),
        "Expected an HTTPS metadata directory without credentials, query or fragment"
    );
    Ok(url)
}

fn response_length(status: StatusCode, headers: &HeaderMap) -> Result<Option<usize>> {
    ensure!(
        status == StatusCode::OK,
        "Repair metadata request returned HTTP {status}"
    );
    ensure!(
        !headers.contains_key(header::CONTENT_RANGE)
            && headers
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .all(|v| v == "identity"),
        "Unexpected repair metadata encoding or range"
    );
    let mut values = headers.get_all(header::CONTENT_LENGTH).iter();
    let size = values
        .next()
        .map(|v| -> Result<usize> { Ok(v.to_str()?.parse()?) })
        .transpose()?;
    ensure!(values.next().is_none(), "Ambiguous repair metadata length");
    Ok(size)
}

fn body(
    mut input: impl Read,
    declared: Option<usize>,
    cap: usize,
    pace: &mut Pace,
    control: &Control<'_>,
) -> Result<Vec<u8>> {
    let limit = declared.unwrap_or(cap);
    ensure!(limit > 0 && limit <= cap, "Invalid repair metadata size");
    let mut bytes = Vec::with_capacity(declared.unwrap_or_default());
    let mut buf = [0; 64 * 1024];
    loop {
        let max = buf.len().min(limit - bytes.len() + 1);
        let n = pace.limit(control, max, std::thread::sleep)?;
        let size = input
            .read(&mut buf[..n])
            .context("Reading repair metadata")?;
        check_cancel(control)?;
        if size == 0 {
            break;
        }
        pace.charge(size, control)?;
        ensure!(size <= limit - bytes.len(), "Oversized repair metadata");
        bytes.extend_from_slice(&buf[..size]);
    }
    ensure!(
        !bytes.is_empty() && declared.is_none_or(|len| bytes.len() == len),
        "Incomplete repair metadata"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repair::torrent::catalog;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn fixtures() -> Result<(tempfile::TempDir, Source, String)> {
        let dir = tempfile::tempdir()?;
        let source = Source::Local(dir.path().to_owned());
        let catalog = serde_json::to_vec(&json!({"schema":1,"layers":[
            {"id":"base","version":"1","torrent":"base.torrent",
                "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                "infohash":"1".repeat(40),
                "files":[{"component":"base","path":"base.dat","size":3,"kind":"required","sha256":"a".repeat(64)}]},
            {"id":"extra","version":"2","torrent":"extra.torrent",
                "sha256":"2".repeat(64),"infohash":"3".repeat(40),
                "files":[{"component":"extra","path":"extra.dat","size":4,"kind":"required","sha256":"b".repeat(64)}]}
        ]}))?;
        let path = dir.path().join("catalog.json");
        fs::write(&path, catalog)?;
        fs::write(dir.path().join("base.torrent"), b"abc")?;
        let pin = crate::hash_file(
            &path,
            &Control {
                cancel: &AtomicBool::new(false),
                progress: &|_, _| {},
            },
        )?;
        Ok((dir, source, pin))
    }

    #[test]
    fn descriptor_cache_reuses_only_current_pins_and_respects_remaining_budget() -> Result<()> {
        let (dir, source, pin) = fixtures()?;
        let root = dir.path().canonicalize()?;
        let ctl = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let doc = source.catalog(&pin, Settings::default(), &ctl)?;
        let catalog = catalog::parse(&doc)?;
        let layer = catalog.group(catalog.available())?[0].layer;
        let cached = root.join("torrent-cache/base.torrent");
        // The fixture lacks extra.torrent. Neither local nor bundled sources
        // should try to resolve it during a background warm.
        source.prefetch(&catalog, Settings::default(), &ctl)?;
        Source::Bundled(&[]).prefetch(&catalog, Settings::default(), &ctl)?;
        let never = || -> Result<Vec<u8>> { panic!("unexpected metadata request") };
        let fetch = || Ok(b"abc".to_vec());
        assert_eq!(cache::get(&root, layer, 3, &ctl, fetch)?, b"abc");
        assert_eq!(fs::read(&cached)?, b"abc");
        assert_eq!(cache::get(&root, layer, 3, &ctl, never)?, b"abc");
        assert!(cache::get(&root, layer, 2, &ctl, never).is_err());

        fs::write(&cached, b"bad")?;
        assert!(cache::get(&root, layer, 3, &ctl, || Ok(b"bad".to_vec())).is_err());
        assert_eq!(cache::get(&root, layer, 3, &ctl, fetch)?, b"abc");
        assert_eq!(fs::read(&cached)?, b"abc");
        let mut next: serde_json::Value = serde_json::from_slice(&doc)?;
        next["layers"][0]["sha256"] = json!(crate::trust::sha256(b"new"));
        let next = catalog::parse(&serde_json::to_vec(&next)?)?;
        let replacement = next.group(next.available())?[0].layer;
        assert_eq!(
            cache::get(&root, replacement, 3, &ctl, || Ok(b"new".to_vec()))?,
            b"new"
        );
        assert_eq!(fs::read(&cached)?, b"new");
        ctl.cancel.store(true, Ordering::Relaxed);
        assert!(cache::get(&root, replacement, 3, &ctl, never).is_err());
        Ok(())
    }

    #[test]
    fn overlapping_requests_share_the_verified_descriptor() -> Result<()> {
        use std::sync::{Barrier, atomic::AtomicUsize};
        let (dir, source, pin) = fixtures()?;
        let root = dir.path().canonicalize()?;
        let stop = AtomicBool::new(false);
        let control = || Control {
            cancel: &stop,
            progress: &|_, _| {},
        };
        let catalog = catalog::parse(&source.catalog(&pin, Settings::default(), &control())?)?;
        let layer = catalog.group(catalog.available())?[0].layer;
        let start = Barrier::new(2);
        let calls = AtomicUsize::new(0);
        let request = || {
            start.wait();
            cache::get(&root, layer, 3, &control(), || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(b"abc".to_vec())
            })
        };
        std::thread::scope(|scope| -> Result<()> {
            let warm = scope.spawn(request);
            let foreground = request();
            assert_eq!(warm.join().unwrap()?, b"abc");
            assert_eq!(foreground?, b"abc");
            Ok(())
        })?;
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn unsafe_or_full_descriptor_cache_does_not_block_verified_metadata() -> Result<()> {
        let (dir, source, pin) = fixtures()?;
        let root = dir.path().canonicalize()?;
        let ctl = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let catalog = catalog::parse(&source.catalog(&pin, Settings::default(), &ctl)?)?;
        let layer = catalog.group(catalog.available())?[0].layer;
        let cache = root.join("torrent-cache");
        let cached = cache.join("base.torrent");
        let get = || cache::get(&root, layer, 3, &ctl, || Ok(b"abc".to_vec()));
        fs::create_dir(&cache)?;
        fs::hard_link(root.join("base.torrent"), &cached)?;
        assert!(cache::get(&root, layer, 3, &ctl, || Ok(b"bad".to_vec())).is_err());
        assert_eq!(get()?, b"abc");
        fs::remove_file(&cached)?;
        File::create(cache.join("old.torrent"))?.set_len(MAX_SELECTED as u64)?;
        assert_eq!(get()?, b"abc");
        assert!(!cached.exists());
        Ok(())
    }

    #[test]
    fn local_metadata_does_not_spend_download_credit() {
        let settings = Settings {
            max_download_mb_per_sec: 60,
            ..Settings::default()
        };
        assert_eq!(Source::Bundled(&[]).network_rate(settings), None);
        assert_eq!(Source::Local("release".into()).network_rate(settings), None);
        let remote = Source::Https("https://example.invalid/release/".into());
        assert_eq!(remote.network_rate(settings), Some(60_000_000));
        assert_eq!(remote.network_rate(Settings::default()), None);
    }

    #[test]
    fn local_selection_verifies_only_approved_layers() -> Result<()> {
        let (dir, source, pin) = fixtures()?;
        let settings = Settings::default();
        let ctl = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        assert!(source.catalog(&"f".repeat(64), settings, &ctl).is_err());
        assert!(source.catalog(&format!("{pin} "), settings, &ctl).is_err());
        let bytes = source.catalog(&pin, settings, &ctl)?;
        assert_eq!(bytes, fs::read(dir.path().join("catalog.json"))?);
        let catalog = catalog::parse(&bytes)?;
        let first = &catalog.available()[..1];
        let layer = catalog.group(first)?[0].layer;
        assert_eq!(source.metainfo(layer, settings, &ctl)?, b"abc");
        let selected = source.selected(&catalog, first, settings, &ctl)?;
        assert_eq!(selected.len(), 1);
        assert_eq!(selected["base"], b"abc");
        assert!(
            source
                .selected(&catalog, catalog.available(), settings, &ctl)
                .is_err()
        );
        let mut changed = first.to_vec();
        changed[0].size += 1;
        assert!(source.selected(&catalog, &changed, settings, &ctl).is_err());
        fs::write(dir.path().join("base.torrent"), b"abd")?;
        assert!(source.metainfo(layer, settings, &ctl).is_err());
        assert!(source.selected(&catalog, first, settings, &ctl).is_err());
        Ok(())
    }

    #[test]
    fn bad_settings_cancellation_and_links_fail_closed() -> Result<()> {
        let (dir, source, pin) = fixtures()?;
        let settings = Settings::default();
        let stop = AtomicBool::new(false);
        let ctl = Control {
            cancel: &stop,
            progress: &|done, total| {
                assert_eq!(total, 1);
                if done == 1 {
                    stop.store(true, Ordering::Relaxed);
                }
            },
        };
        assert!(
            source
                .catalog(
                    &pin,
                    Settings {
                        max_torrent_connections: 0,
                        ..settings
                    },
                    &ctl
                )
                .is_err()
        );
        assert!(source.catalog(&pin, settings, &ctl).is_err());
        assert!(stop.load(Ordering::Relaxed));
        assert!(source.catalog(&pin, settings, &ctl).is_err());
        stop.store(false, Ordering::Relaxed);
        let ctl = Control {
            cancel: &stop,
            progress: &|_, _| {},
        };
        let link = dir.path().join("catalog.json");
        let target = dir.path().join("real.json");
        fs::rename(&link, &target)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link)?;
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(target, link).is_err() {
            return Ok(());
        }
        assert!(source.catalog(&pin, settings, &ctl).is_err());
        Ok(())
    }

    #[test]
    fn bundled_metadata_is_pinned_and_never_falls_back() -> Result<()> {
        const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let source = Source::Bundled(&[("catalog.json", b"abc"), ("base.torrent", b"abc")]);
        let settings = Settings::default();
        let ctl = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        assert_eq!(source.catalog(HASH, settings, &ctl)?, b"abc");
        assert!(source.catalog(&"f".repeat(64), settings, &ctl).is_err());
        let duplicate = Source::Bundled(&[("catalog.json", b"abc"), ("catalog.json", b"abc")]);
        assert!(duplicate.catalog(HASH, settings, &ctl).is_err());
        let (_dir, fixture, pin) = fixtures()?;
        let catalog = catalog::parse(&fixture.catalog(&pin, settings, &ctl)?)?;
        let found = source.selected(&catalog, &catalog.available()[..1], settings, &ctl)?;
        assert_eq!(found["base"], b"abc");
        assert!(
            source
                .selected(&catalog, catalog.available(), settings, &ctl)
                .is_err()
        );
        let corrupt = Source::Bundled(&[("base.torrent", b"abd")]);
        assert!(
            corrupt
                .selected(&catalog, &catalog.available()[..1], settings, &ctl)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn unchanged_index_and_signature_skip_both_large_downloads() -> Result<()> {
        let source = Source::Bundled(&[("index.json", b"index"), ("index.sig", b"sig")]);
        let ctl = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let load = |prev| source.signed_data(Settings::default(), &ctl, prev);
        let mut cache: [&[u8]; 4] = [b"index", b"sig", b"manifest", b"catalog"];
        assert!(load(None).is_err());
        assert_eq!(load(Some(cache))?, cache);
        for i in [0, 1] {
            let original = cache[i];
            cache[i] = b"changed";
            assert!(load(Some(cache)).is_err());
            cache[i] = original;
        }
        Ok(())
    }

    #[test]
    fn directory_and_response_policy_without_network() -> Result<()> {
        assert!(directory_url("https://example.invalid/release/v1").is_ok());
        for url in [
            "http://example.invalid/",
            "file:///tmp",
            "https://a:b@example.invalid/",
            "https://example.invalid/?token",
            "https://example.invalid/#fragment",
            "https://example.invalid\\path",
        ] {
            assert!(directory_url(url).is_err(), "{url}");
        }
        let mut headers = HeaderMap::new();
        for status in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PARTIAL_CONTENT,
        ] {
            assert!(response_length(status, &headers).is_err());
        }
        assert_eq!(response_length(StatusCode::OK, &headers)?, None);
        headers.insert(header::CONTENT_LENGTH, "10".parse()?);
        assert_eq!(response_length(StatusCode::OK, &headers)?, Some(10));
        headers.append(header::CONTENT_LENGTH, "11".parse()?);
        assert!(response_length(StatusCode::OK, &headers).is_err());
        headers.clear();
        headers.insert(header::CONTENT_RANGE, "bytes 0-3/4".parse()?);
        assert!(response_length(StatusCode::OK, &headers).is_err());
        headers.clear();
        headers.append(header::CONTENT_ENCODING, "identity".parse()?);
        headers.append(header::CONTENT_ENCODING, "gzip".parse()?);
        assert!(response_length(StatusCode::OK, &headers).is_err());
        Ok(())
    }

    #[test]
    fn bounded_reads_require_exact_declared_size_and_nonempty_bytes() -> Result<()> {
        let stop = AtomicBool::new(false);
        let ctl = Control {
            cancel: &stop,
            progress: &|_, _| {},
        };
        let read = |data: &[u8], length| body(data, length, 3, &mut Pace::new(None)?, &ctl);
        assert_eq!(read(b"abc", None)?, b"abc");
        assert_eq!(read(b"abc", Some(3))?, b"abc");
        assert!(read(b"", None).is_err());
        assert!(read(b"abc", Some(2)).is_err());
        assert!(read(b"ab", Some(3)).is_err());
        assert!(read(b"abcd", Some(4)).is_err());
        assert!(read(b"abcd", None).is_err());
        stop.store(true, Ordering::Relaxed);
        assert!(read(b"abc", Some(3)).is_err());
        Ok(())
    }
}
