//! Review and install standalone MA Client releases. Never run a download here.
use crate::{
    Control, github,
    ma_store::{self, Asset},
    preferences::{self, Preference},
    titanium::fetch::Pace,
    transfers,
    trust::{self, Checkpoint, TrustedKey},
};
use anyhow::{Context, Result, ensure};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(all(test, target_arch = "x86_64", any(windows, target_os = "linux")))]
mod tests;

const REPO: &str = "https://github.com/eq-p99-tools/eq-client/releases";
const INDEX: &str = "https://raw.githubusercontent.com/eq-p99-tools/eq-launcher-data/main/ma-client/ma-client-index";
const PREVIEW_INDEX: &str = "https://raw.githubusercontent.com/eq-p99-tools/eq-launcher-data/main/ma-client/ma-client-preview-index";
const STABLE: &str = "stable";
const PREVIEW: &str = "preview";
// Executables have their own trust root, independent of game data signing.
const KEYS: &[TrustedKey<'static>] = &[TrustedKey {
    id: "ma-2026-12",
    public_key: [
        0xa7, 0x03, 0x43, 0x3b, 0xd6, 0xf2, 0x4b, 0x80, 0xf3, 0x3c, 0xb4, 0x9a, 0xd4, 0x99, 0x9b,
        0x12, 0x31, 0x11, 0xaa, 0xe1, 0x56, 0x5f, 0xea, 0xa1, 0x00, 0x7a, 0x6d, 0x42, 0x81, 0x6d,
        0x2d, 0xf7,
    ],
}];
// Recognition and minimum version only. The original Windows bytes matched
// the attested output of eq-client run 50594106727. This table never grants
// download authority, even for a first installation.
const PINS: &[Pin] = &[Pin {
    release: "0.1.0",
    target: "x86_64-pc-windows-msvc",
    size: 132_730_880,
    digest: "8d0110557d15eae3d3c6c4039e1b70e207ecaa899b80c6397861d4d205451cae",
}];

struct Pin {
    release: &'static str,
    target: &'static str,
    size: u64,
    digest: &'static str,
}

fn root() -> Result<PathBuf> {
    Ok(crate::config_dir()?.join("ma-client"))
}
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn active(control: &Control<'_>) -> Result<()> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(())
}

impl Preference for Checkpoint {
    const MAX_BYTES: u64 = 1024;
    // trust::verify_client validates all previous checkpoint fields.
    fn validate(&self) -> Result<()> {
        Ok(())
    }
}

// Commit the signed bytes and rollback floor in one atomic write. A previous
// checkpoint alone can still reject replays but cannot tell us availability.
#[derive(serde::Serialize, serde::Deserialize, Eq, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
enum SavedIndex {
    Signed {
        checkpoint: Checkpoint,
        doc: String,
        sig: Vec<u8>,
    },
    Checkpoint(Checkpoint),
}

impl SavedIndex {
    fn checkpoint(&self) -> &Checkpoint {
        match self {
            Self::Signed { checkpoint, .. } | Self::Checkpoint(checkpoint) => checkpoint,
        }
    }
}

impl Preference for SavedIndex {
    const MAX_BYTES: u64 = 16384;

    fn validate(&self) -> Result<()> {
        if let Self::Signed { doc, sig, .. } = self {
            ensure!(
                (1..=trust::MAX_INDEX_BYTES).contains(&doc.len()) && sig.len() == 64,
                "Invalid MA Client cache"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, Default, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    #[default]
    Manual,
    Notify,
    Automatic,
}

#[derive(serde::Serialize, serde::Deserialize, Eq, PartialEq)]
#[serde(untagged)]
enum Automatic {
    Legacy(bool),
    Mode(UpdateMode),
}

impl Preference for Automatic {
    const MAX_BYTES: u64 = 32;
    fn validate(&self) -> Result<()> {
        Ok(())
    }
}

fn read_mode(root: &Path) -> Result<UpdateMode> {
    Ok(
        match preferences::load::<Automatic>(&root.join("automatic.json"))? {
            Some(Automatic::Mode(mode)) => mode,
            Some(Automatic::Legacy(true)) => UpdateMode::Automatic,
            Some(Automatic::Legacy(false)) | None => UpdateMode::Manual,
        },
    )
}

#[derive(serde::Serialize, serde::Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct LastCheck {
    attempted_at: u64,
}

impl Preference for LastCheck {
    const MAX_BYTES: u64 = 128;

    fn validate(&self) -> Result<()> {
        ensure!(self.attempted_at > 0, "Invalid MA Client check timestamp");
        Ok(())
    }
}

/// Call immediately before a desktop check. Only launch-time checks are
/// suppressed. Record attempts, including failed requests, to avoid loops.
pub fn begin_check(launch: bool) -> Result<bool> {
    ma_store::host_target()?;
    begin_check_at(&root()?, launch, now()?)
}

fn begin_check_at(root: &Path, launch: bool, time: u64) -> Result<bool> {
    let _guard = ma_store::lock(root)?;
    let path = root.join("last-check.json");
    if launch
        && let Some(last) = preferences::load::<LastCheck>(&path)?
        && time
            .checked_sub(last.attempted_at)
            .is_some_and(|age| age < 86400)
    {
        return Ok(false);
    }
    preferences::save(&path, &LastCheck { attempted_at: time })?;
    Ok(true)
}

#[derive(serde::Serialize, serde::Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct PreviewPreference {
    enabled: bool,
}

impl Preference for PreviewPreference {
    const MAX_BYTES: u64 = 64;
    fn validate(&self) -> Result<()> {
        Ok(())
    }
}

fn previews_enabled(root: &Path) -> Result<bool> {
    Ok(
        preferences::load::<PreviewPreference>(&root.join("include-prereleases.json"))?
            .is_some_and(|pref| pref.enabled),
    )
}

pub fn include_prereleases() -> Result<bool> {
    previews_enabled(&root()?)
}

pub fn set_include_prereleases(enabled: bool) -> Result<()> {
    let root = root()?;
    let _lock = ma_store::lock(&root)?;
    preferences::save(
        &root.join("include-prereleases.json"),
        &PreviewPreference { enabled },
    )
}

pub fn update_mode() -> Result<UpdateMode> {
    read_mode(&root()?)
}

pub fn set_update_mode(mode: UpdateMode) -> Result<()> {
    preferences::save(&root()?.join("automatic.json"), &Automatic::Mode(mode))
}

pub fn auto_update() -> Result<bool> {
    Ok(update_mode()? == UpdateMode::Automatic)
}

pub fn set_auto_update(enabled: bool) -> Result<()> {
    set_update_mode(if enabled {
        UpdateMode::Automatic
    } else {
        UpdateMode::Manual
    })
}

pub fn current(control: &Control<'_>) -> Result<Option<(Asset, PathBuf)>> {
    ma_store::current(&root()?, control)
}

/// Presence hint for the consent prompt only. Does not verify or select the client.
pub fn has_installation() -> Result<bool> {
    ma_store::has_installation(&root()?)
}

pub fn previous() -> Result<Option<Asset>> {
    ma_store::previous(&root()?)
}
pub fn rollback(control: &Control<'_>) -> Result<PathBuf> {
    active(control)?;
    set_auto_update(false)?;
    ma_store::rollback(&root()?, control)
}
pub fn configured() -> bool {
    signed_updates_available()
}

pub fn signed_updates_available() -> bool {
    ma_store::host_target().is_ok() && !KEYS.is_empty()
}

#[derive(Clone, Debug)]
pub struct Plan {
    asset: Asset,
    name: String,
    notes: String,
    prior: Option<Asset>,
    checkpoint: Checkpoint,
    expires: u64,
    // A preview may never override a disabled or withdrawn stable listing.
    stable_gate: Option<Checkpoint>,
}

impl Plan {
    pub fn release(&self) -> &str {
        &self.asset.release
    }
    pub fn notes(&self) -> &str {
        &self.notes
    }
    pub fn size(&self) -> u64 {
        self.asset.size
    }
    pub fn is_first_install(&self) -> bool {
        self.prior.is_none()
    }
    pub fn is_current(&self) -> bool {
        self.prior.as_ref() == Some(&self.asset)
    }
    pub fn can_auto_update(&self) -> bool {
        self.prior.is_some() && !self.is_current()
    }
    fn url(&self) -> String {
        format!("{REPO}/download/v{}/{}", self.release(), self.name)
    }
}

fn filename(release: &str, target: &str) -> String {
    let suffix = match target {
        trust::WINDOWS_TARGET => ".exe",
        trust::LINUX_TARGET => ".AppImage",
        _ => "",
    };
    format!("eq-client-v{release}-{target}{suffix}")
}

#[cfg(all(test, target_arch = "x86_64", any(windows, target_os = "linux")))]
fn authenticate(
    root: &Path,
    control: &Control<'_>,
    keys: &[TrustedKey<'_>],
    time: u64,
    doc: &[u8],
    sig: &[u8],
    pin: Option<&Pin>,
) -> Result<Plan> {
    let offer = remember(root, control, keys, time, STABLE, (doc, sig), pin)?;
    plan_for(root, control, offer)
}

#[derive(Debug)]
struct Offer {
    asset: Option<Asset>,
    index: trust::VerifiedClient,
    gate: Option<(Checkpoint, u64)>,
}

fn plan_for(root: &Path, control: &Control<'_>, offer: Offer) -> Result<Plan> {
    active(control)?;
    let Offer { asset, index, gate } = offer;
    let asset = asset.context("MA Client downloads are unavailable for this platform")?;
    ma_store::preflight(root, &asset)?;
    Ok(Plan {
        name: index
            .asset(&asset.target)
            .context("Missing signed MA Client asset")?
            .name()
            .into(),
        asset,
        prior: ma_store::current(root, control)?.map(|c| c.0),
        notes: index.notes().into(),
        checkpoint: index.checkpoint().clone(),
        expires: gate.as_ref().map_or(index.expires_at(), |(_, expiry)| {
            index.expires_at().min(*expiry)
        }),
        stable_gate: gate.map(|(checkpoint, _)| checkpoint),
    })
}

// All online observations, including a signed withdrawal, advance their channel’s
// own checkpoint. A withdrawal invalidates previously reviewed plans immediately.
fn remember(
    root: &Path,
    control: &Control<'_>,
    keys: &[TrustedKey<'_>],
    time: u64,
    channel: &str,
    (doc, sig): (&[u8], &[u8]),
    pin: Option<&Pin>,
) -> Result<Offer> {
    active(control)?;
    let path = root.join(format!("{channel}.json"));
    let previous = preferences::load::<SavedIndex>(&path)?;
    let verified = verified_asset(
        channel,
        previous.as_ref().map(SavedIndex::checkpoint),
        keys,
        time,
        doc,
        sig,
        pin,
    )?;
    let record = SavedIndex::Signed {
        checkpoint: verified.index.checkpoint().clone(),
        doc: std::str::from_utf8(doc)?.into(),
        sig: sig.to_vec(),
    };
    let _lock = ma_store::lock(root)?;
    active(control)?;
    let current = preferences::load::<SavedIndex>(&path)?;
    if current.as_ref() != Some(&record) {
        ensure!(current == previous, "Another check completed. Check again.");
        preferences::save(&path, &record)?;
    }
    Ok(verified)
}

fn verified_asset(
    channel: &str,
    previous: Option<&Checkpoint>,
    keys: &[TrustedKey<'_>],
    time: u64,
    doc: &[u8],
    sig: &[u8],
    pin: Option<&Pin>,
) -> Result<Offer> {
    let policy = trust::Policy {
        keys,
        channel,
        now: time,
        max_lifetime: 31 * 86400,
        previous,
    };
    let index = trust::verify_client(&policy, doc, sig)?;
    if channel == PREVIEW {
        ensure!(
            !semver::Version::parse(index.release())?.pre.is_empty(),
            "Expected an MA Client prerelease"
        );
    }
    let target = ma_store::host_target()?;
    let Some(file) = index.asset(target) else {
        return Ok(Offer {
            asset: None,
            index,
            gate: None,
        });
    };
    ensure!(
        file.name() == filename(index.release(), target),
        "Unexpected MA Client asset name"
    );
    let asset = Asset {
        release: index.release().into(),
        target: target.into(),
        size: file.size(),
        sha256: file.sha256().into(),
    };
    if let Some(pin) = pin {
        let release = semver::Version::parse(&asset.release)?;
        let minimum = semver::Version::parse(pin.release)?;
        ensure!(
            release > minimum
                || (release == minimum && asset.sha256 == pin.digest && asset.size == pin.size),
            "Signed MA Client conflicts with the pinned release"
        );
    }
    Ok(Offer {
        asset: Some(asset),
        index,
        gate: None,
    })
}

use github::SignedIndex;
#[cfg(all(test, target_arch = "x86_64", any(windows, target_os = "linux")))]
use github::read_metadata;

fn fetch_index(control: &Control<'_>) -> Result<Option<SignedIndex>> {
    github::fetch_index(INDEX, control)
}

/// Only consult the optional preview channel when a signed stable offer
/// enables this platform. Preview transport/validation failures grant no
/// authority and must not interrupt normal stable upgrades.
fn select_offer(
    stable: Offer,
    enabled: bool,
    preview: impl FnOnce() -> Result<Option<Offer>>,
) -> Result<Offer> {
    if enabled
        && stable.asset.is_some()
        && let Ok(Some(mut candidate)) = preview()
        && candidate.asset.is_some()
        && semver::Version::parse(candidate.index.release())?
            > semver::Version::parse(stable.index.release())?
    {
        candidate.gate = Some((stable.index.checkpoint().clone(), stable.index.expires_at()));
        return Ok(candidate);
    }
    Ok(stable)
}

fn selected_offer(root: &Path, control: &Control<'_>, cached_stable: bool) -> Result<Offer> {
    active(control)?;
    let pin = host_pin()?;
    let stable = if cached_stable {
        cached_at(root, KEYS, now()?, pin)?.context("No signed MA Client index cached")?
    } else {
        check_with(root, control, || fetch_index(control))?
    };
    let selected = select_offer(stable, previews_enabled(root)?, || {
        let Some(SignedIndex { doc, sig }) = github::fetch_index(PREVIEW_INDEX, control)? else {
            return Ok(None);
        };
        remember(root, control, KEYS, now()?, PREVIEW, (&doc, &sig), pin).map(Some)
    })?;
    active(control)?;
    Ok(selected)
}

pub fn check_for_update(control: &Control<'_>, cached_stable: bool) -> Result<Option<Plan>> {
    let root = root()?;
    let offer = selected_offer(&root, control, cached_stable)?;
    // Opting out while running an RC must neither downgrade it nor
    // report a failed update on every launch.
    if let Some(asset) = &offer.asset
        && ma_store::below_version_floor(&root, asset)?
    {
        return Ok(None);
    }
    plan_for(&root, control, offer).map(Some)
}

pub fn check(control: &Control<'_>) -> Result<Plan> {
    check_for_update(control, false)?.context("A newer MA Client was already installed")
}

fn cached_selection(root: &Path) -> Result<Option<Offer>> {
    let time = now()?;
    let pin = host_pin()?;
    let Some(stable) = cached_at(root, KEYS, time, pin)? else {
        return Ok(None);
    };
    select_offer(stable, previews_enabled(root)?, || {
        cached_channel(root, KEYS, time, pin, PREVIEW)
    })
    .map(Some)
}

/// Review only already verified, unexpired cached releases. No network access.
pub fn check_cached(control: &Control<'_>) -> Result<Plan> {
    active(control)?;
    let root = root()?;
    let offer = cached_selection(&root)?.context("No signed MA Client index cached")?;
    plan_for(&root, control, offer)
}

fn host_pin() -> Result<Option<&'static Pin>> {
    let target = ma_store::host_target()?;
    Ok(PINS.iter().find(|p| p.target == target))
}

fn check_with(
    root: &Path,
    control: &Control<'_>,
    read: impl FnOnce() -> Result<Option<SignedIndex>>,
) -> Result<Offer> {
    active(control)?;
    let pin = host_pin()?;
    let SignedIndex { doc, sig } = read()?.context(
        "No signed MA Client index available. Check your connection or choose a local executable.",
    )?;
    remember(root, control, KEYS, now()?, STABLE, (&doc, &sig), pin)
}

/// Refresh the signed offer without requesting an executable or consuming a
/// launch check. Only an unavailable transport can reuse verified cached bytes.
pub fn refresh_availability(control: &Control<'_>) -> Result<bool> {
    if !signed_updates_available() {
        return Ok(false);
    }
    let response = fetch_index(control)?;
    availability_with(&root()?, control, KEYS, now()?, host_pin()?, response)
}

fn availability_with(
    root: &Path,
    control: &Control<'_>,
    keys: &[TrustedKey<'_>],
    time: u64,
    pin: Option<&Pin>,
    response: Option<SignedIndex>,
) -> Result<bool> {
    active(control)?;
    let offer = match response {
        Some(SignedIndex { doc, sig }) => {
            remember(root, control, keys, time, STABLE, (&doc, &sig), pin)?
        }
        None => cached_at(root, keys, time, pin)?.context("Signed MA Client index unavailable")?,
    };
    Ok(offer.asset.is_some())
}

/// Local only. None means no signed document was cached. Expiry, tampering
/// and removed signing keys are errors, never evidence of an available build.
pub fn cached_availability() -> Result<Option<bool>> {
    if !signed_updates_available() {
        return Ok(Some(false));
    }
    Ok(cached_at(&root()?, KEYS, now()?, host_pin()?)?.map(|offer| offer.asset.is_some()))
}

fn cached_at(
    root: &Path,
    keys: &[TrustedKey<'_>],
    time: u64,
    pin: Option<&Pin>,
) -> Result<Option<Offer>> {
    cached_channel(root, keys, time, pin, STABLE)
}

fn cached_channel(
    root: &Path,
    keys: &[TrustedKey<'_>],
    time: u64,
    pin: Option<&Pin>,
    channel: &str,
) -> Result<Option<Offer>> {
    let Some(SavedIndex::Signed {
        checkpoint,
        doc,
        sig,
    }) = preferences::load(&root.join(format!("{channel}.json")))?
    else {
        return Ok(None);
    };
    let offer = verified_asset(
        channel,
        Some(&checkpoint),
        keys,
        time,
        doc.as_bytes(),
        &sig,
        pin,
    )?;
    ensure!(
        offer.index.checkpoint() == &checkpoint,
        "Invalid MA Client cache checkpoint"
    );
    Ok(Some(offer))
}

fn latest(control: &Control<'_>) -> Result<Asset> {
    selected_offer(&root()?, control, false)?
        .asset
        .context("MA Client downloads are unavailable for this platform")
}

// Keep the original file open across the metadata request to detect a
// concurrent replacement without hashing the whole client a second time.
fn snapshot(path: &Path) -> Result<(same_file::Handle, u64, SystemTime)> {
    let meta = std::fs::symlink_metadata(path).context("Missing MA Client file")?;
    ensure!(meta.is_file(), "Expected a regular MA Client file");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Redirected MA Client file"
        );
    }
    Ok((
        same_file::Handle::from_path(path)?,
        meta.len(),
        meta.modified()?,
    ))
}

/// Verified managed version and, when available, the signed version offered by the selected channel.
/// No managed installation means no network request.
pub fn check_version(control: &Control<'_>) -> Result<Option<(String, Option<String>)>> {
    managed_version(&root()?, control, || latest(control))
}

/// Apply only the managed upgrade approved in the scan results. Reauthenticate
/// the scanned asset before the online check replaces the cached index.
pub fn update(installed: &str, offered: &str, control: &Control<'_>) -> Result<PathBuf> {
    active(control)?;
    let cached = cached_selection(&root()?)?;
    let plan = reviewed_upgrade(installed, offered, cached, || check(control))?;
    install(&plan, control)
}

fn reviewed_upgrade(
    installed: &str,
    offered: &str,
    cached: Option<Offer>,
    refresh: impl FnOnce() -> Result<Plan>,
) -> Result<Plan> {
    let scanned = cached
        .and_then(|offer| offer.asset)
        .context("MA Client update unavailable. Verify again.")?;
    ensure!(
        scanned.release == offered
            && semver::Version::parse(offered)? > semver::Version::parse(installed)?,
        "MA Client update changed. Verify again."
    );
    let plan = refresh()?;
    let prior = plan
        .prior
        .as_ref()
        .context("No managed MA Client is installed. Verify again.")?;
    ensure!(
        prior.release == installed && plan.asset == scanned,
        "MA Client or its update changed. Verify again."
    );
    verify_installed_pin(prior)?;
    Ok(plan)
}

fn verify_installed_pin(installed: &Asset) -> Result<()> {
    if let Some(pin) = PINS
        .iter()
        .find(|pin| pin.target == installed.target && pin.release == installed.release)
    {
        ensure!(
            pin.size == installed.size && pin.digest == installed.sha256,
            "Installed MA Client differs from the pinned release"
        );
    }
    Ok(())
}

fn managed_version(
    root: &Path,
    control: &Control<'_>,
    lookup: impl FnOnce() -> Result<Asset>,
) -> Result<Option<(String, Option<String>)>> {
    let Some((installed, path)) = ma_store::current(root, control)? else {
        return Ok(None);
    };
    verify_installed_pin(&installed)?;
    let pointer = root.join("current.json");
    let state = snapshot(&pointer)?;
    let file = snapshot(&path)?;
    active(control)?;
    let remote = lookup().ok();
    active(control)?;
    ensure!(
        snapshot(&pointer)? == state && snapshot(&path)? == file,
        "MA Client changed during verification"
    );
    if let Some(asset) = &remote {
        ensure!(
            asset.release != installed.release || asset == &installed,
            "Installed MA Client differs from the signed release"
        );
        if ma_store::below_version_floor(root, asset)? {
            // An installed preview can be ahead of stable after opting out.
            // The check succeeded, but there's no eligible upgrade.
            return Ok(Some((installed.release.clone(), Some(installed.release))));
        }
    }
    Ok(Some((installed.release, remote.map(|asset| asset.release))))
}

/// Identify a manual executable by host, byte count and SHA-256 alone.
/// A missing or unknown selection is an error. Never run it to probe a version.
pub fn check_local_version(
    path: &Path,
    control: &Control<'_>,
) -> Result<Option<(String, Option<String>)>> {
    local_version(path, control, PINS, || latest(control)).map(Some)
}

fn local_version(
    path: &Path,
    control: &Control<'_>,
    pins: &[Pin],
    lookup: impl FnOnce() -> Result<Asset>,
) -> Result<(String, Option<String>)> {
    active(control)?;
    let target = ma_store::host_target()?;
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "Select an absolute MA Client path"
    );
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        ensure!(
            matches!(path.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
                && !path.components().any(
                    |c| matches!(c, Component::Normal(s) if s.to_string_lossy().contains(':'))
                ),
            "Select a local MA Client file"
        );
    }
    crate::space::existing_directory(path.parent().context("Choose an MA Client file")?)?;
    let file = snapshot(path)?;
    ensure!(
        (1..=trust::MAX_CLIENT_BYTES).contains(&file.1),
        "Invalid MA Client size"
    );
    let digest = crate::fingerprint(path, control)?;
    active(control)?;
    let remote = lookup().ok();
    active(control)?;
    ensure!(
        snapshot(path)? == file,
        "MA Client changed during verification"
    );
    let release = remote
        .as_ref()
        .filter(|asset| {
            asset.target == target && asset.size == digest.size && asset.sha256 == digest.sha256
        })
        .map(|asset| asset.release.as_str())
        .or_else(|| {
            pins.iter()
                .find(|pin| {
                    pin.target == target && pin.size == digest.size && pin.digest == digest.sha256
                })
                .map(|pin| pin.release)
        })
        .context("Unrecognized MA Client executable")?
        .to_owned();
    Ok((release, remote.map(|asset| asset.release)))
}

// Open only on first read. Store preflight, locking and verified cache reuse
// happen before any request for executable bytes.
struct Download<'a> {
    plan: &'a Plan,
    control: &'a Control<'a>,
    pace: Pace,
    rate: Option<u64>,
    response: Option<reqwest::blocking::Response>,
}
impl Read for Download<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let count = self
            .pace
            .limit(self.control, buf.len(), std::thread::sleep)
            .map_err(io::Error::other)?;
        if self.response.is_none() {
            self.response = Some(
                github::request(&self.plan.url(), self.plan.size(), self.rate)
                    .map_err(io::Error::other)?,
            );
        }
        let n = self.response.as_mut().unwrap().read(&mut buf[..count])?;
        self.pace
            .charge(n, self.control)
            .map_err(io::Error::other)?;
        Ok(n)
    }
}

#[derive(Clone, Copy)]
enum Approval {
    Explicit,
    Automatic,
}

fn apply(
    approval: Approval,
    root: &Path,
    plan: &Plan,
    control: &Control<'_>,
    data: impl Read,
    clock: impl Fn() -> Result<u64>,
) -> Result<PathBuf> {
    active(control)?;
    ma_store::install_checked(root, &plan.asset, data, control, || {
        if matches!(approval, Approval::Automatic) {
            ensure!(
                plan.can_auto_update() && read_mode(root)? == UpdateMode::Automatic,
                "Automatic MA Client update not authorized"
            );
        }
        ensure!(
            clock()? < plan.expires,
            "MA Client release expired. Check again."
        );
        let current_checkpoint = |channel: &str, checkpoint: &Checkpoint| -> Result<bool> {
            Ok(
                preferences::load::<SavedIndex>(&root.join(format!("{channel}.json")))?
                    .as_ref()
                    .map(SavedIndex::checkpoint)
                    == Some(checkpoint),
            )
        };
        let channel = if let Some(stable) = &plan.stable_gate {
            ensure!(
                previews_enabled(root)? && current_checkpoint(STABLE, stable)?,
                "MA Client preview availability changed. Check again."
            );
            PREVIEW
        } else {
            STABLE
        };
        ensure!(
            current_checkpoint(channel, &plan.checkpoint)?,
            "MA Client release changed. Check again."
        );
        ensure!(
            ma_store::current(root, control)?.map(|a| a.0) == plan.prior,
            "Installed MA Client changed. Check again."
        );
        Ok(())
    })
}

pub fn install(plan: &Plan, control: &Control<'_>) -> Result<PathBuf> {
    download(plan, control, Approval::Explicit)
}

/// Only a signed upgrade can run unattended. Recheck the persisted mode
/// under the store lock before opening the download and before activation.
pub fn install_automatic(plan: &Plan, control: &Control<'_>) -> Result<PathBuf> {
    download(plan, control, Approval::Automatic)
}

fn download(plan: &Plan, control: &Control<'_>, approval: Approval) -> Result<PathBuf> {
    let rate = transfers::load(&crate::transfer_settings_path()?)?.bytes_per_second();
    let data = Download {
        plan,
        control,
        pace: Pace::new(rate)?,
        rate,
        response: None,
    };
    apply(approval, &root()?, plan, control, data, now)
}
