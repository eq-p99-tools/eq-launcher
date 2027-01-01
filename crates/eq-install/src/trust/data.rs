//! Signed data releases for production scans. Keep a Release alongside its
//! reviewed selection and recheck it before apply or seeding. Never reload
//! individual files from disk or use this channel to publish executables.
//!
//! Provision the HTTPS directory and the data-only key allowlist in a trusted
//! launcher build. Publish index.json, raw index.sig, manifest.json and
//! catalog.json together. During rotation ship both keys first, sign a higher
//! version with the replacement, then drop the old key. For revocation remove
//! the key immediately and raise MIN_VERSION above withdrawn releases. Neither
//! the network nor the cache may change these pins. The stable data cache is
//! independent of the MA Client channel, bundled demos and development sources.
use super::{
    Checkpoint, Index, MAX_ARTIFACT_BYTES, MAX_INDEX_BYTES, Pins, Policy, Purpose, TrustedKey,
};
use crate::{
    Control,
    lock::Lock,
    manifest,
    preferences::{self, Preference},
    repair::torrent::{catalog, remote::Source},
    space,
    transfers::{self, Settings},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fmt,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
mod tests;

const KEYS: &[TrustedKey<'static>] = &[TrustedKey {
    id: "data-2026-12",
    public_key: [
        0x5d, 0x75, 0x55, 0x3e, 0x7a, 0x69, 0x7d, 0xea, 0x26, 0x81, 0x8e, 0xab, 0x8b, 0x96, 0x28,
        0xf1, 0xee, 0x9c, 0x15, 0x3b, 0x70, 0x5d, 0xf6, 0x62, 0xa0, 0xad, 0xc6, 0x4f, 0xf5, 0x51,
        0x87, 0xf5,
    ],
}];
const DIRECTORY: Option<&str> =
    Some("https://raw.githubusercontent.com/eq-p99-tools/eq-launcher-data/main/stable/v2");
// The new channel starts with a separate rollback floor. Older builds
// read a different directory and cannot parse this manifest's new fields.
const MIN_VERSION: u64 = 10;
const CHANNEL: &str = "stable-v2";
const LIFETIME: u64 = 31 * 86400;
// Retain the existing slot on upgrade. Only signed metadata is kept.
const HISTORY: [&str; 4] = [
    "previous.json",
    "previous-2.json",
    "previous-3.json",
    "previous-4.json",
];

pub fn configured() -> bool {
    !KEYS.is_empty() && DIRECTORY.is_some()
}

// First-refresh fallback only. Torrents always use the configured release directory.
#[cfg(not(eq_data_bootstrap))]
const BOOTSTRAP: Option<Source> = None;

#[cfg(eq_data_bootstrap)]
const BOOTSTRAP: Option<Source> = Some(Source::Bundled(&[
    (
        "index.json",
        include_bytes!(concat!(env!("OUT_DIR"), "/index.json")),
    ),
    (
        "index.sig",
        include_bytes!(concat!(env!("OUT_DIR"), "/index.sig")),
    ),
    (
        "manifest.json",
        include_bytes!(concat!(env!("OUT_DIR"), "/manifest.json")),
    ),
    (
        "catalog.json",
        include_bytes!(concat!(env!("OUT_DIR"), "/catalog.json")),
    ),
]));

fn clock() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn active(control: &Control<'_>) -> Result<()> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(())
}

struct Repository<'a> {
    channel: &'static str,
    directory: PathBuf,
    source: Source,
    bootstrap: Option<Source>,
    keys: &'a [TrustedKey<'a>],
    minimum: u64,
    now: fn() -> Result<u64>,
}

fn production() -> Result<Repository<'static>> {
    ensure!(
        configured(),
        "This launcher has no signed file list configured. Install a build with the stable data channel enabled."
    );
    Ok(Repository {
        channel: CHANNEL,
        directory: crate::config_dir()?.join("data-releases/stable/v2"),
        source: Source::Https(DIRECTORY.context("Missing release location")?.into()),
        bootstrap: BOOTSTRAP,
        keys: KEYS,
        minimum: MIN_VERSION,
        now: clock,
    })
}

/// Refresh before a scan. On failure use a verified cache or, on first use,
/// verify and cache the optional bundled release. Display warning() and revision().
pub fn refresh(control: &Control<'_>) -> Result<Release> {
    production()?.refresh(control, || {
        transfers::load(&crate::transfer_settings_path()?)
    })
}

/// Explicit offline scan. Never opens a connection or creates a file.
pub fn cached(control: &Control<'_>) -> Result<Release> {
    production()?.offline(control)
}

/// Immutable bytes and high-water mark are one atomic cache record. Strings
/// preserve signed JSON byte-for-byte, including whitespace and line endings.
/// As with the client checkpoint the per-user storage itself must be trusted
/// against deletion or wholesale rollback by a local administrator.
#[derive(Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    checkpoint: Checkpoint,
    index: String,
    signature: Vec<u8>,
    manifest: String,
    catalog: String,
}

impl Preference for Record {
    // JSON escaping of quotes, backslashes and whitespace can double the size.
    const MAX_BYTES: u64 = (4 * MAX_ARTIFACT_BYTES + 4 * MAX_INDEX_BYTES) as u64;

    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_INDEX_BYTES).contains(&self.index.len())
                && self.signature.len() == 64
                && (1..=MAX_ARTIFACT_BYTES).contains(&self.manifest.len())
                && (1..=MAX_ARTIFACT_BYTES).contains(&self.catalog.len()),
            "Invalid data cache lengths"
        );
        // Even an expired or retired release retains its rollback floor.
        let doc: Index<Pins> = serde_json::from_str(&self.index)?;
        ensure!(
            self.checkpoint.purpose == Purpose::Data
                && matches!(self.checkpoint.channel.as_str(), CHANNEL | "stable")
                && doc.channel == self.checkpoint.channel
                && self.checkpoint.version > 0
                && doc.version == self.checkpoint.version
                && self.checkpoint.index_sha256 == super::sha256(self.index.as_bytes()),
            "Invalid data cache checkpoint"
        );
        Ok(())
    }
}

#[derive(Clone)]
pub struct Release {
    record: Arc<Record>,
    revision: String,
    catalog_pin: String,
    checked_catalog: Arc<Vec<u8>>,
    source: Source,
    warning: Option<String>,
}

impl fmt::Debug for Release {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Release")
            .field("version", &self.version())
            .field("revision", &self.revision)
            .field("cached", &self.is_cached())
            .finish_non_exhaustive()
    }
}

impl Release {
    pub fn manifest(&self) -> &[u8] {
        self.record.manifest.as_bytes()
    }
    pub fn catalog(&self) -> &[u8] {
        &self.checked_catalog
    }
    pub fn catalog_sha256(&self) -> &str {
        &self.catalog_pin
    }
    pub fn source(&self) -> &Source {
        &self.source
    }
    pub fn revision(&self) -> &str {
        &self.revision
    }
    pub fn version(&self) -> u64 {
        self.record.checkpoint.version
    }
    pub fn is_cached(&self) -> bool {
        self.warning.is_some()
    }
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// Blocking and offline. A newer review must never silently replace the
    /// approved manifest or authorize a different torrent during apply.
    pub fn recheck(&self, control: &Control<'_>) -> Result<()> {
        production()?.recheck(self, control)
    }

    /// Old signatures can identify unmodified assets, never supply downloads.
    /// If the optional history is missing or invalid, preserve differences.
    pub fn previous_packs(&self) -> Vec<crate::Entry> {
        production()
            .and_then(|repo| repo.previous_packs(self))
            .unwrap_or_default()
    }
}

impl Repository<'_> {
    fn previous_packs(&self, current: &Release) -> Result<Vec<crate::Entry>> {
        let mut seen = HashSet::from([super::sha256(current.record.catalog.as_bytes())]);
        let mut packs = Vec::new();
        let mut invalid = None;
        if self.channel == CHANNEL {
            // Independent signing sequences. Old snapshots prove installed bytes
            // only and cannot be returned by refresh or cached.
            let legacy = Repository {
                directory: self.directory.with_file_name("v1"),
                channel: "stable",
                minimum: 10,
                keys: self.keys,
                bootstrap: None,
                now: self.now,
                source: self.source.clone(),
            };
            for slot in std::iter::once("stable.json").chain(HISTORY) {
                if let Ok(files) = legacy.read_history(slot, u64::MAX, &mut seen) {
                    packs.extend(files);
                }
            }
        }
        for slot in HISTORY {
            match self.read_history(slot, current.version(), &mut seen) {
                Ok(files) => packs.extend(files),
                Err(error) => invalid = Some(error),
            }
        }
        // A damaged slot cannot authorize a replacement or disable separate,
        // independently verified evidence from another version.
        if packs.is_empty()
            && let Some(error) = invalid
        {
            return Err(error);
        }
        Ok(packs)
    }

    fn read_history(
        &self,
        slot: &str,
        upper: u64,
        seen: &mut HashSet<String>,
    ) -> Result<Vec<crate::Entry>> {
        let Some(old) = preferences::load::<Record>(&self.directory.join(slot))? else {
            return Ok(vec![]);
        };
        let index = serde_json::from_str::<Index<Pins>>(&old.index)?;
        if !(self.minimum..upper).contains(&old.checkpoint.version)
            || seen.contains(&index.content.catalog_sha256)
        {
            return Ok(vec![]);
        }
        // Validate historical evidence at issuance. Only the current release
        // (checked separately at real time) may authorize new bytes.
        let mut policy = self.policy(Some(&old.checkpoint))?;
        policy.now = index.issued_at;
        let verified = super::verify(
            &policy,
            old.index.as_bytes(),
            &old.signature,
            old.manifest.as_bytes(),
            old.catalog.as_bytes(),
        )?;
        let parsed = catalog::parse(&manifest::v2::catalog(
            verified.manifest(),
            verified.catalog(),
        )?)?;
        seen.insert(verified.catalog_sha256().to_owned());
        Ok(parsed
            .available()
            .iter()
            .filter(|f| matches!(f.kind, crate::Kind::Map | crate::Kind::Skin))
            .cloned()
            .collect())
    }

    // Caller holds the writer lock. Reuse the incoming catalog's old slot
    // on A -> B -> A, then prefer free space or the oldest prior version.
    // Leave malformed slots alone. Their content is never trusted on read.
    fn remember(&self, old: &Record, current: &Release) -> Result<()> {
        if old.catalog == current.record.catalog
            || !(self.minimum..current.version()).contains(&old.checkpoint.version)
        {
            return Ok(());
        }
        let mut best = None;
        for slot in HISTORY {
            let path = self.directory.join(slot);
            let score = match preferences::load::<Record>(&path) {
                Ok(Some(record))
                    if record.catalog == old.catalog
                        || record.catalog == current.record.catalog =>
                {
                    (0, 0)
                }
                Ok(None) => (1, 0),
                Ok(Some(record)) => (2, record.checkpoint.version),
                Err(_) => continue,
            };
            if best.as_ref().is_none_or(|(rank, _)| score < *rank) {
                best = Some((score, path));
            }
        }
        if let Some((_, path)) = best {
            reserve(&self.directory, Record::MAX_BYTES)?;
            preferences::save(&path, old)?;
        }
        Ok(())
    }

    fn path(&self) -> PathBuf {
        self.directory.join("stable.json")
    }

    fn policy<'a>(&'a self, previous: Option<&'a Checkpoint>) -> Result<Policy<'a>> {
        Ok(Policy {
            keys: self.keys,
            channel: self.channel,
            now: (self.now)()?,
            max_lifetime: LIFETIME,
            previous,
        })
    }

    fn inspect(
        &self,
        record: Record,
        warning: Option<String>,
        control: &Control<'_>,
    ) -> Result<Release> {
        active(control)?;
        record.validate()?;
        let verified = super::verify(
            &self.policy(Some(&record.checkpoint))?,
            record.index.as_bytes(),
            &record.signature,
            record.manifest.as_bytes(),
            record.catalog.as_bytes(),
        )?;
        ensure!(verified.version() >= self.minimum, "Withdrawn data release");
        active(control)?;
        if self.channel == CHANNEL {
            ensure!(
                manifest::Parsed::parse(verified.manifest())?
                    .section_data()
                    .is_some(),
                "Expected a v2 manifest"
            );
        }
        let checked_catalog = manifest::v2::catalog(verified.manifest(), verified.catalog())?;
        let layers = catalog::parse(&checked_catalog)?;
        let revision = manifest::release_revision(verified.manifest(), layers.available())?;
        let catalog_pin = super::sha256(&checked_catalog);
        active(control)?;
        Ok(Release {
            revision,
            catalog_pin,
            checked_catalog: Arc::new(checked_catalog),
            record: Arc::new(record),
            source: self.source.clone(),
            warning,
        })
    }

    fn offline(&self, control: &Control<'_>) -> Result<Release> {
        active(control)?;
        let record = preferences::load::<Record>(&self.path())?.context(
            "No verified file list is cached. Connect and refresh before the first scan.",
        )?;
        self.inspect(
            record,
            Some("Offline. Using the verified cached file list.".into()),
            control,
        )
        .context("The cached file list cannot be used. Check the clock and refresh online.")
    }

    fn recheck(&self, release: &Release, control: &Control<'_>) -> Result<()> {
        active(control)?;
        let current = preferences::load::<Record>(&self.path())?;
        ensure!(
            current.as_ref() == Some(release.record.as_ref()),
            "File list changed. Scan and review again."
        );
        super::verify(
            &self.policy(Some(&release.record.checkpoint))?,
            release.record.index.as_bytes(),
            &release.record.signature,
            release.manifest(),
            release.record.catalog.as_bytes(),
        )?;
        ensure!(release.version() >= self.minimum, "Withdrawn data release");
        active(control)
    }

    fn refresh(
        &self,
        control: &Control<'_>,
        settings: impl FnOnce() -> Result<Settings>,
    ) -> Result<Release> {
        active(control)?;
        match settings().and_then(|settings| self.update(settings, control)) {
            Ok(release) => Ok(release),
            Err(error) => {
                active(control)?;
                if let Some(source) = &self.bootstrap
                    && !self.path().try_exists()?
                {
                    let mut first = self
                        .update_from(Settings::default(), control, Some(source))
                        .with_context(|| format!(
                            "Cannot use the included file list. Check the clock and retry online or update the launcher. Refresh failed ({error})."
                        ))?;
                    first.warning = Some(format!(
                        "Refresh failed ({error}). Using the verified file list included with this launcher."
                    ));
                    return Ok(first);
                }
                let mut cached = self.offline(control).with_context(|| format!(
                    "No usable verified file list. Check your connection and clock, then retry. Refresh failed ({error})."
                ))?;
                cached.warning = Some(format!(
                    "Refresh failed ({error}). Using the verified cached file list."
                ));
                Ok(cached)
            }
        }
    }

    fn update(&self, settings: Settings, control: &Control<'_>) -> Result<Release> {
        self.update_from(settings, control, None)
    }

    fn update_from(
        &self,
        settings: Settings,
        control: &Control<'_>,
        bootstrap: Option<&Source>,
    ) -> Result<Release> {
        active(control)?;
        let path = self.path();
        let cached = preferences::load::<Record>(&path)?;
        ensure!(
            bootstrap.is_none() || cached.is_none(),
            "Another file list refresh completed. Retry the scan."
        );
        let previous = cached.as_ref().map(|p| p.checkpoint.clone());
        // A damaged payload must trigger a full fetch even if its signed index
        // is unchanged. Keep the rollback floor independently of payload reuse.
        let policy = self.policy(previous.as_ref())?;
        let reuse = cached.as_ref().and_then(|p| {
            let [index, signature, manifest, catalog] = [
                p.index.as_bytes(),
                p.signature.as_slice(),
                p.manifest.as_bytes(),
                p.catalog.as_bytes(),
            ];
            super::verify(&policy, index, signature, manifest, catalog)
                .ok()
                .filter(|verified| verified.version() >= self.minimum)
                .map(|_| [index, signature, manifest, catalog])
        });
        // Reserve for worst-case escaping before the first metadata request.
        reserve(&self.directory, Record::MAX_BYTES)?;
        let [index, signature, manifest, catalog] = bootstrap
            .unwrap_or(&self.source)
            .signed_data(settings, control, reuse)?;
        drop(cached);
        let (_, checkpoint) = super::authenticate::<Pins>(
            &self.policy(previous.as_ref())?,
            &index,
            &signature,
            Purpose::Data,
        )?;
        let candidate = Record {
            checkpoint,
            index: String::from_utf8(index)?,
            signature,
            manifest: String::from_utf8(manifest)?,
            catalog: String::from_utf8(catalog)?,
        };
        let release = self.inspect(candidate, None, control)?;
        let _guard = writer_lock(&self.directory)?;
        let current = preferences::load::<Record>(&path)?;
        ensure!(
            current.as_ref().map(|p| &p.checkpoint) == previous.as_ref(),
            "Another file list refresh completed. Retry the scan."
        );
        active(control)?;
        if current.as_ref() != Some(release.record.as_ref()) {
            if let Some(old) = current {
                self.remember(&old, &release)?;
            }
            reserve(&self.directory, Record::MAX_BYTES)?;
            preferences::save(&path, release.record.as_ref())?;
        }
        Ok(release)
    }
}

fn reserve(root: &Path, bytes: u64) -> Result<()> {
    let mut existing = root;
    while !existing.try_exists()? {
        existing = existing
            .parent()
            .context("Cannot locate file list storage")?;
    }
    let file = |bytes| space::Allocation {
        directory: existing.into(),
        bytes,
        present: 0,
    };
    space::check(&space::Plan {
        additions: vec![file(bytes), file(0), file(0), file(0)],
        ..Default::default()
    })?;
    Ok(())
}

fn writer_lock(root: &Path) -> Result<Lock> {
    let mut dirs = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.recursive(true).create(root)?;
    space::existing_directory(root)?;
    let path = root.join("stable.lock");
    match File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => Ok(Lock::exclusive(file)?),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(&path)?;
            ensure!(
                meta.is_file() && !meta.is_symlink(),
                "Invalid data cache lock"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(meta.file_attributes() & 0x400 == 0, "Redirected cache lock");
            }
            let file = File::options().read(true).write(true).open(&path)?;
            Lock::exclusive(file).context("Another file list refresh is running")
        }
        Err(e) => Err(e.into()),
    }
}
