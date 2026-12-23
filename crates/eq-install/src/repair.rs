//! Preview and apply verified files from an explicitly chosen donor.
//!
//! [preview] only adds missing assets. [preview_with_replacements] additionally
//! identifies damaged managed data for separate, explicit review. Preserve the
//! original in a private backup before each approved atomic replacement.
//!
//! After an interruption call [pending], rescan and preview again. Already
//! verified files require no further writes. A journal never grants approval.
//! Keep backups and orphaned scratch files for manual review.
//!
//! Use trusted, quiescent local target directories. Path checks reject links
//! and ordinary concurrent changes, but cannot sandbox a hostile process
//! racing to rename parent directories during filesystem operations.
//!
//! Resolve the desired profile and extras with [crate::manifest::resolve].
//! Supply the resulting [Selection] and an explicit local directory or
//! mounted share to [preview]. The donor's own inventory has no authority.
//! Show the additions, unresolved items and disk budget before asking for
//! approval. A new selection or a reconnected share needs a new preview.

use crate::{
    Control, Entry, Finding, Fingerprint, Kind, Selection, State, allow::Rules, hash_file,
    manifest::validate_path,
};
use anyhow::{Context, Result, ensure};
use same_file::Handle;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, Metadata},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

pub mod graphics;
pub mod maps;
pub(crate) mod recovery;
pub use recovery::{pending, pending_with_control};
pub mod torrent;

#[cfg(test)]
mod tests;

/// A directory's canonical path and identity at the time of preview.
#[derive(Clone, Debug)]
pub(crate) struct Root {
    pub(crate) path: PathBuf,
    identity: Arc<Handle>,
}

impl Root {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        ensure!(!path.as_os_str().is_empty(), "choose a directory");
        let path = std::path::absolute(path)?;
        check_dir(&path)?;
        let path = path.canonicalize()?;
        Ok(Self {
            identity: Arc::new(Handle::from_path(&path)?),
            path,
        })
    }

    pub(crate) fn check(&self) -> Result<()> {
        check_dir(&self.path)?;
        ensure!(
            *self.identity == Handle::from_path(&self.path)?,
            "installation directory changed since preview"
        );
        Ok(())
    }

    /// Compare directory identities, including aliases through a parent,
    /// mapped drive or alternate casing.
    fn contains(&self, other: &Self) -> Result<bool> {
        for ancestor in other.path.ancestors() {
            if *self.identity == Handle::from_path(ancestor)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Return the size of an existing regular file. Check each component
    /// before descending, including dangling links. Paths are validated at
    /// preview and cannot be changed through the public API.
    pub(crate) fn size(&self, entry: &Entry, create_parents: bool) -> Result<Option<u64>> {
        let mut path = self.path.clone();
        let mut parts = entry.path.split('/').peekable();
        while let Some(part) = parts.next() {
            path.push(part);
            let leaf = parts.peek().is_none();
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    if !create_parents || leaf {
                        return Ok(None);
                    }
                    fs::create_dir(&path)?;
                    fs::symlink_metadata(&path)?
                }
                Err(error) => return Err(error.into()),
            };
            ensure!(!linked(&meta), "link or reparse point refused");
            if leaf {
                ensure!(meta.is_file(), "expected a regular file");
                return Ok(Some(meta.len()));
            }
            ensure!(meta.is_dir(), "expected a directory");
        }
        anyhow::bail!("empty path")
    }
}

fn check_dir(path: &Path) -> Result<()> {
    for parent in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        ensure!(
            !parent
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(".git")),
            "repository metadata directories are protected"
        );
        let meta = fs::symlink_metadata(parent)?;
        ensure!(
            meta.is_dir() && !linked(&meta),
            "expected a directory without links or reparse points"
        );
    }
    Ok(())
}

#[cfg(windows)]
fn linked(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn linked(meta: &Metadata) -> bool {
    meta.is_symlink()
}

fn check_cancel(control: &Control<'_>) -> Result<()> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(())
}

// A bind mount need not change st_dev. On Linux compare mount identities
// of opened directories, including the root handle retained from preview.
// Missing or unreadable mount IDs must not authorize a write.
#[cfg(any(target_os = "linux", test))]
fn parse_mount_id(info: &str) -> Result<u64> {
    let id = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .context("missing Linux mount ID")?;
    id.trim().parse().context("invalid Linux mount ID")
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn check_mounts_with(
    target: &Root,
    entry: &Entry,
    mut identify: impl FnMut(&Handle) -> Result<u64>,
) -> Result<()> {
    let expected = identify(&target.identity)?;
    let mut path = target.path.clone();
    let mut parts = entry.path.split('/');
    parts.next_back(); // Only directories can receive new files.
    for part in std::iter::once("").chain(parts) {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) => ensure!(
                meta.is_dir() && !linked(&meta),
                "unsafe destination directory"
            ),
            Err(e) if e.kind() == ErrorKind::NotFound && !part.is_empty() => break,
            Err(e) => return Err(e.into()),
        }
        ensure!(
            identify(&Handle::from_path(&path)?)? == expected,
            "installation path crosses a mount boundary"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn check_mounts(target: &Root, entry: &Entry) -> Result<()> {
    use std::os::fd::AsRawFd;
    check_mounts_with(target, entry, |handle| {
        let fd = handle.as_file().as_raw_fd();
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{fd}"))
            .context("cannot verify Linux mount identity")?;
        parse_mount_id(&info)
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn check_mounts(target: &Root, entry: &Entry) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    check_mounts_with(target, entry, |handle| {
        Ok(handle.as_file().metadata()?.dev())
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn check_mounts(_: &Root, _: &Entry) -> Result<()> {
    Ok(())
}

/// Immutable, process-local result of a preview, bound to both directories.
#[derive(Clone, Debug)]
pub struct Plan {
    target: Root,
    donor: Root,
    additions: Vec<Entry>,
    replacements: Vec<Entry>,
    before: HashMap<String, Fingerprint>,
    backup_bytes: u64,
    bytes: u64,
    unresolved: Vec<String>,
    space_error: Option<String>,
    budgets: Vec<crate::space::VolumeBudget>,
}

impl Plan {
    /// Per-volume peak space, measured during preview.
    pub fn budgets(&self) -> &[crate::space::VolumeBudget] {
        &self.budgets
    }

    /// A failed preflight keeps the preview readable but prevents approval.
    pub fn space_error(&self) -> Option<&str> {
        self.space_error.as_deref()
    }

    /// Missing files with a verified donor.
    pub fn additions(&self) -> &[Entry] {
        &self.additions
    }

    /// Existing data assets requiring separate, explicit replacement approval.
    pub fn replacements(&self) -> &[Entry] {
        &self.replacements
    }

    /// Original bytes retained in the recovery folder.
    pub fn backup_bytes(&self) -> u64 {
        self.backup_bytes
    }

    /// Total new content bytes, including replacements and excluding backups.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Human-readable reasons a selected path could not be repaired.
    pub fn unresolved(&self) -> &[String] {
        &self.unresolved
    }
}

pub(crate) fn protected(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    // A donor can have valid game assets and still be configured for a
    // different login service or player. These are not portable assets,
    // even if a local inventory happens to list their exact checksums.
    if crate::scan::local_setting(&path)
        || matches!(
            path.as_str(),
            "eqlog.txt"
                | "settings.xml"
                | "settings.dat"
                | "credentials.xml"
                | "credentials.dat"
                | "accounts.xml"
                | "accounts.dat"
        )
        || (path.starts_with("eqlog_") && path.ends_with(".txt"))
    {
        return true;
    }
    if path
        .split('/')
        .any(|name| name.starts_with('.') || matches!(name, "logs" | "screenshots" | "userdata"))
    {
        return true;
    }
    // A downloaded cursor has its own cache. Only the separately reviewed
    // cursor plan may replace a skin's installed cursor.
    if let ["cursors", id, name] = path.split('/').collect::<Vec<_>>().as_slice() {
        return crate::packs::validate_pack_id(id).is_err() || !name.ends_with(".cur");
    }
    // Only recognized data assets are eligible for unsigned local repair.
    // Installing executable programs is outside this provider's authority.
    !matches!(
        Path::new(&path).extension().and_then(|ext| ext.to_str()),
        Some(
            "s3d"
                | "eqg"
                | "wld"
                | "dat"
                | "txt"
                | "xml"
                | "dds"
                | "tga"
                | "bmp"
                | "png"
                | "jpg"
                | "wav"
                | "mp3"
                | "xmi"
                | "eff"
                | "lit"
                | "zon"
                | "ter"
                | "mod"
                | "lay"
                | "emt"
        )
    )
}

enum Action {
    Match,
    Add,
    Keep,
    // A readable local edit left alone because replacement was not requested.
    KeepModified(&'static str),
    Skip(&'static str),
}

// Local manifests never authorize replacing custom maps, skins, settings
// or executables. Signed graphics and root text repairs are handled separately.
fn replaceable(entry: &Entry) -> bool {
    let path = entry.path.to_ascii_lowercase();
    entry.kind == Kind::Required
        && !protected(&path)
        && !path.split('/').any(|component| {
            matches!(
                component
                    .split(['.', '_', ' ', '-'])
                    .next()
                    .unwrap_or_default(),
                "maps"
                    | "uifiles"
                    | "graphics"
                    | "skins"
                    | "backup"
                    | "backups"
                    | "titanium"
                    | "account"
                    | "accounts"
                    | "cache"
                    | "character"
                    | "characters"
                    | "config"
                    | "credential"
                    | "credentials"
                    | "eqclient"
                    | "eqhost"
                    | "eqlog"
                    | "launcher"
                    | "log"
                    | "logs"
                    | "password"
                    | "passwords"
                    | "player"
                    | "players"
                    | "private"
                    | "profile"
                    | "profiles"
                    | "saved"
                    | "screenshot"
                    | "screenshots"
                    | "setting"
                    | "settings"
                    | "userdata"
                    | "user"
                    | "users"
            )
        })
        && (matches!(
            path.rsplit_once('.').map(|(_, ext)| ext),
            Some(
                "eqg"
                    | "s3d"
                    | "wld"
                    | "wav"
                    | "mp3"
                    | "dat"
                    | "xmi"
                    | "eff"
                    | "lit"
                    | "zon"
                    | "ter"
                    | "mod"
                    | "lay"
                    | "emt"
            )
        ) || ["_chr.txt", "_assets.txt", "_environmentemitters.txt"]
            .iter()
            .any(|suffix| {
                path.strip_suffix(suffix).is_some_and(|zone| {
                    !zone.is_empty() && zone.bytes().all(|b| b.is_ascii_alphanumeric())
                })
            }))
}

// A path may have multiple signed versions. Keep each size and digest
// paired with the original path, including during the final staged check.
type PackVersions<'a> = HashSet<(&'a str, u64, &'a str)>;

#[derive(Clone, Copy, Default)]
struct Replacements<'a> {
    damaged: bool,
    packs: Option<&'a PackVersions<'a>>,
    // Current signed catalog graphics, their stock counterparts and root
    // text assets. Ordinary donor repair never supplies this permission.
    signed_paths: Option<&'a HashSet<String>>,
}

impl Replacements<'_> {
    fn enabled(self) -> bool {
        self.damaged || self.packs.is_some_and(|files| !files.is_empty())
    }
}

fn target_candidate(
    target: &Root,
    entry: &Entry,
    control: &Control<'_>,
    rules: Option<&Rules>,
    replace: Replacements<'_>,
    server: &crate::titanium::profile::ServerFiles,
) -> (Action, Option<Fingerprint>) {
    let skip = |reason| (Action::Skip(reason), None);
    if crate::scan::local_setting(&entry.path) || server.disabled(&entry.path) {
        return (Action::Keep, None);
    }
    if let Some(owner) = server.get(&entry.path)
        && server.conflicts(entry)
    {
        // A valid server patch is healthy, even if the selected zone layer
        // contains a different file. A missing patch must never fall back to stock.
        if matches!(target.size(owner,false),Ok(Some(size)) if size==owner.size)
            && crate::fingerprint(&target.path.join(&owner.path), control)
                .is_ok_and(|f| f.sha256 == owner.sha256 && f.size == owner.size)
        {
            return (Action::Keep, None);
        }
        return skip("P99 file required, check the server files");
    }
    let installed = match target.size(entry, false) {
        Ok(size) => size,
        Err(e) if e.is::<std::io::Error>() => return skip("installation path is unreadable"),
        Err(_) => return skip("installation path contains a link or conflicting file type"),
    };
    if let Some(size) = installed {
        if crate::scan::preserve_existing(&entry.path) {
            return (Action::Keep, None);
        }
        const SIZE: &str = "installed size differs, file preserved";
        if size != entry.size && rules.is_none() && !replace.enabled() {
            return (Action::KeepModified(SIZE), None);
        }
        let Ok(actual) = crate::fingerprint(&target.path.join(&entry.path), control) else {
            return skip("installed file is unreadable, file preserved");
        };
        if actual.size == entry.size && actual.sha256 == entry.sha256 {
            return (Action::Match, None);
        }
        let (state, reason) = if actual.size == entry.size {
            (
                State::HashMismatch,
                "installed SHA-256 differs, file preserved",
            )
        } else {
            (State::SizeMismatch, SIZE)
        };
        if rules.is_some_and(|r| {
            r.allows(&Finding {
                path: entry.path.clone(),
                state,
                actual: Some(actual.clone()),
            })
        }) {
            return (Action::Keep, None);
        }
        let update = matches!(entry.kind, crate::Kind::Map | crate::Kind::Skin)
            && torrent::eligible(entry)
            && replace.packs.is_some_and(|known| {
                known.contains(&(entry.path.as_str(), actual.size, actual.sha256.as_str()))
            });
        let damaged = replace.damaged && replaceable(entry);
        let signed = replace.damaged
            && replace
                .signed_paths
                .is_some_and(|paths| paths.contains(&entry.path));
        if damaged && !signed && graphics::has_original(target, entry) {
            return skip("managed texture preserved, use the graphics controls");
        }
        if update || damaged || (signed && (entry.kind == Kind::Skin || torrent::root_text(entry)))
        {
            return (Action::Add, Some(actual));
        }
        if !replace.damaged {
            return (Action::KeepModified(reason), None);
        }
        return skip(reason);
    }
    if protected(&entry.path) {
        return skip("missing, protected path or unsupported file type");
    }
    (Action::Add, None)
}

fn donor_action(plan: &Plan, entry: &Entry, control: &Control<'_>) -> Action {
    let size = match plan.donor.size(entry, false) {
        Ok(Some(size)) => size,
        Ok(None) => return Action::Skip("missing from both installation and source"),
        Err(e) if e.is::<std::io::Error>() => {
            return Action::Skip("missing, source path is unreadable");
        }
        Err(_) => {
            return Action::Skip("missing, source path contains a link or conflicting file type");
        }
    };
    if check_mounts(&plan.target, entry).is_err() {
        return Action::Skip("missing, mount boundary or unverified destination");
    }
    if size != entry.size {
        return Action::Skip("missing, source size differs");
    }
    match crate::fingerprint(&plan.donor.path.join(&entry.path), control) {
        Err(_) => Action::Skip("missing, source file is unreadable"),
        Ok(actual) if actual.size != entry.size => Action::Skip("missing, source size differs"),
        Ok(actual) if actual.sha256 != entry.sha256 => {
            Action::Skip("missing, source SHA-256 differs")
        }
        Ok(_) => Action::Add,
    }
}

/// Inspect two existing directories without writing. An empty target is valid.
/// Only selected manifest files can be considered, never an entire directory.
pub fn preview(
    target: &Path,
    donor: &Path,
    selected: &Selection,
    control: &Control<'_>,
) -> Result<Plan> {
    preview_with_exceptions(target, donor, selected, control, None)
}

/// Suppress only explicitly allowed target differences. Never accept
/// exceptions when checking donors or verifying staged bytes.
pub fn preview_with_exceptions(
    target: &Path,
    donor: &Path,
    selected: &Selection,
    control: &Control<'_>,
    config: Option<&Path>,
) -> Result<Plan> {
    preview_impl(
        target,
        donor,
        selected,
        control,
        config,
        Replacements::default(),
    )
}

/// Also propose reviewed replacements for managed assets with verified donor
/// bytes. Show [Plan::replacements] before requesting explicit approval.
pub fn preview_with_replacements(
    target: &Path,
    donor: &Path,
    selected: &Selection,
    control: &Control<'_>,
    config: Option<&Path>,
) -> Result<Plan> {
    preview_impl(
        target,
        donor,
        selected,
        control,
        config,
        Replacements {
            damaged: true,
            ..Replacements::default()
        },
    )
}

fn load_rules(
    config: Option<&Path>,
    target: &Path,
    selected: &Selection,
    replace: bool,
) -> Result<Option<Rules>> {
    let loaded = config
        .map(|path| Rules::load(path, target, selected))
        .transpose();
    if replace {
        loaded.context("Cannot check allowed differences for replacement")
    } else {
        Ok(loaded.unwrap_or(None))
    }
}

fn preview_impl(
    target: &Path,
    donor: &Path,
    selected: &Selection,
    control: &Control<'_>,
    config: Option<&Path>,
    replace: Replacements<'_>,
) -> Result<Plan> {
    check_cancel(control)?;
    ensure!(
        !selected.revision.trim().is_empty()
            && !selected.generation.trim().is_empty()
            && !selected.files.is_empty(),
        "incomplete selection"
    );
    let target = Root::open(target).context("cannot open target")?;
    let rules = load_rules(config, &target.path, selected, replace.enabled())?;
    let donor = Root::open(donor).context("cannot open donor")?;
    ensure!(
        !target.contains(&donor)? && !donor.contains(&target)?,
        "target and donor overlap"
    );
    let mut plan = Plan {
        target,
        donor,
        additions: vec![],
        replacements: vec![],
        before: HashMap::new(),
        backup_bytes: 0,
        bytes: 0,
        unresolved: vec![],
        space_error: None,
        budgets: Vec::new(),
    };
    // A directly supplied selection must not authorize an excluded path,
    // including through an alternate spelling on a case-insensitive share.
    let server = crate::titanium::profile::ServerFiles::load(&plan.target.path)?;
    let mut paths = HashSet::new();
    for excluded in &selected.excluded {
        check_cancel(control)?;
        validate_path(excluded)?;
        paths.insert(excluded.to_ascii_lowercase());
    }
    for (i, entry) in selected.files.iter().enumerate() {
        check_cancel(control)?;
        validate_path(&entry.path)?;
        ensure!(
            paths.insert(entry.path.to_ascii_lowercase()),
            "duplicate or excluded selection path"
        );
        let (action, before) = target_candidate(
            &plan.target,
            entry,
            control,
            rules.as_ref(),
            replace,
            &server,
        );
        let decision = match action {
            Action::Add => donor_action(&plan, entry, control),
            other => other,
        };
        check_cancel(control)?;
        match decision {
            Action::Add => {
                plan.bytes = plan
                    .bytes
                    .checked_add(entry.size)
                    .context("plan size overflow")?;
                if let Some(original) = before {
                    plan.backup_bytes = plan
                        .backup_bytes
                        .checked_add(original.size)
                        .context("backup size overflow")?;
                    plan.before.insert(entry.path.clone(), original);
                    plan.replacements.push(entry.clone());
                } else {
                    plan.additions.push(entry.clone());
                }
            }
            Action::Keep | Action::Match => (),
            Action::Skip(why) if before.is_some() => plan.unresolved.push(format!(
                "{}: original preserved, {}",
                entry.path,
                why.strip_prefix("missing, ").unwrap_or(why)
            )),
            Action::KeepModified(why) | Action::Skip(why) => {
                plan.unresolved.push(format!("{}: {why}", entry.path))
            }
        }
        (control.progress)(i + 1, selected.files.len());
    }
    check_cancel(control)?;
    plan.donor
        .check()
        .context("source folder unavailable or changed during preview")?;
    plan.target.check()?;
    match recovery::budget(&plan) {
        Ok(budgets) => plan.budgets = budgets,
        Err(error) => plan.space_error = Some(format!("{error:#}")),
    }
    Ok(plan)
}

/// Bound reads to the expected file length and check cancellation within
/// large files. The source may have changed since preview.
fn copy_exact(
    mut input: impl Read,
    mut output: impl Write,
    mut left: u64,
    control: &Control<'_>,
) -> Result<()> {
    let mut buffer = vec![0; 128 * 1024];
    while left != 0 {
        check_cancel(control)?;
        let amount = left.min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..amount])?;
        output.write_all(&buffer[..amount])?;
        left -= amount as u64;
    }
    ensure!(input.read(&mut buffer[..1])? == 0, "source file grew");
    Ok(())
}

/// Commit only the operations in an explicitly approved plan. A plan from
/// [preview_with_replacements] requires approval of the exact replacements.
/// Earlier completed files remain verified after cancellation. Run [pending]
/// and preview again before retrying. Rescan the selection for a full report.
pub fn apply(plan: &Plan, control: &Control<'_>) -> Result<usize> {
    recovery::apply(plan, control)
}
