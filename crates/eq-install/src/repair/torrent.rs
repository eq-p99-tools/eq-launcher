//! Read-only torrent planning, independent of the transport. The caller
//! authenticates the catalog, obtains explicit approval **before** creating
//! a private stage or contacting peers, and requests only [Plan::additions].
//! Never point a torrent client at the game or share local scan results.
//!
//! After downloading, [staged] verifies the complete approved set through
//! the ordinary donor preview. Keep the temporary directory alive through
//! [super::apply]. As with donors, use trusted, quiescent local directories.
use super::{Action, Root, check_cancel, check_mounts, linked, load_rules, target_candidate};
use crate::{
    Control, Entry, Fingerprint, Kind, Selection, lock::Lock, manifest::validate_path, space,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

pub mod catalog;
#[cfg(test)]
mod map_tests;
pub mod remote;

use super::Replacements;

// An installation receipt still names stock maps when Titanium is using
// projected files. Only a reviewed map switch may restore those originals.
fn loose_map(file: &Entry) -> bool {
    file.path
        .split_once('/')
        .is_some_and(|(dir, name)| dir.eq_ignore_ascii_case("maps") && !name.contains('/'))
}

fn stock_maps_available(root: &Path) -> bool {
    matches!(super::maps::active_pack(root), Ok(None))
        && matches!(super::maps::pending(root), Ok(false))
}

fn check_maps(root: &Path, files: &[Entry]) -> Result<()> {
    ensure!(
        !files.iter().any(loose_map) || stock_maps_available(root),
        "Titanium map settings changed. Review Files & packs before repairing stock maps."
    );
    Ok(())
}

/// A verified donor plan can outlive the final torrent check. Hold the same
/// non-blocking locks as maps::apply across publication, in the same order.
pub(super) fn guard_maps<'a>(
    root: &Path,
    mut files: impl Iterator<Item = &'a Entry>,
) -> Result<Option<(Lock, Option<Lock>)>> {
    if !files.any(loose_map) {
        return Ok(None);
    }
    let gate = super::graphics::startup_lock(root)?;
    let graphics = super::graphics::launch_guard(root)?;
    ensure!(
        stock_maps_available(root),
        "Titanium map settings changed. Review Files & packs before repairing stock maps."
    );
    Ok(Some((gate, graphics)))
}

#[derive(Clone, Debug)]
pub struct Plan {
    target: Root,
    // The deepest existing ancestor is pinned even on first use when the
    // private preferences directory has not yet been created.
    base: Root,
    parent: PathBuf,
    approved: Selection,
    matched_components: HashSet<String>,
    // Keep the selected layer even when all its files already match and
    // there is nothing from this layer in the download queue.
    pub(super) server_component: Option<String>,
    replacements: Vec<Entry>,
    signed_paths: HashSet<String>,
    before: HashMap<String, Fingerprint>,
    backup_bytes: u64,
    bytes: u64,
    kept_modified: Vec<String>,
    unresolved: Vec<String>,
    budgets: Vec<space::VolumeBudget>,
    space_error: Option<String>,
}

/// A plain list can only defer an absent pack file. Only a reviewed repair
/// can also defer an exact previous fingerprint at the same installation.
#[derive(Clone, Copy)]
pub(super) enum Downloads<'a> {
    Missing(&'a [Entry]),
    Reviewed(&'a Plan),
}

impl<'a> Downloads<'a> {
    pub(super) fn entries(self) -> &'a [Entry] {
        match self {
            Self::Missing(files) => files,
            Self::Reviewed(plan) => plan.additions(),
        }
    }

    pub(super) fn previous(self, file: &Entry) -> Option<&'a Fingerprint> {
        match self {
            Self::Missing(_) => None,
            Self::Reviewed(plan) => plan.before.get(&file.path),
        }
    }

    pub(super) fn check_switch(
        self,
        root: &Root,
        destinations: impl Iterator<Item = impl AsRef<str>>,
    ) -> Result<()> {
        if let Self::Reviewed(plan) = self {
            ensure!(
                plan.target.identity == root.identity,
                "Installation changed since preview"
            );
        }
        let reserved: HashSet<_> = destinations
            .map(|path| path.as_ref().to_ascii_lowercase())
            .collect();
        for file in self.entries() {
            ensure!(
                !reserved.contains(&file.path.to_ascii_lowercase()),
                "A download overlaps the Titanium switch at {}. Review the selected packs.",
                file.path
            );
        }
        Ok(())
    }
}

impl Plan {
    /// Entire requested download set. Includes reviewed replacements only on
    /// a plan made by [preview_with_replacements], [preview_current] or [preview_combined].
    pub fn additions(&self) -> &[Entry] {
        &self.approved.files
    }

    /// Subset of [Self::additions] that replaces existing managed data.
    pub fn replacements(&self) -> &[Entry] {
        &self.replacements
    }

    /// At least one selected file in this component already had its exact
    /// expected bytes. Allowed changes and skipped settings do not count.
    pub fn has_match(&self, component: &str) -> bool {
        self.matched_components.contains(component)
    }

    /// Original bytes retained after publication.
    pub fn backup_bytes(&self) -> u64 {
        self.backup_bytes
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Modified paths left unchanged by the user's choice of repair scope.
    pub fn kept_modified(&self) -> &[String] {
        &self.kept_modified
    }

    /// Requested repairs we cannot safely perform, with reasons.
    pub fn unresolved(&self) -> &[String] {
        &self.unresolved
    }

    pub fn budgets(&self) -> &[space::VolumeBudget] {
        &self.budgets
    }

    pub fn space_error(&self) -> Option<&str> {
        self.space_error.as_deref()
    }

    pub fn staging_parent(&self) -> &Path {
        &self.parent
    }

    // A new, empty stage and all its files coexist with the destination.
    // Charge each relative directory once per copy, conservatively including
    // existing target directories. Transport-specific extra files or piece
    // buffers on disk must be budgeted separately by the transport.
    fn budget(&self) -> Result<Vec<space::VolumeBudget>> {
        self.budget_for(None)
    }

    /// The files staged by previous layers already occupy disk. Reserve the
    /// outstanding scratch bytes plus the entire final publication.
    pub fn recheck_layer(&self, remaining: &HashSet<&str>) -> Result<()> {
        self.target.check()?;
        self.base.check()?;
        check_maps(&self.target.path, self.additions())?;
        self.budget_for(Some(remaining))?;
        Ok(())
    }

    /// Authenticate the publisher portion of a mixed stage before asking
    /// peers for the remaining files. A fallback must have an empty slot.
    pub fn check_publisher_stage(
        &self,
        stage: &Path,
        pending: &[Entry],
        control: &Control<'_>,
    ) -> Result<()> {
        self.check_paths()?;
        let parent = Root::open(self.staging_parent())?;
        let stage = Root::open(stage)?;
        ensure!(
            stage.path.parent() == Some(parent.path.as_path())
                && !self.target.contains(&stage)?
                && !stage.contains(&self.target)?,
            "Expected the private pack staging folder"
        );
        let mut rest: HashMap<_, _> = pending.iter().map(|e| (&e.path, e)).collect();
        ensure!(rest.len() == pending.len(), "Duplicate remaining pack file");
        for file in self.additions() {
            check_cancel(control)?;
            check_mounts(&stage, file)?;
            let size = stage.size(file, false)?;
            if let Some(expected) = rest.remove(&file.path) {
                ensure!(
                    file == expected && size.is_none(),
                    "Conflicting torrent destination"
                );
            } else {
                ensure!(size == Some(file.size), "Missing staged publisher file");
                let path = stage.path.join(&file.path);
                #[cfg(windows)]
                ensure!(
                    winapi_util::file::information(&fs::File::open(&path)?)?.number_of_links() == 1,
                    "Linked publisher file"
                );
                #[cfg(unix)]
                ensure!(
                    std::os::unix::fs::MetadataExt::nlink(&fs::symlink_metadata(&path)?) == 1,
                    "Linked publisher file"
                );
                let actual = crate::fingerprint(&path, control)?;
                ensure!(
                    actual.size == file.size && actual.sha256 == file.sha256,
                    "Staged publisher file changed"
                );
            }
        }
        ensure!(rest.is_empty(), "Unexpected torrent file");
        self.recheck_layer(&pending.iter().map(|e| e.path.as_str()).collect())
    }

    /// Recheck the shared directory after peer transfer, just before moving
    /// completed files into it. Never follow newly introduced links.
    pub fn prepare_torrent_slots(
        &self,
        stage: &Path,
        pending: &[Entry],
        control: &Control<'_>,
    ) -> Result<()> {
        let parent = Root::open(self.staging_parent())?;
        let stage = Root::open(stage)?;
        ensure!(
            stage.path.parent() == Some(parent.path.as_path())
                && !self.target.contains(&stage)?
                && !stage.contains(&self.target)?,
            "Unexpected torrent staging folder"
        );
        let mut approved: HashMap<_, _> = self.additions().iter().map(|e| (&e.path, e)).collect();
        for file in pending {
            check_cancel(control)?;
            ensure!(
                approved.remove(&file.path) == Some(file),
                "Unapproved torrent file"
            );
            check_mounts(&stage, file)?;
            ensure!(
                stage.size(file, true)?.is_none(),
                "Torrent destination already exists"
            );
        }
        Ok(())
    }

    fn budget_for(&self, remaining: Option<&HashSet<&str>>) -> Result<Vec<space::VolumeBudget>> {
        if self.additions().is_empty() {
            return Ok(Vec::new());
        }
        let mut cost = space::Plan::default();
        let mut dirs = HashSet::new();
        let allocation = |root: &Root, bytes| space::Allocation {
            directory: root.path.clone(),
            bytes,
            present: 0,
        };
        for entry in self.additions() {
            if remaining.is_none_or(|paths| paths.contains(entry.path.as_str())) {
                cost.scratch.push(allocation(&self.base, entry.size));
            }
            cost.additions.push(allocation(&self.target, entry.size));
            for (end, _) in entry.path.match_indices('/') {
                dirs.insert(&entry.path[..end]);
            }
        }
        for _ in dirs {
            cost.scratch.push(allocation(&self.base, 0));
            cost.additions.push(allocation(&self.target, 0));
        }
        let missing = self
            .parent
            .strip_prefix(&self.base.path)?
            .components()
            .count();
        for _ in 0..=missing {
            cost.scratch.push(allocation(&self.base, 0));
        }
        super::recovery::reserve(
            &mut cost,
            &self.target,
            self.additions().iter().cloned(),
            &self.before,
        )?;
        space::check(&cost)
    }

    fn check_paths(&self) -> Result<()> {
        ensure!(
            !self.additions().is_empty(),
            "No eligible files to download"
        );
        if let Some(error) = self.space_error() {
            anyhow::bail!("{error}. Preview again after freeing space.");
        }
        self.target.check()?;
        self.base.check()?;
        check_maps(&self.target.path, self.additions())?;
        let server = crate::titanium::profile::ServerFiles::load(&self.target.path)?;
        for entry in self.additions() {
            ensure!(
                !server.conflicts(entry),
                "P99 server files changed. Preview repair again."
            );
            check_mounts(&self.target, entry)?;
            ensure!(
                self.target.size(entry, false)? == self.before.get(&entry.path).map(|fp| fp.size),
                "Installation changed since preview. Check files again."
            );
        }
        Ok(())
    }

    /// Repeat the pre-download checks without writing or reserving space.
    pub fn recheck(&self) -> Result<()> {
        self.check_paths()?;
        let (base, _) = locate(&self.parent)?;
        ensure!(
            self.base.identity == base.identity,
            "Staging parent changed since preview"
        );
        self.budget()?;
        Ok(())
    }

    /// Only after approval. Parent creation refuses concurrent replacements.
    pub fn create_stage(&self) -> Result<Stage> {
        self.recheck()?;
        let mut path = self.base.path.clone();
        for part in self.parent.strip_prefix(&self.base.path)?.components() {
            path.push(part);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(&path)?;
            }
            #[cfg(not(unix))]
            fs::create_dir(&path)?;
        }
        let parent = Root::open(&path)?;
        ensure!(
            !self.target.contains(&parent)?,
            "Cannot stage inside the game folder"
        );
        let in_use = Lock::shared_waiting(stages_lock(&parent.path)?)?;
        let mut temp = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = temp
            .prefix(STAGE)
            .rand_bytes(STAGE_SUFFIX)
            .tempdir_in(&parent.path)?;
        Ok(Stage {
            dir,
            _in_use: in_use,
        })
    }
}

const STAGE: &str = ".eq-launcher-torrent-";
const STAGE_SUFFIX: usize = 6;

/// A private folder for downloads. Dropping this value deletes it.
pub struct Stage {
    dir: tempfile::TempDir,
    // Declared last: the folder is gone before the lock is released.
    _in_use: Lock,
}

impl Stage {
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// Shared by every launcher that has a [Stage] in this folder. The file lies beside the folder,
/// so that an idle staging folder is empty.
fn stages_lock(parent: &Path) -> std::io::Result<fs::File> {
    let path = parent.with_added_extension("lock");
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() || linked(&meta) => {
            return Err(std::io::Error::other("Unsafe staging lock"));
        }
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

/// Delete the stages of launchers that ended without doing so, as in a crash or a power
/// failure. Nobody would use them again, and they can hold several gigabytes. Does nothing
/// while another launcher is downloading.
pub fn remove_abandoned_stages(parent: &Path) -> Result<()> {
    // Require the same link-free parent and lock path as create_stage.
    let (root, path) = locate(parent)?;
    if root.path != path {
        return Ok(());
    }
    let _lock = match Lock::exclusive(stages_lock(&root.path)?) {
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        locked => locked?,
    };
    root.check()?;
    for item in fs::read_dir(&root.path)? {
        let item = item?;
        let name = item.file_name();
        let Some(suffix) = name.to_str().and_then(|s| s.strip_prefix(STAGE)) else {
            continue;
        };
        if suffix.len() != STAGE_SUFFIX || !suffix.bytes().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        let meta = fs::symlink_metadata(item.path())?;
        if meta.is_dir() && !linked(&meta) {
            root.check()?;
            fs::remove_dir_all(item.path())?;
        }
    }
    Ok(())
}

// Find the volume on which a private directory would be created. Do not
// follow a link to probe a deeper path, even if the link is dangling.
fn locate(parent: &Path) -> Result<(Root, PathBuf)> {
    ensure!(
        !parent.as_os_str().is_empty()
            && !parent.components().any(|part| part == Component::ParentDir),
        "Invalid staging parent"
    );
    let path = std::path::absolute(parent)?;
    let mut existing = None;
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(part) {
            Ok(meta) => {
                ensure!(meta.is_dir() && !linked(&meta), "Unsafe staging directory");
                existing = Some(part);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    let ancestor = existing.context("Missing staging volume")?;
    let base = Root::open(ancestor)?;
    let mut resolved = base.path.clone();
    for part in path.strip_prefix(ancestor)?.components() {
        validate_path(
            part.as_os_str()
                .to_str()
                .context("Invalid staging folder name")?,
        )?;
        resolved.push(part);
    }
    Ok((base, resolved))
}

// Check direct API inputs too. Reject ambiguous file/directory spellings
// before the transport can materialize any part of a download.
fn validate(files: &[Entry], mut cancelled: impl FnMut() -> Result<()>) -> Result<()> {
    let mut paths = HashMap::new();
    for file in files {
        cancelled()?;
        validate_path(&file.path)?;
        ensure!(
            file.sha256.len() == 64
                && file
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "Invalid file checksum"
        );
        for (end, _) in file.path.match_indices('/') {
            let dir = &file.path[..end];
            let stored = paths.entry(dir.to_ascii_lowercase()).or_insert(Some(dir));
            ensure!(*stored == Some(dir), "Conflicting directory paths");
        }
        ensure!(
            paths.insert(file.path.to_ascii_lowercase(), None).is_none(),
            "Duplicate or conflicting file paths"
        );
    }
    Ok(())
}

// Bound the kinds of data the catalog can describe. The publisher reviews
// suspicious names. The launcher checks the exact catalog path and bytes.
pub(crate) fn eligible(file: &Entry) -> bool {
    if file.path.len() > 4096 || super::protected(&file.path) {
        return false;
    }
    let path = file.path.to_ascii_lowercase();
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() > 32
        || parts.iter().any(|part| {
            *part == "titanium.stock"
                || matches!(
                    part.split('.').next().unwrap_or_default(),
                    "account"
                        | "accounts"
                        | "config"
                        | "credential"
                        | "credentials"
                        | "eqclient"
                        | "eqhost"
                        | "eqhosts"
                        | "eqlog"
                        | "password"
                        | "passwords"
                        | "setting"
                        | "settings"
                )
        })
    {
        return false;
    }
    let Some((_, ext)) = path.rsplit_once('.') else {
        return false;
    };
    let map_name = |name: &str| {
        name.strip_suffix(".txt").is_some_and(|stem| {
            stem.starts_with(|c: char| c.is_ascii_alphanumeric())
                && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    };
    match (parts.as_slice(), &file.kind) {
        (["maps", name], Kind::Map) => map_name(name),
        (["maps", "packs", id, name], Kind::Map) => {
            map_name(name) && crate::packs::validate_pack_id(id).is_ok()
        }
        (["uifiles", _, _, ..], Kind::Skin) => {
            matches!(ext, "xml" | "dds" | "png" | "bmp" | "tga" | "jpg")
        }
        (["graphics", "packs", id, _, ..], Kind::Skin) => {
            matches!(ext, "dds" | "png" | "bmp" | "s3d")
                && crate::packs::validate_pack_id(id).is_ok()
        }
        (["cursors", ..], _) => crate::manifest::is_cursor(file),
        (["maps" | "uifiles" | "graphics", ..], _) => false,
        (_, Kind::Required) => ext != "xml" && (ext != "txt" || parts.len() == 1),
        _ => false,
    }
}

/// Only selected data assets whose path, size and SHA-256 match the
/// independently verified inventory can be requested. No filesystem writes,
/// tracker announcements, network requests or automatic content sharing.
pub fn preview(
    target: &Path,
    staging_parent: &Path,
    selected: &Selection,
    available: &[Entry],
    control: &Control<'_>,
    config: Option<&Path>,
) -> Result<Plan> {
    preview_impl(
        target,
        staging_parent,
        selected,
        Sources::torrent_only(available),
        control,
        config,
        Replacements::default(),
    )
}

/// Propose downloads for missing and damaged managed files. Obtain explicit
/// approval for all replacements before starting a transfer.
pub fn preview_with_replacements(
    target: &Path,
    staging_parent: &Path,
    selected: &Selection,
    available: &[Entry],
    control: &Control<'_>,
    config: Option<&Path>,
) -> Result<Plan> {
    preview_impl(
        target,
        staging_parent,
        selected,
        Sources::torrent_only(available),
        control,
        config,
        Replacements {
            damaged: true,
            ..Replacements::default()
        },
    )
}

/// Compare selected assets with the current authenticated catalog. The previous
/// signed pack fingerprints can only identify existing, unmodified files.
/// They never supply a download URL or authorize a different destination.
pub fn preview_current(
    target: &Path,
    staging_parent: &Path,
    selected: &Selection,
    available: &[Entry],
    control: &Control<'_>,
    config: Option<&Path>,
    options: UpdateOptions<'_>,
) -> Result<Plan> {
    preview_combined(
        target,
        staging_parent,
        selected,
        Sources::torrent_only(available),
        control,
        config,
        options,
    )
}

/// A completed scan may keep a previously verified file out of a download.
/// It can never authorize an addition, replacement, or a staged file.
#[derive(Debug)]
pub struct VerifiedFiles {
    root: Root,
    revision: String,
    entries: HashMap<String, Entry>,
}

impl VerifiedFiles {
    pub fn from_scan(root: &Path, selected: &Selection, report: &crate::Report) -> Result<Self> {
        ensure!(report.revision == selected.revision, "File list changed");
        let good: HashSet<_> = report
            .findings
            .iter()
            .filter(|f| f.state == crate::State::Verified)
            .map(|f| f.path.as_str())
            .collect();
        Ok(Self {
            root: Root::open(root)?,
            revision: selected.revision.clone(),
            entries: selected
                .files
                .iter()
                .filter(|e| good.contains(e.path.as_str()))
                .map(|e| (e.path.clone(), e.clone()))
                .collect(),
        })
    }
}

/// Independently authenticated inventories. The caller must bind publisher
/// entries to their verified pack sources before requesting a preview.
pub struct Sources<'a> {
    pub torrents: &'a [Entry],
    pub publisher: &'a [Entry],
    pub verified: Option<&'a VerifiedFiles>,
}

impl<'a> Sources<'a> {
    pub(super) fn torrent_only(torrents: &'a [Entry]) -> Self {
        Self {
            torrents,
            publisher: &[],
            verified: None,
        }
    }
}

/// Plan missing publisher pack files and torrent repairs in one pass.
/// Only a signed texture add-on can replace an edit without a torrent.
pub fn preview_combined(
    target: &Path,
    staging_parent: &Path,
    selected: &Selection,
    sources: Sources<'_>,
    control: &Control<'_>,
    config: Option<&Path>,
    options: UpdateOptions<'_>,
) -> Result<Plan> {
    let signed_paths = match options.signed {
        Some(release) if options.include_damaged => {
            release.recheck(control)?;
            let mut paths = signed_replacements(release.catalog(), sources.torrents)?;
            if sources
                .publisher
                .iter()
                .any(|e| graphics_source(e).is_some())
            {
                paths.extend(signed_overlay_paths(release, sources.publisher)?);
            }
            Some(paths)
        }
        _ => None,
    };
    let packs = options
        .previous
        .iter()
        .filter(|file| matches!(file.kind, Kind::Map | Kind::Skin) && eligible(file))
        .map(|file| (file.path.as_str(), file.size, file.sha256.as_str()))
        .collect();
    let selected = match options.signed {
        Some(release) => {
            crate::manifest::detect::protect_managed_graphics(target, release.manifest(), selected)?
        }
        None => std::borrow::Cow::Borrowed(selected),
    };
    preview_impl(
        target,
        staging_parent,
        &selected,
        sources,
        control,
        config,
        Replacements {
            damaged: options.include_damaged,
            packs: Some(&packs),
            signed_paths: signed_paths.as_ref(),
        },
    )
}

pub struct UpdateOptions<'a> {
    /// Required to replace unknown edits to graphics or arbitrary root text. A previous pack
    /// fingerprint or caller-supplied inventory cannot grant this permission.
    pub signed: Option<&'a crate::trust::data::Release>,
    pub previous: &'a [Entry],
    pub include_damaged: bool,
}

/// A hint for the scan screen only. The repair preview must still check
/// the authenticated catalog, installed bytes, user rules and managed files.
pub fn can_offer_replacement(file: &Entry, signed: bool) -> bool {
    eligible(file)
        && (super::replaceable(file)
            || (signed && (graphics_source(file).is_some() || root_text(file))))
}

pub(super) fn root_text(file: &Entry) -> bool {
    file.kind == Kind::Required
        && !file.path.contains('/')
        && file.path.to_ascii_lowercase().ends_with(".txt")
}

fn graphics_source(file: &Entry) -> Option<&str> {
    let (id, relative) = file.path.strip_prefix("graphics/packs/")?.split_once('/')?;
    (file.kind == Kind::Skin && id == file.component && crate::packs::validate_pack_id(id).is_ok())
        .then_some(relative)
}

// A caller-supplied publisher list alone cannot grant replacement rights.
// Bind each ZIP member to the exact signed path, component, kind and bytes.
pub(crate) fn signed_overlay_paths(
    release: &crate::trust::data::Release,
    publisher: &[Entry],
) -> Result<HashSet<String>> {
    Ok(overlay_replacements(
        crate::manifest::overlay_files(release.manifest())?,
        publisher,
    ))
}

fn overlay_replacements(signed: Vec<Entry>, publisher: &[Entry]) -> HashSet<String> {
    let requested: HashMap<_, _> = publisher.iter().map(|e| (&e.path, e)).collect();
    signed
        .into_iter()
        .filter(|e| {
            requested.get(&e.path) == Some(&e) && graphics_source(e).is_some() && eligible(e)
        })
        .map(|e| e.path)
        .collect()
}

#[test]
fn mixed_stage_accepts_only_verified_publishers_and_empty_torrent_slots() -> Result<()> {
    let game = tempfile::tempdir()?;
    let base = tempfile::tempdir()?;
    let control = Control {
        cancel: &false.into(),
        progress: &|_, _| {},
    };
    let files: Vec<_> = ["first.bmp", "second.bmp"]
        .into_iter()
        .map(|name| Entry {
            path: format!("graphics/packs/detail/example.s3d/{name}"),
            component: "detail".into(),
            kind: Kind::Skin,
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        })
        .collect();
    let selected = Selection {
        revision: "test".into(),
        generation: "test".into(),
        files,
        excluded: vec![],
    };
    let plan = preview(
        game.path(),
        base.path(),
        &selected,
        &selected.files,
        &control,
        None,
    )?;
    let stage = plan.create_stage()?;
    let pending = &selected.files[1..];
    let first = stage.path().join(&selected.files[0].path);
    let second = stage.path().join(&selected.files[1].path);
    fs::create_dir_all(first.parent().unwrap())?;
    let check = || plan.check_publisher_stage(stage.path(), pending, &control);
    assert!(check().is_err());
    fs::write(&first, b"bad")?;
    assert!(check().is_err());
    fs::write(&first, b"abc")?;
    check()?;
    fs::write(&second, b"old")?;
    assert!(check().is_err());
    assert_eq!(fs::read(&second)?, b"old");
    assert_eq!(game.path().read_dir()?.count(), 0);
    Ok(())
}

#[test]
fn overlay_edits_require_the_exact_signed_entry_and_explicit_approval() -> Result<()> {
    let target = tempfile::tempdir()?;
    let staging = tempfile::tempdir()?;
    let file = Entry {
        component: "example".into(),
        kind: Kind::Skin,
        path: "graphics/packs/example/zone.s3d/file.bmp".into(),
        size: 3,
        sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
    };
    let selected = Selection {
        revision: "test".into(),
        generation: "test".into(),
        files: vec![file.clone()],
        excluded: vec![],
    };
    let dest = target.path().join(&file.path);
    fs::create_dir_all(dest.parent().unwrap())?;
    fs::write(&dest, b"old")?;
    let control = Control {
        cancel: &false.into(),
        progress: &|_, _| {},
    };
    let preview = |signed: Vec<Entry>, damaged| {
        let paths = overlay_replacements(signed, &selected.files);
        preview_impl(
            target.path(),
            staging.path(),
            &selected,
            Sources {
                torrents: &[],
                publisher: &selected.files,
                verified: None,
            },
            &control,
            None,
            Replacements {
                damaged,
                packs: None,
                signed_paths: Some(&paths),
            },
        )
    };
    let mut forged = file.clone();
    forged.sha256 = "a".repeat(64);
    assert!(preview(vec![forged], true)?.additions().is_empty());
    assert!(preview(vec![], true)?.additions().is_empty());
    assert!(
        preview(selected.files.clone(), false)?
            .additions()
            .is_empty()
    );
    let plan = preview(selected.files.clone(), true)?;
    assert_eq!(plan.replacements(), selected.files);
    assert_eq!(plan.backup_bytes(), 3);
    assert_eq!(fs::read(&dest)?, b"old");
    let stage = plan.create_stage()?;
    let path = stage.path().join(&file.path);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, b"bad")?;
    assert!(staged(&plan, stage.path(), &control).is_err());
    fs::write(&path, b"abc")?;
    fs::write(&dest, b"new")?;
    assert!(staged(&plan, stage.path(), &control).is_err());
    fs::write(&dest, b"old")?;
    let verified = staged(&plan, stage.path(), &control)?;
    super::apply(&verified, &control)?;
    assert_eq!(fs::read(&dest)?, b"abc");
    Ok(())
}

pub(super) fn signed_replacements(signed: &[u8], available: &[Entry]) -> Result<HashSet<String>> {
    ensure!(
        catalog::parse(signed)?.available() == available,
        "Repair inventory differs from the signed catalog"
    );
    let mut paths = HashSet::new();
    for file in available {
        if root_text(file) {
            paths.insert(file.path.clone());
        } else if let Some(relative) = graphics_source(file) {
            paths.insert(file.path.clone());
            if !relative.contains('/') {
                paths.insert(relative.to_owned());
            }
        }
    }
    Ok(paths)
}

pub(super) fn preview_impl(
    target: &Path,
    staging_parent: &Path,
    selected: &Selection,
    sources: Sources<'_>,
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
    validate(&selected.files, || check_cancel(control))?;
    validate(sources.torrents, || check_cancel(control))?;
    validate(sources.publisher, || check_cancel(control))?;
    let publisher: HashMap<_, _> = sources
        .publisher
        .iter()
        .filter(|file| match file.kind {
            Kind::Map => file.path.starts_with("maps/packs/"),
            Kind::Skin => {
                crate::manifest::is_cursor(file)
                    || file.path.starts_with("graphics/packs/")
                    || file
                        .path
                        .strip_prefix("uifiles/")
                        .and_then(|rest| rest.split_once('/'))
                        .is_some_and(|(skin, _)| !skin.eq_ignore_ascii_case("default"))
            }
            _ => false,
        })
        .map(|file| (file.path.as_str(), file))
        .collect();
    let catalog: HashMap<_, _> = sources
        .torrents
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    // Recognize active variants even on installations predating backups.
    // When signed repair can replace managed textures, also protect previous
    // signed versions that may still be active on the root.
    let history = replace.packs.filter(|_| replace.signed_paths.is_some());
    let textures: HashSet<_> = sources
        .torrents
        .iter()
        .chain(sources.publisher)
        .filter(|entry| entry.kind == Kind::Skin && eligible(entry))
        .map(|entry| (entry.path.as_str(), entry.size, entry.sha256.as_str()))
        .chain(history.into_iter().flatten().copied())
        .filter_map(|(path, size, sha)| {
            let (_, relative) = path.strip_prefix("graphics/packs/")?.split_once('/')?;
            Some((relative.to_ascii_lowercase(), size, sha))
        })
        .collect();
    let target = Root::open(target).context("Cannot open installation")?;
    let (base, parent) = locate(staging_parent)?;
    ensure!(
        !target.contains(&base)?,
        "Cannot stage inside the game folder"
    );
    let rules = load_rules(config, &target.path, selected, replace.enabled())?;
    let server = crate::titanium::profile::ServerFiles::load(&target.path)?;
    let verified = sources
        .verified
        .filter(|scan| scan.root.identity == target.identity && scan.revision == selected.revision);
    let protect_maps = selected.files.iter().any(loose_map) && !stock_maps_available(&target.path);
    let mut replacements = Vec::new();
    let mut signed_paths = HashSet::new();
    let mut before = HashMap::new();
    let mut backup_bytes = 0u64;
    let excluded: HashSet<_> = selected
        .excluded
        .iter()
        .map(|path| path.to_ascii_lowercase())
        .collect();
    let mut additions = Vec::new();
    let mut matched_components = HashSet::new();
    let mut kept_modified = Vec::new();
    let mut unresolved = Vec::new();
    let mut bytes = 0_u64;
    for (i, file) in selected.files.iter().enumerate() {
        check_cancel(control)?;
        ensure!(
            !excluded.contains(&file.path.to_ascii_lowercase()),
            "Excluded repair path"
        );
        // Keep the same scan snapshot for intact files. Missing paths, links,
        // changed sizes, server overrides and potential writes use the full
        // planner. The apply path still verifies every destination it touches.
        let (action, previous) = if verified
            .is_some_and(|scan| scan.entries.get(&file.path) == Some(file))
            && !server.disabled(&file.path)
            && !server.conflicts(file)
            && matches!(target.size(file, false), Ok(Some(size)) if size == file.size)
        {
            (Action::Match, None)
        } else {
            target_candidate(&target, file, control, rules.as_ref(), replace, &server)
        };
        let torrent = catalog.get(file.path.as_str());
        let covered = torrent.is_some_and(|item| {
            item.kind == file.kind && item.size == file.size && item.sha256 == file.sha256
        });
        // A modified publisher-only texture is eligible only after the
        // signed overlay check. Never fall back from a mismatched torrent.
        let signed_overlay = replace.damaged
            && torrent.is_none()
            && graphics_source(file).is_some()
            && replace
                .signed_paths
                .is_some_and(|paths| paths.contains(&file.path));
        let via_publisher = publisher.get(file.path.as_str()).copied() == Some(file)
            && (previous.is_none() || signed_overlay);
        let decision = match action {
            Action::Add if protect_maps && loose_map(file) => {
                Action::Skip("stock maps reserved for a Titanium map switch")
            }
            Action::Add
                if file.kind == Kind::Required
                    // A selected server replacement wins even when an older
                    // graphics pack is still installed at its destination.
                    && !crate::manifest::p99_version(&file.component)
                    && previous.as_ref().is_some_and(|actual| {
                        textures.contains(&(
                            file.path.to_ascii_lowercase(),
                            actual.size,
                            actual.sha256.as_str(),
                        ))
                    }) =>
            {
                Action::Skip("active graphics pack preserved")
            }
            Action::Add if !eligible(file) => Action::Skip("missing, excluded from torrent repair"),
            Action::Add if !covered && !via_publisher => {
                Action::Skip("missing, no matching torrent file")
            }
            Action::Add if check_mounts(&target, file).is_err() => {
                Action::Skip("missing, mount boundary or unverified destination")
            }
            other => other,
        };
        check_cancel(control)?;
        match decision {
            Action::Add => {
                bytes = bytes.checked_add(file.size).context("plan size overflow")?;
                if let Some(original) = previous {
                    if replace
                        .signed_paths
                        .is_some_and(|paths| paths.contains(&file.path))
                    {
                        signed_paths.insert(file.path.clone());
                    }
                    backup_bytes = backup_bytes
                        .checked_add(original.size)
                        .context("backup size overflow")?;
                    before.insert(file.path.clone(), original);
                    replacements.push(file.clone());
                }
                additions.push(file.clone());
            }
            Action::KeepModified(_) => kept_modified.push(file.path.clone()),
            Action::Skip(reason) if previous.is_some() => unresolved.push(format!(
                "{}: original preserved, {}",
                file.path,
                reason.strip_prefix("missing, ").unwrap_or(reason)
            )),
            Action::Skip(reason) => unresolved.push(format!("{}: {reason}", file.path)),
            Action::Keep => {}
            Action::Match => {
                matched_components.insert(file.component.clone());
            }
        }
        (control.progress)(i + 1, selected.files.len());
    }
    check_cancel(control)?;
    let mut plan = Plan {
        target,
        base,
        parent,
        matched_components,
        server_component: selected
            .files
            .iter()
            .find(|e| crate::manifest::p99_version(&e.component))
            .map(|e| e.component.clone()),
        approved: Selection {
            revision: selected.revision.clone(),
            generation: selected.generation.clone(),
            files: additions,
            excluded: vec![],
        },
        bytes,
        before,
        replacements,
        signed_paths,
        backup_bytes,
        kept_modified,
        unresolved,
        budgets: Vec::new(),
        space_error: None,
    };
    match plan.budget() {
        Ok(budgets) => plan.budgets = budgets,
        Err(err) => plan.space_error = Some(format!("{err:#}")),
    }
    Ok(plan)
}

/// Convert staged content to a normal, verified donor plan. A partial or
/// stale download must be reviewed again. No exceptions apply to the stage.
pub fn staged(plan: &Plan, staged_root: &Path, control: &Control<'_>) -> Result<super::Plan> {
    check_cancel(control)?;
    plan.check_paths()?;
    let parent = Root::open(plan.staging_parent())?;
    let stage = Root::open(staged_root)?;
    ensure!(
        parent.identity != stage.identity
            && parent.contains(&stage)?
            && !plan.target.contains(&stage)?
            && !stage.contains(&plan.target)?,
        "Expected a separate private staging folder"
    );
    for entry in plan.additions() {
        check_cancel(control)?;
        check_mounts(&stage, entry)?;
    }
    // Only the exact bytes approved for each path remain eligible now.
    let approved = plan
        .before
        .iter()
        .map(|(path, fp)| (path.as_str(), fp.size, fp.sha256.as_str()))
        .collect();
    let verified = super::preview_impl(
        &plan.target.path,
        &stage.path,
        &plan.approved,
        control,
        None,
        Replacements {
            damaged: !plan.before.is_empty(),
            packs: Some(&approved),
            signed_paths: Some(&plan.signed_paths),
        },
    )?;
    // A same-length edit, or an addition becoming a replacement, changes
    // what was approved even if the downloaded bytes are entirely valid.
    let missing = plan
        .additions()
        .iter()
        .filter(|f| !plan.before.contains_key(&f.path));
    ensure!(
        verified.target.identity == plan.target.identity
            && verified.donor.identity == stage.identity
            && verified.before == plan.before
            && verified.replacements() == plan.replacements()
            && verified.additions().iter().eq(missing),
        "Staged files or installation differ from the approved repair. Preview again."
    );
    Ok(verified)
}
