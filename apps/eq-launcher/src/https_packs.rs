//! One approved selection, private stage and verified install for both download sources.
use crate::file_groups::{FileGroup, file_groups};
use crate::torrents::Bundle;
use anyhow::{Context, Result, ensure};
use eq_install::{
    Control, Entry, Selection,
    manifest::{self, Archive},
    repair::{self, torrent},
    space::{self, Allocation, VolumeBudget},
    transfers::{self, Settings},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

#[derive(Debug)]
pub struct Preview {
    pub include_ma: bool,
    pub plan: torrent::Plan,
    pub file_groups: Vec<FileGroup>,
    pub titanium: Option<Box<crate::pack_change::Plan>>,
    pub downloads: Vec<(String, u64)>,
    pub torrent_downloads: Vec<(String, u64)>,
    pub peer: Option<std::net::SocketAddr>,
    torrent_files: Vec<Entry>,
    bundle: Bundle,
    batches: Vec<Batch>,
    fallback: Fallback,
    download_bytes: u64,
    pub(super) settings: Settings,
    base: PathBuf,
    budgets: Vec<VolumeBudget>,
    space_error: Option<String>,
}

#[derive(Debug)]
enum Batch {
    Zip(Archive, Vec<Entry>),
    File(String, Entry),
    CachedCursor(Entry),
}

/// A ZIP is all-or-nothing. Only offer the alternative when the same
/// signed catalog authenticates every approved member of that batch.
#[derive(Default, Debug, PartialEq, Eq)]
struct Fallback {
    batches: HashSet<usize>,
}

impl Fallback {
    fn new(batches: &[Batch], catalog: &[Entry], signed: bool) -> Self {
        let mut fallback = Self::default();
        if signed && !batches.is_empty() {
            let exact: HashMap<_, _> = catalog.iter().map(|e| (&e.path, e)).collect();
            for (i, batch) in batches.iter().enumerate() {
                if matches!(batch, Batch::CachedCursor(_)) {
                    continue;
                }
                if batch
                    .entries()
                    .iter()
                    .all(|e| exact.get(&e.path) == Some(&e))
                {
                    fallback.batches.insert(i);
                }
            }
        }
        fallback
    }

    fn use_alternative(
        &self,
        index: usize,
        result: Result<()>,
        control: &Control<'_>,
    ) -> Result<bool> {
        ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
        match result {
            Ok(()) => Ok(false),
            Err(e)
                if self.batches.contains(&index)
                    && e.is::<eq_install::pack_download::Unavailable>() =>
            {
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }
}

impl Batch {
    fn entries(&self) -> &[Entry] {
        match self {
            Self::Zip(_, entries) => entries,
            Self::File(_, entry) | Self::CachedCursor(entry) => std::slice::from_ref(entry),
        }
    }

    fn size(&self) -> u64 {
        match self {
            Self::Zip(archive, _) => archive.size,
            Self::File(_, entry) => entry.size,
            Self::CachedCursor(_) => 0,
        }
    }

    fn stage(&self, stage: &Path, settings: Settings, control: &Control<'_>) -> Result<()> {
        match self {
            Self::Zip(archive, entries) => {
                eq_install::pack_download::stage(archive, entries, stage, settings, control)
            }
            Self::CachedCursor(entry) => {
                eq_install::pack_download::stage_cached_cursor(entry, stage, control)
            }
            Self::File(url, entry) => {
                eq_install::pack_download::stage_file(url, entry, stage, settings, control)
                    .with_context(|| format!("Cannot install {}", entry.path))
            }
        }
    }
}

// Only separately installed packs. Stock maps, loose graphics and original
// UI files stay in the ordinary repair workflow.
fn pack_folder(path: &str) -> Option<&str> {
    for prefix in ["maps/packs/", "graphics/packs/", "cursors/", "uifiles/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let (folder, _) = rest.split_once('/')?;
            if prefix == "uifiles/" && folder.eq_ignore_ascii_case("default") {
                return None;
            }
            return Some(&path[..prefix.len() + folder.len()]);
        }
    }
    None
}

struct Scope {
    #[cfg(test)]
    selected: Selection,
    available: Vec<Entry>,
    sources: HashMap<String, HashMap<String, Archive>>,
    files: HashMap<String, String>,
}

// Keep the scan's missing files and repairable edits aligned with the planner.
pub(super) fn publisher_paths(
    bundle: &Bundle,
    selection: &Selection,
) -> Result<Vec<(String, bool)>> {
    if !selection
        .files
        .iter()
        .any(|file| pack_folder(&file.path).is_some())
    {
        return Ok(Vec::new());
    }
    let inventory = bundle.inventory()?;
    let overlays: HashSet<_> = inventory
        .options
        .iter()
        .filter(|o| o.overlay && matches!(bundle, Bundle::Signed(_)))
        .map(|o| &o.id)
        .collect();
    Ok(scope(&inventory, selection)?
        .available
        .into_iter()
        .map(|f| (f.path, overlays.contains(&f.component)))
        .collect())
}

fn scope(inventory: &crate::Catalog, selection: &Selection) -> Result<Scope> {
    let options: HashMap<_, _> = inventory
        .options
        .iter()
        .map(|o| (o.id.as_str(), o))
        .collect();
    let components: HashSet<_> = selection
        .files
        .iter()
        // A scan can project an imported pack onto loose game files. Its ID
        // alone does not request the named pack directory. Keep the content
        // layers for dependency resolution and server override priority.
        .filter(|f| {
            pack_folder(&f.path).is_some()
                || options
                    .get(f.component.as_str())
                    .is_some_and(|o| o.kind == eq_install::Kind::Required)
        })
        .map(|f| f.component.as_str())
        .collect();
    let extras: Vec<_> = inventory
        .options
        .iter()
        .filter(|o| components.contains(o.id.as_str()))
        .map(|o| o.id.clone())
        .collect();
    // The caller's selection determines scope, never the expected bytes.
    let mut selected = manifest::resolve(&inventory.bytes, &inventory.profile, &extras)?;
    ensure!(
        selected.revision == selection.revision && selected.generation == selection.generation,
        "Pack list changed. Select the packs again."
    );
    // Reject injected members too, even alongside a legitimate selected pack.
    let signed_paths: HashMap<_, _> = selected
        .files
        .iter()
        .filter(|f| pack_folder(&f.path).is_some())
        .map(|f| (f.path.as_str(), f))
        .collect();
    for file in selection
        .files
        .iter()
        .filter(|f| pack_folder(&f.path).is_some())
    {
        ensure!(
            signed_paths.get(file.path.as_str()) == Some(&file),
            "Unrecognized pack entry. Select the packs again."
        );
    }
    let requested: HashMap<_, _> = selection
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    ensure!(
        requested.len() == selection.files.len(),
        "Duplicate selected file"
    );
    // A server layer can include UI files alongside required game files.
    // Only independent packs belong to the pack download preview.
    selected.files.retain(|f| {
        options
            .get(f.component.as_str())
            .is_some_and(|o| o.kind != eq_install::Kind::Required)
            && pack_folder(&f.path).is_some()
    });
    selected.excluded.extend_from_slice(&selection.excluded);
    let mut available = Vec::new();
    let mut files = HashMap::new();
    let mut sources: HashMap<String, HashMap<String, Archive>> = HashMap::new();
    for file in &selected.files {
        ensure!(
            requested.get(file.path.as_str()) == Some(&file),
            "Selected pack differs from its verified inventory. Select the packs again."
        );
        let Some(publisher) = &options[file.component.as_str()].publisher else {
            continue;
        };
        if !publisher.files.is_empty() {
            ensure!(publisher.archives.is_empty(), "Ambiguous publisher sources");
            let source = publisher
                .files
                .get(&file.path)
                .context("Missing signed download URL")?;
            files.insert(file.path.clone(), source.clone());
            available.push(file.clone());
            continue;
        }
        let mut candidates = publisher.archives.iter().filter(|a| a.covers(file));
        // No per-member assignment is available for overlapping ZIPs.
        if let (Some(archive), None) = (candidates.next(), candidates.next()) {
            sources
                .entry(file.component.clone())
                .or_default()
                .entry(archive.destination.clone())
                .or_insert_with(|| archive.clone());
            available.push(file.clone());
        }
    }
    Ok(Scope {
        #[cfg(test)]
        selected,
        available,
        sources,
        files,
    })
}

fn batches(scope: &Scope, additions: &[Entry]) -> Result<Vec<Batch>> {
    let approved: HashMap<_, _> = scope
        .available
        .iter()
        .map(|e| (e.path.as_str(), e))
        .collect();
    let mut batches: Vec<Batch> = Vec::new();
    for file in additions {
        ensure!(
            approved.get(file.path.as_str()) == Some(&file),
            "Unapproved publisher file"
        );
        if let Some(url) = scope.files.get(&file.path) {
            batches.push(
                if manifest::is_cursor(file) && eq_install::pack_download::cursor_cached(file) {
                    Batch::CachedCursor(file.clone())
                } else {
                    Batch::File(url.clone(), file.clone())
                },
            );
            continue;
        }
        let archive = scope
            .sources
            .get(&file.component)
            .and_then(|folders| folders.values().find(|a| a.covers(file)))
            .context("Missing publisher archive")?;
        let matched = batches.iter_mut().find_map(|batch| match batch {
            Batch::Zip(source, entries)
                if source == archive && entries[0].component == file.component =>
            {
                Some(entries)
            }
            _ => None,
        });
        if let Some(entries) = matched {
            entries.push(file.clone());
        } else {
            batches.push(Batch::Zip(archive.clone(), vec![file.clone()]));
        }
    }
    Ok(batches)
}

// One summary row per selected component. The detailed review still shows
// each exact destination. Count each ZIP once and only missing loose files.
fn summary(inventory: &crate::Catalog, batches: &[Batch]) -> Result<Vec<(String, u64)>> {
    let mut grouped = BTreeMap::new();
    for batch in batches {
        if matches!(batch, Batch::CachedCursor(_)) {
            continue;
        }
        let bytes = grouped
            .entry(batch.entries()[0].component.as_str())
            .or_insert(0u64);
        *bytes = bytes
            .checked_add(batch.size())
            .context("Pack size overflow")?;
    }
    let downloads = inventory
        .options
        .iter()
        .filter_map(|opt| {
            grouped
                .remove(opt.id.as_str())
                .map(|size| (crate::view::pack_label(&opt.label, opt.cursor), size))
        })
        .collect();
    ensure!(grouped.is_empty(), "Unknown publisher component");
    Ok(downloads)
}

fn stage_base(plan: &torrent::Plan) -> Result<PathBuf> {
    for path in plan.staging_parent().ancestors() {
        if path.try_exists()? {
            return space::existing_directory(path);
        }
    }
    anyhow::bail!("Cannot locate pack staging volume")
}

// Plan already accounts for both copies, journal, directory rounding and
// per-volume headroom. Add one ZIP at peak, and let space::check group the
// allocations again so shared volumes receive headroom only once.
fn budget(
    plan: &torrent::Plan,
    base: &Path,
    pending: &[Batch],
    staged: u64,
    changes: Option<&VolumeBudget>,
) -> Result<Vec<VolumeBudget>> {
    if plan.additions().is_empty() {
        return Ok(changes.into_iter().cloned().collect());
    }
    if pending.is_empty() && changes.is_none() {
        return Ok(plan.budgets().to_vec());
    }
    let mut costs = space::Plan::default();
    if let Some(volume) = changes {
        costs.additions.push(Allocation {
            directory: volume.directory.clone(),
            bytes: volume
                .required
                .checked_sub(space::MARGIN)
                .context("Invalid Titanium budget")?,
            present: 0,
        });
    }
    for volume in plan.budgets() {
        let bytes = volume
            .required
            .checked_sub(space::MARGIN)
            .context("Invalid pack budget")?;
        let present = if plan.budgets().len() == 1 || volume.directory == base {
            staged
        } else {
            0
        };
        costs.additions.push(Allocation {
            directory: volume.directory.clone(),
            bytes,
            present,
        });
    }
    if let Some(peak) = pending
        .iter()
        .filter_map(|batch| match batch {
            Batch::Zip(archive, _) => Some(archive.size),
            Batch::File(..) | Batch::CachedCursor(..) => None,
        })
        .max()
    {
        costs.zip.push(Allocation {
            directory: base.into(),
            bytes: peak,
            present: 0,
        });
    }
    space::check(&costs)
}

// Resolve the requested installation once. One entry belongs to exactly one
// transport. Only signed add-ons without torrent coverage can replace edits via HTTPS.
pub fn combined_preview(
    bundle: Bundle,
    root: &Path,
    staging: &Path,
    selection: &Selection,
    activation: &crate::pack_change::Activation,
    control: &Control<'_>,
    options: &crate::job::PreviewOptions,
) -> Result<Preview> {
    bundle.recheck(control)?;
    // Before the space check. What cannot be deleted now is tried again next time.
    let _ = torrent::remove_abandoned_stages(staging);
    // Reconstruct and authenticate publisher choices only for named packs.
    let publisher = if selection
        .files
        .iter()
        .any(|e| pack_folder(&e.path).is_some())
    {
        let inventory = bundle.inventory()?;
        Some((scope(&inventory, selection)?, inventory))
    } else {
        None
    };
    let (release, plan) = bundle.plan(
        root,
        staging,
        selection,
        control,
        options,
        publisher
            .as_ref()
            .map_or(&[][..], |(scope, _)| scope.available.as_slice()),
    )?;
    Preview::new(bundle, &release, root, plan, publisher, activation, control)
}

fn publisher_batches(
    scope: &Scope,
    plan: &torrent::Plan,
    torrents: &[Entry],
) -> Result<Vec<Batch>> {
    // A matching installed member turns a download into a repair. Prefer
    // individual files over a full ZIP, but keep the publisher fallback
    // for missing members that have no exact torrent coverage.
    let covered: HashMap<_, _> = torrents.iter().map(|e| (&e.path, e)).collect();
    let publisher: HashSet<_> = scope.available.iter().map(|e| &e.path).collect();
    let replacing: HashSet<_> = plan.replacements().iter().map(|e| &e.path).collect();
    let files: Vec<_> = plan
        .additions()
        .iter()
        .filter(|f| {
            let repair = (plan.has_match(&f.component) || replacing.contains(&f.path))
                && covered
                    .get(&f.path)
                    .is_some_and(|t| t.size == f.size && t.sha256 == f.sha256 && t.kind == f.kind);
            publisher.contains(&f.path) && !repair
        })
        .cloned()
        .collect();
    batches(scope, &files)
}

// Keep the optional live publisher tests isolated from all peer traffic.
#[cfg(test)]
pub fn preview(
    bundle: Bundle,
    root: &Path,
    staging: &Path,
    selection: &Selection,
    activation: &crate::pack_change::Activation,
    control: &Control<'_>,
) -> Result<Preview> {
    let scope = scope(&bundle.inventory()?, selection)?;
    let mut selected = scope.selected;
    selected.files = scope.available;
    let preview = combined_preview(
        bundle,
        root,
        staging,
        &selected,
        activation,
        control,
        &Default::default(),
    )?;
    ensure!(
        preview.torrent_files.is_empty(),
        "Expected only publisher files"
    );
    Ok(preview)
}

impl Preview {
    #[cfg(test)]
    pub(super) fn torrent_only(
        bundle: Bundle,
        release: &eq_torrent::layers::Release,
        root: &Path,
        plan: torrent::Plan,
        control: &Control<'_>,
    ) -> Result<Self> {
        Self::new(
            bundle,
            release,
            root,
            plan,
            None,
            &Default::default(),
            control,
        )
    }

    fn new(
        bundle: Bundle,
        release: &eq_torrent::layers::Release,
        root: &Path,
        plan: torrent::Plan,
        publisher: Option<(Scope, crate::Catalog)>,
        activation: &crate::pack_change::Activation,
        control: &Control<'_>,
    ) -> Result<Self> {
        let (batches, downloads) = if let Some((scope, inventory)) = publisher {
            let batches = publisher_batches(&scope, &plan, release.catalog().available())?;
            let downloads = summary(&inventory, &batches)?;
            (batches, downloads)
        } else {
            (Vec::new(), Vec::new())
        };
        let publisher: HashSet<_> = batches
            .iter()
            .flat_map(Batch::entries)
            .map(|e| &e.path)
            .collect();
        let torrent_files: Vec<_> = plan
            .additions()
            .iter()
            .filter(|e| !publisher.contains(&e.path))
            .cloned()
            .collect();
        let labels = manifest::component_labels(bundle.manifest())?;
        let file_groups = file_groups(plan.additions().iter().enumerate(), &labels);
        let torrent_downloads = Bundle::summary(release, &torrent_files, &labels)?;
        let fallback = Fallback::new(
            &batches,
            release.catalog().available(),
            matches!(bundle, Bundle::Signed(_)),
        );
        let download_bytes = downloads
            .iter()
            .chain(&torrent_downloads)
            .try_fold(0u64, |total, (_, size)| total.checked_add(*size))
            .context("Download size overflow")?;
        let base = stage_base(&plan)?;
        let titanium = if activation.pending() {
            Some(activation.preview_changes(root, Some(&bundle), &plan, control)?)
        } else {
            None
        };
        let (budgets, space_error) = match plan.space_error() {
            Some(message) => (vec![], Some(message.to_owned())),
            None => match budget(
                &plan,
                &base,
                &batches,
                0,
                titanium.as_ref().and_then(|p| p.budget.as_ref()),
            ) {
                Ok(volumes) => (volumes, None),
                Err(error) => (vec![], Some(format!("{error:#}"))),
            },
        };
        let settings = if plan.additions().is_empty() {
            Settings::default()
        } else {
            transfers::load(&eq_install::transfer_settings_path()?)?
        };
        Ok(Preview {
            include_ma: false,
            plan,
            file_groups,
            titanium,
            downloads,
            torrent_downloads,
            torrent_files,
            peer: crate::torrents::lan_peer(option_env!("EQ_REPAIR_LAN_PEER"))?,
            bundle,
            batches,
            fallback,
            download_bytes,
            settings,
            base,
            budgets,
            space_error,
        })
    }
    pub fn download_bytes(&self) -> u64 {
        self.download_bytes
    }

    pub fn has_fallback(&self) -> bool {
        !self.fallback.batches.is_empty()
    }

    pub fn budgets(&self) -> &[VolumeBudget] {
        &self.budgets
    }
    pub fn space_error(&self) -> Option<&str> {
        self.space_error.as_deref()
    }
    pub fn unresolved(&self) -> &[String] {
        self.plan.unresolved()
    }

    pub fn apply(
        &self,
        root: &Path,
        control: &Control<'_>,
        status: &dyn Fn(crate::job::Phase),
    ) -> Result<usize> {
        ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
        // Installing the files checks this too, but only once all are downloaded.
        eq_install::play::check_idle(root)?;
        self.bundle.recheck(control)?;
        if let Some(message) = self.space_error() {
            anyhow::bail!("{message}")
        }
        if self.plan.additions().is_empty() {
            return self
                .titanium
                .as_ref()
                .map_or(Ok(0), |plan| plan.apply(root, control, status));
        }
        let inventory = if self.batches.is_empty() {
            None
        } else {
            let inventory = self.bundle.inventory()?;
            ensure!(
                self.downloads == summary(&inventory, &self.batches)?,
                "Reviewed pack list changed"
            );
            Some(inventory)
        };
        let extra = self.titanium.as_ref().and_then(|p| p.budget.as_ref());
        self.plan.recheck()?;
        budget(&self.plan, &self.base, &self.batches, 0, extra)?;

        let quiet = Control {
            cancel: control.cancel,
            progress: &|_, _| {},
        };
        let release = self.bundle.release(&quiet)?;
        ensure!(
            self.torrent_downloads
                == Bundle::summary(
                    &release,
                    &self.torrent_files,
                    &manifest::component_labels(self.bundle.manifest())?
                )?
                && self.fallback
                    == Fallback::new(
                        &self.batches,
                        release.catalog().available(),
                        matches!(self.bundle, Bundle::Signed(_))
                    ),
            "Reviewed download list changed"
        );
        let mut settings = self.settings;
        settings.max_download_mb_per_sec =
            settings.max_download_mb_per_sec.min(u32::MAX / 1_000_000);
        let metadata = |files: &[Entry]| {
            self.bundle
                .source()
                .selected(release.catalog(), files, settings, &quiet)
        };
        // Where no alternative was offered, preserve the existing metainfo
        // preflight. Otherwise resolve the final torrent subset just once.
        let initial = if self.fallback.batches.is_empty() && !self.torrent_files.is_empty() {
            Some(metadata(&self.torrent_files)?)
        } else {
            None
        };
        self.bundle.recheck(&quiet)?;
        let stage = self.plan.create_stage()?;
        let (pending, downloaded_bytes) = if let Some(inventory) = inventory {
            self.stage_publishers(&inventory, control, status, |batch, transfer| {
                batch.stage(stage.path(), self.settings, transfer)
            })?
        } else {
            (self.torrent_files.clone(), 0)
        };
        let install = |verified: &repair::Plan| {
            self.bundle.recheck(control)?;
            status(crate::job::Phase::Installing("game files".into()));
            repair::apply(verified, control)
        };
        ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
        let downloaded = if pending.is_empty() {
            status(crate::job::Phase::Verifying);
            install(&torrent::staged(&self.plan, stage.path(), &quiet)?)?
        } else {
            let fallback = pending.len() > self.torrent_files.len();
            self.bundle.recheck(&quiet)?;
            let data = match initial {
                Some(data) => data,
                None => metadata(&pending)?,
            };
            self.bundle.recheck(&quiet)?;
            status(crate::job::Phase::Downloading(
                if fallback {
                    "remaining files via BitTorrent"
                } else {
                    "files via BitTorrent"
                }
                .into(),
            ));
            let total = pending
                .iter()
                .try_fold(downloaded_bytes, |sum, e| sum.checked_add(e.size))
                .context("Download size overflow")?;
            let offset = usize::try_from(downloaded_bytes)?;
            let total = usize::try_from(total)?;
            (control.progress)(offset, total);
            let transfer = Control {
                cancel: control.cancel,
                progress: &|n, _| (control.progress)(offset + n, total),
            };
            let verified = release.prepare_public_remaining(
                &self.plan,
                stage,
                &pending,
                settings,
                &transfer,
                |layer| {
                    Ok(eq_torrent::layers::Source {
                        metainfo: data.get(layer.id()).context("Missing torrent")?,
                        peers: self.peer.as_slice(),
                    })
                },
            )?;
            install(verified.plan())?
        };
        if let Some(plan) = &self.titanium {
            self.bundle.recheck(control)?;
            let installed = plan
                .apply(root, control, status)
                .context("Files installed. Review the remaining Titanium changes before playing")?;
            return Ok(downloaded + installed);
        }
        Ok(downloaded)
    }

    fn stage_publishers(
        &self,
        inventory: &crate::Catalog,
        control: &Control<'_>,
        status: &dyn Fn(crate::job::Phase),
        mut fetch: impl FnMut(&Batch, &Control<'_>) -> Result<()>,
    ) -> Result<(Vec<Entry>, u64)> {
        let extra = self.titanium.as_ref().and_then(|p| p.budget.as_ref());
        let mut remaining: HashSet<_> = self
            .plan
            .additions()
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        let mut staged = 0u64;
        let mut total = usize::try_from(self.download_bytes())?;
        let mut downloaded = 0usize;
        let mut unavailable = HashSet::new();
        for (i, batch) in self.batches.iter().enumerate() {
            ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
            self.bundle.recheck(control)?;
            self.plan.recheck_layer(&remaining)?;
            budget(&self.plan, &self.base, &self.batches[i..], staged, extra)?;
            let component = &batch.entries()[0].component;
            // A failed loose-file host can otherwise cause hundreds of
            // repeated connection timeouts for one pack.
            if unavailable.contains(component) && self.fallback.batches.contains(&i) {
                continue;
            }
            let label = inventory
                .options
                .iter()
                .find(|o| &o.id == component)
                .context("Unknown pack")?;
            status(if matches!(batch, Batch::CachedCursor(_)) {
                crate::job::Phase::Verifying
            } else {
                crate::job::Phase::Downloading(crate::view::pack_label(&label.label, label.cursor))
            });
            let received = std::sync::atomic::AtomicUsize::new(0);
            let transfer = Control {
                cancel: control.cancel,
                progress: &|n, _| {
                    if matches!(batch, Batch::CachedCursor(_)) {
                        return;
                    }
                    received.store(n, Ordering::Relaxed);
                    (control.progress)(downloaded + n, total)
                },
            };
            if self
                .fallback
                .use_alternative(i, fetch(batch, &transfer), control)?
            {
                if matches!(batch, Batch::File(..)) {
                    unavailable.insert(component.clone());
                }
                let partial = received.load(Ordering::Relaxed);
                downloaded = downloaded
                    .checked_add(partial)
                    .context("Download size overflow")?;
                total = total
                    .checked_sub(usize::try_from(batch.size())?)
                    .and_then(|sum| sum.checked_add(partial))
                    .context("Download size overflow")?;
                for file in batch.entries() {
                    total = total
                        .checked_add(usize::try_from(file.size)?)
                        .context("Download size overflow")?;
                }
                continue;
            }
            downloaded += usize::try_from(batch.size())?;
            for file in batch.entries() {
                ensure!(remaining.remove(file.path.as_str()), "Unapproved pack file");
                staged = staged
                    .checked_add(file.size)
                    .context("Pack size overflow")?;
            }
        }
        self.plan.recheck_layer(&remaining)?;
        budget(&self.plan, &self.base, &[], staged, extra)?;
        let pending = self
            .plan
            .additions()
            .iter()
            .filter(|e| remaining.contains(e.path.as_str()))
            .cloned()
            .collect();
        Ok((pending, downloaded as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    // Synthetic launcher data only. Never fetch the declared URLs.
    fn fixture(extra_archive: bool) -> Result<crate::Catalog> {
        let mut doc: Value = serde_json::from_slice(include_bytes!("../../../fixtures/demo.json"))?;
        let skin = doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["id"] == "skin-rustle")
            .unwrap();
        let mut archives = vec![json!({
            "url":"https://www.eqinterface.com/example.zip", "size":123, "sha256":"a".repeat(64),
            "strip_prefix":"Example", "destination":"uifiles/demo-rustle"
        })];
        if extra_archive {
            let mut second = archives[0].clone();
            second["url"] = "https://www.eqinterface.com/other.zip".into();
            archives.push(second);
        }
        skin["publisher"] = json!({"page":"https://www.eqinterface.com/downloads/fileinfo.php?id=1234","archives":archives});
        crate::Catalog::load(serde_json::to_vec(&doc)?, crate::torrents::NAME.into())
    }

    fn loose_and_zip() -> Result<crate::Catalog> {
        let mut doc: Value = serde_json::from_slice(&fixture(false)?.bytes)?;
        let id = "highres-4x-hd";
        let mut sources = serde_json::Map::new();
        let entries = doc["files"].as_array_mut().unwrap();
        entries.retain(|f| f["component"] != id);
        for (i, name) in ["one.s3d", "two.s3d"].iter().enumerate() {
            let path = format!("graphics/packs/{id}/{name}");
            let url = format!(
                "https://drive.usercontent.google.com/download?id={i:033}&export=download&confirm=t"
            );
            sources.insert(path.clone(), json!(url));
            entries.push(json!({
                "component":id, "path":path,
                "size":10+i, "sha256":"b".repeat(64)
            }));
        }
        let graphics = doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["id"] == id)
            .unwrap();
        graphics["publisher"] = json!({
            "page":"https://drive.google.com/drive/folders/example",
            "files":sources
        });
        let mut catalog =
            crate::Catalog::load(serde_json::to_vec(&doc)?, crate::torrents::NAME.into())?;
        catalog.extras = [id, "skin-rustle"].into_iter().map(String::from).collect();
        Ok(catalog)
    }

    #[test]
    fn only_reviewed_exact_batches_can_use_a_peer_after_source_failure() -> Result<()> {
        use eq_install::pack_download::Unavailable;
        let catalog = loose_and_zip()?;
        let approved = scope(&catalog, &catalog.selection()?)?;
        let jobs = batches(&approved, &approved.available)?;
        assert_eq!(jobs.len(), 3);
        assert!(
            Fallback::new(&jobs, &approved.available, false)
                .batches
                .is_empty()
        );
        let alternatives = Fallback::new(&jobs, &approved.available, true);
        assert_eq!(alternatives.batches.len(), 3);
        let cancel = false.into();
        let ctl = Control {
            cancel: &cancel,
            progress: &|_, _| {},
        };
        let offline = || Err(anyhow::anyhow!(Unavailable).context("publisher"));
        for i in 0..jobs.len() {
            assert!(alternatives.use_alternative(i, offline(), &ctl)?);
            assert!(!alternatives.use_alternative(i, Ok(()), &ctl)?);
            assert!(
                alternatives
                    .use_alternative(i, Err(anyhow::anyhow!("wrong hash")), &ctl)
                    .is_err()
            );
            let mut changed = approved.available.clone();
            let path = &jobs[i].entries()[0].path;
            changed.iter_mut().find(|e| &e.path == path).unwrap().size += 1;
            let unavailable = Fallback::new(&jobs, &changed, true);
            assert!(unavailable.use_alternative(i, offline(), &ctl).is_err());
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(alternatives.use_alternative(0, offline(), &ctl).is_err());
        Ok(())
    }

    #[test]
    fn selected_cursor_uses_its_publisher_without_a_torrent() -> Result<()> {
        let mut doc: Value = serde_json::from_slice(&fixture(false)?.bytes)?;
        let path = "cursors/custom/arrow.cur";
        let url = "https://drive.usercontent.google.com/download?id=123456789012345678901234567890123&export=download&confirm=t";
        doc["profiles"][0]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!("custom"));
        doc["sections"].as_array_mut().unwrap().push(
            json!({"id":"cursor","label":"cursor","choice":"one_or_none","entries":["custom"]}),
        );
        doc["components"].as_array_mut().unwrap().push(json!({
            "id":"custom","type":"cursor", "label":"Arrow",
            "publisher":{"page":"https://www.project1999.com/forums/", "files":{(path):url}}
        }));
        doc["files"].as_array_mut().unwrap().push(json!({
            "path":path,"component":"custom","size":42,"sha256":"a".repeat(64)
        }));
        for ma in [true, false] {
            let mut catalog =
                crate::Catalog::load(serde_json::to_vec(&doc)?, crate::torrents::NAME.into())?;
            let game = tempfile::tempdir()?;
            let stage = tempfile::tempdir()?;
            catalog.bind_client(game.path(), ma);
            catalog.extras.clear();
            let i = catalog.options.iter().position(|o| o.cursor).unwrap();
            catalog.set_extra(i, true);
            assert_eq!(catalog.activation().cursor.as_deref(), Some("custom"));
            let scope = scope(&catalog, &catalog.selection()?)?;
            let mut selected = scope.selected.clone();
            selected.files = scope.available.clone();
            let plan = torrent::preview_combined(
                game.path(),
                stage.path(),
                &selected,
                torrent::Sources {
                    torrents: &[],
                    publisher: &scope.available,
                    verified: None,
                },
                &Control {
                    cancel: &false.into(),
                    progress: &|_, _| {},
                },
                None,
                torrent::UpdateOptions {
                    signed: None,
                    previous: &[],
                    include_damaged: false,
                },
            )?;
            assert!(plan.unresolved().is_empty());
            let batches = publisher_batches(&scope, &plan, &[])?;
            assert!(
                matches!(batches.as_slice(),[Batch::File(src,entry)] if src==url && entry.path==path)
            );
            assert_eq!(summary(&catalog, &batches)?, [("Cursor: Arrow".into(), 42)]);
            let sources = manifest::cursor_sources(&catalog.bytes)?;
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].1, url);
            let cached = [Batch::CachedCursor(sources[0].0.clone())];
            assert_eq!(cached[0].entries(), batches[0].entries());
            assert_eq!(cached[0].size(), 0);
            assert!(summary(&catalog, &cached)?.is_empty());
            assert!(
                Fallback::new(&cached, cached[0].entries(), true)
                    .batches
                    .is_empty()
            );
            catalog.activation_done();
            assert!(!catalog.activation().pending());
        }
        Ok(())
    }

    #[test]
    fn nested_overlay_zip_covers_new_and_partial_packs_without_torrents() -> Result<()> {
        let mut doc: Value = serde_json::from_slice(&fixture(false)?.bytes)?;
        let destination = "graphics/packs/addon/example.s3d";
        doc["profiles"][0]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!("addon"));
        doc["sections"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"addons","label":"addons","choice":"many","entries":["addon"]}));
        doc["components"].as_array_mut().unwrap().push(json!({
            "id":"addon", "type":"texture_addon",
            "publisher":{
                "page":"https://www.project1999.com/forums/",
                "archives":[{
                    "url":"https://www.eqinterface.com/example.zip",
                    "size":140, "sha256":"a".repeat(64),
                    "strip_prefix":"", "destination":destination
                }]
            }
        }));
        for i in 0..29 {
            doc["files"].as_array_mut().unwrap().push(json!({
                "path":format!("{destination}/skin{i}.bmp"), "component":"addon",
                "size":7,
                "sha256":"4d4c7eee2e28d03cb2dbf3df639c3290ade66e18755e83caade2d8f37bd8c044"
            }));
        }
        let mut catalog =
            crate::Catalog::load(serde_json::to_vec(&doc)?, crate::torrents::NAME.into())?;
        catalog.extras = std::collections::BTreeSet::from(["addon".into()]);
        let scope = scope(&catalog, &catalog.selection()?)?;
        assert_eq!(scope.available.len(), 29);
        let game = tempfile::tempdir()?;
        let stage = tempfile::tempdir()?;
        let check = || {
            let mut selected = scope.selected.clone();
            selected.files = scope.available.clone();
            torrent::preview_combined(
                game.path(),
                stage.path(),
                &selected,
                torrent::Sources {
                    torrents: &[],
                    publisher: &scope.available,
                    verified: None,
                },
                &Control {
                    cancel: &false.into(),
                    progress: &|_, _| {},
                },
                None,
                torrent::UpdateOptions {
                    signed: None,
                    previous: &[],
                    include_damaged: true,
                },
            )
        };
        let fresh = publisher_batches(&scope, &check()?, &[])?;
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].entries().len(), 29);
        assert_eq!(fresh[0].size(), 140);
        std::fs::create_dir_all(game.path().join(destination))?;
        std::fs::write(game.path().join(&scope.available[0].path), b"present")?;
        std::fs::write(game.path().join(&scope.available[1].path), b"edited")?;
        let partial = check()?;
        assert!(partial.has_match("addon"));
        assert!(partial.replacements().is_empty()); // unsigned fixture
        let repair = publisher_batches(&scope, &partial, &[])?;
        assert_eq!(repair.len(), 1);
        assert_eq!(repair[0].entries().len(), 27);
        let i = doc["components"].as_array().unwrap().len() - 1;
        doc["components"][i]["publisher"]["archives"][0]["destination"] =
            "graphics/packs/addon/other.s3d".into();
        assert!(manifest::profiles(&serde_json::to_vec(&doc)?).is_err());
        Ok(())
    }

    #[test]
    fn loose_graphics_group_by_pack_alongside_zips_and_only_charge_missing_files() -> Result<()> {
        let mut catalog = loose_and_zip()?;
        let scoped = scope(&catalog, &catalog.selection()?)?;
        let all = batches(&scoped, &scoped.available)?;
        assert_eq!(all.len(), 3);
        let totals = summary(&catalog, &all)?;
        assert_eq!(totals.len(), 2);
        assert!(totals.iter().any(|(_, size)| *size == 123));
        assert!(totals.iter().any(|(_, size)| *size == 21));
        let missing = scoped
            .available
            .iter()
            .find(|f| f.path.ends_with("/two.s3d"))
            .unwrap();
        let one = batches(&scoped, std::slice::from_ref(missing))?;
        assert_eq!(summary(&catalog, &one)?[0].1, 11);
        let Batch::File(url, entry) = &one[0] else {
            panic!("Expected a direct download")
        };
        assert_eq!(entry, missing);
        assert!(url.contains(&format!("id={:033}&", 1)));
        catalog.extras.remove("highres-4x-hd");
        let unselected = scope(&catalog, &catalog.selection()?)?;
        assert!(unselected.files.is_empty());
        assert!(batches(&unselected, std::slice::from_ref(missing)).is_err());
        Ok(())
    }

    #[test]
    fn loose_scope_rejects_changes_and_retains_staging_budget_without_a_zip() -> Result<()> {
        let mut catalog = loose_and_zip()?;
        catalog.extras.remove("skin-rustle");
        let selected = catalog.selection()?;
        let scoped = scope(&catalog, &selected)?;
        assert_eq!(scoped.available.len(), 2);
        assert!(scoped.sources.is_empty());
        let mut bad = selected.clone();
        let index = bad
            .files
            .iter()
            .position(|f| f.path.ends_with("one.s3d"))
            .unwrap();
        bad.files[index].sha256 = "d".repeat(64);
        assert!(scope(&catalog, &bad).is_err());
        assert!(batches(&scoped, &bad.files[index..=index]).is_err());
        bad.files.remove(index);
        assert!(scope(&catalog, &bad).is_err());

        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let game = base.join("game");
        std::fs::create_dir(&game)?;
        let ctl = Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        };
        let plan = torrent::preview(
            &game,
            &base.join("stage"),
            &scoped.selected,
            &scoped.available,
            &ctl,
            None,
        )?;
        let batches = batches(&scoped, plan.additions())?;
        assert_eq!(batches.len(), 2);
        let volumes = budget(&plan, &stage_base(&plan)?, &batches, 0, None)?;
        assert!(!volumes.is_empty());
        assert!(volumes.iter().any(|v| v.required > space::MARGIN));
        assert!(!base.join("stage").exists());
        assert_eq!(std::fs::read_dir(game)?.count(), 0);
        Ok(())
    }

    #[test]
    fn only_selected_named_packs_enter_https_review() -> Result<()> {
        let mut catalog = fixture(false)?;
        let mut manifest: serde_json::Value = serde_json::from_slice(&catalog.bytes)?;
        manifest["components"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id":"server-ui","type":"ui_skin"}));
        manifest["profiles"][0]["components"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!("server-ui"));
        manifest["files"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "component":"server-ui", "path":"uifiles/server/main.xml",
                "size":1,"sha256":"b".repeat(64)
            }));
        catalog = crate::Catalog::load(serde_json::to_vec(&manifest)?, catalog.name)?;
        catalog.extras = ["luclin", "maps"].into_iter().map(String::from).collect();
        assert!(scope(&catalog, &catalog.selection()?)?.available.is_empty());
        catalog
            .extras
            .extend(["skin-rustle", "skin-duxaui"].into_iter().map(String::from));
        let scoped = scope(&catalog, &catalog.selection()?)?;
        assert_eq!(scoped.selected.files.len(), 2);
        assert_eq!(scoped.available.len(), 1);
        assert_eq!(scoped.available[0].path, "uifiles/demo-rustle/demo.xml");
        assert_eq!(scoped.sources.len(), 1);
        assert!(scoped.sources["skin-rustle"].contains_key("uifiles/demo-rustle"));
        assert!(pack_folder("uifiles/default/example.xml").is_none());
        assert!(pack_folder("maps/demo.txt").is_none());
        Ok(())
    }

    #[test]
    fn reject_changed_entries_and_injected_archive_members() -> Result<()> {
        let mut catalog = fixture(false)?;
        catalog.extras.insert("skin-rustle".into());
        let selected = catalog.selection()?;
        let index = selected
            .files
            .iter()
            .position(|e| e.component == "skin-rustle")
            .unwrap();
        for change in [
            "hash",
            "size",
            "path",
            "kind",
            "component",
            "extra",
            "duplicate",
            "revision",
        ] {
            let mut bad = selected.clone();
            let mut file = bad.files[index].clone();
            match change {
                "hash" => bad.files[index].sha256 = "e".repeat(64),
                "size" => bad.files[index].size += 1,
                "path" => bad.files[index].path = "uifiles/demo-rustle-4k/demo.xml".into(),
                "kind" => bad.files[index].kind = eq_install::Kind::Required,
                "component" => bad.files[index].component = "skin-duxaui".into(),
                "extra" => {
                    file.path = "uifiles/demo-rustle/unapproved.xml".into();
                    bad.files.push(file);
                }
                "duplicate" => bad.files.push(file),
                "revision" => bad.revision.push('x'),
                _ => unreachable!(),
            }
            assert!(scope(&catalog, &bad).is_err(), "{change}");
        }
        Ok(())
    }

    #[test]
    fn group_large_interleaved_packs_by_id_even_when_names_match() {
        let labels = BTreeMap::from([
            ("maps".into(), "Example".into()),
            ("skin".into(), "Example".into()),
        ]);
        let files: Vec<_> = (0..2000)
            .map(|i| {
                let (component, path, kind) = if i % 2 == 0 {
                    (
                        "maps",
                        format!("maps/packs/example/zone{i}.txt"),
                        eq_install::Kind::Map,
                    )
                } else {
                    (
                        "skin",
                        format!("uifiles/example/item{i}.xml"),
                        eq_install::Kind::Skin,
                    )
                };
                Entry {
                    path,
                    component: component.into(),
                    kind,
                    size: 1,
                    sha256: "a".repeat(64),
                }
            })
            .collect();
        let groups = file_groups(files.iter().enumerate(), &labels);
        assert_eq!(groups.len(), 2);
        for (start, group) in groups.iter().enumerate() {
            assert_eq!(group.label, "Example");
            assert_eq!(group.indices, (start..2000).step_by(2).collect::<Vec<_>>());
        }
    }

    fn check_pack_disclosure(preview: &Preview) {
        use eframe::egui::{self, Event, PointerButton};
        let ctx = egui::Context::default();
        crate::view::theme(&ctx);
        ctx.all_styles_mut(|style| style.animation_time = 0.);
        let frame = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| crate::view::change_summary(ui, preview));
            output.textures_delta.clear();
            output
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    egui::Shape::Text(t) if s.clip_rect.intersects(t.visual_bounding_rect()) => {
                        Some((
                            t.galley.text().to_owned(),
                            t.visual_bounding_rect().center(),
                        ))
                    }
                    _ => None,
                })
                .collect::<HashMap<_, _>>()
        };
        let click = |name: &str| {
            let pos = frame(vec![])[name];
            for pressed in [true, false] {
                frame(vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ]);
            }
            frame(vec![]);
            frame(vec![])
        };
        let pack = "Rustle (demo) (2 files)";
        let collapsed = click("Files to install (3)");
        assert!(collapsed.contains_key(pack) && collapsed.contains_key("classic.dat"));
        assert!(!collapsed.keys().any(|name| name.starts_with("uifiles/")));
        let expanded = click(pack);
        for file in preview.plan.additions() {
            assert!(expanded.contains_key(&file.path), "{}", file.path);
        }
        let closed = click(pack);
        assert!(closed.contains_key("classic.dat"));
        assert!(!closed.keys().any(|name| name.starts_with("uifiles/")));
    }

    /// A renamed copy of this test program stands in for a running client,
    /// until its input closes.
    #[test]
    fn synthetic_client() -> Result<()> {
        if std::env::current_exe()?.file_name() == Some("eqgame.exe".as_ref()) {
            println!("client ready");
            std::io::stdin().read_line(&mut String::new())?;
        }
        Ok(())
    }

    #[test]
    fn one_review_routes_new_packs_and_repairs_without_duplicate_files() -> Result<()> {
        // Both transports offer demo.xml. Only the publisher has second.xml.
        // The bundled catalog deliberately omits metainfo so applying a mixed
        // plan fails before either transfer or any installation write.
        const INDEX: &[u8] = br#"{"schema":1,"layers":[{"id":"base","version":"1","torrent":"base.torrent","sha256":"1111111111111111111111111111111111111111111111111111111111111111","infohash":"1111111111111111111111111111111111111111","files":[{"path":"classic.dat","component":"classic","kind":"required","size":11,"sha256":"518e652f2e96cb49796457ebc8cfdc9e4f1fff2790162684c6d53465498dc1cd"}]},{"id":"skin","version":"1","torrent":"skin.torrent","sha256":"2222222222222222222222222222222222222222222222222222222222222222","infohash":"2222222222222222222222222222222222222222","files":[{"path":"uifiles/demo-rustle/demo.xml","component":"skin-rustle","kind":"skin","size":28,"sha256":"e93d834bb67d073d2c0a9586e4ac829749fd0c665b46faf0d1831ef9e7b1cb26"}]}]}"#;
        let mut doc: Value = serde_json::from_slice(&fixture(false)?.bytes)?;
        let second = "uifiles/demo-rustle/second.xml";
        doc["files"].as_array_mut().unwrap().push(json!({
            "path":second, "component":"skin-rustle", "size":7,
            "sha256":"4d4c7eee2e28d03cb2dbf3df639c3290ade66e18755e83caade2d8f37bd8c044"
        }));
        static MANIFEST: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let bytes = serde_json::to_vec(&doc)?;
        let bundle = Bundle::Builtin {
            manifest: MANIFEST.get_or_init(|| bytes),
            pin: "08b4c8ce10e3fc1bc795ef300f0c2ba59deb11888d8b787b7ad2445da45c1091",
            files: &[("catalog.json", INDEX)],
        };
        let mut inventory = bundle.inventory()?;
        inventory.extras.insert("skin-rustle".to_owned());
        let selection = inventory.repair_selection()?;
        let dir = tempfile::tempdir()?;
        let game = dir.path().join("game");
        let stage = dir.path().join("stage");
        std::fs::create_dir(&game)?;
        let ctl = Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        };
        let check = || {
            combined_preview(
                bundle.clone(),
                &game,
                &stage,
                &selection,
                &Default::default(),
                &ctl,
                &Default::default(),
            )
        };
        let mut fresh = check()?;
        // One file is HTTPS-only. All three must be reviewable from results,
        // with no double count for the file also listed in the torrent.
        let mut review = crate::review::Review::load_with_sources(
            Ok(dir.path().join("rules.json")),
            &game,
            selection.clone(),
            Some(&bundle),
            &ctl,
        );
        let report = eq_install::Report {
            revision: selection.revision.clone(),
            findings: fresh
                .plan
                .additions()
                .iter()
                .map(|file| eq_install::Finding {
                    path: file.path.clone(),
                    state: eq_install::State::Missing,
                    actual: None,
                })
                .collect(),
        };
        let ctx = eframe::egui::Context::default();
        let mut rendered = ctx.run_ui(Default::default(), |ui| {
            review.draw(ui, &report, &mut false, true, false, None);
        });
        rendered.textures_delta.clear();
        assert!(rendered.shapes.iter().any(|s| matches!(&s.shape,
            eframe::egui::Shape::Text(t) if t.galley.text() == "Review changes (3)")));
        assert_eq!(fresh.plan.additions().len(), 3);
        assert_eq!(fresh.downloads.len(), 1);
        assert_eq!(fresh.batches[0].entries().len(), 2);
        assert_eq!(fresh.torrent_files.len(), 1);
        assert_eq!(fresh.torrent_files[0].path, "classic.dat");
        assert_eq!(fresh.download_bytes(), 123 + 11);
        assert!(fresh.budgets().len() == 1 && fresh.space_error().is_none());
        check_pack_disclosure(&fresh);
        // A running client is reported before either transfer starts.
        let guard = crate::tests::session_process_guard();
        let client = game.join("eqgame.exe");
        std::fs::copy(std::env::current_exe()?, &client)?;
        let mut running = Command::new(&client)
            .args(["--exact", "https_packs::tests::synthetic_client"])
            .arg("--nocapture")
            .current_dir(&game)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut output = BufReader::new(running.stdout.take().unwrap()).lines();
        assert!(output.any(|line| line.is_ok_and(|line| line.contains("client ready"))));
        let err = fresh.apply(&game, &ctl, &|_| {}).unwrap_err();
        assert!(err.to_string().contains("running"), "{err:#}");
        drop(running.stdin.take());
        running.wait()?;
        // Windows may still list or lock it for a moment.
        let until = Instant::now() + Duration::from_secs(5);
        while eq_install::play::check_idle(&game).is_err() || std::fs::remove_file(&client).is_err()
        {
            assert!(Instant::now() < until, "The stand-in client is still there");
            std::thread::sleep(Duration::from_millis(30));
        }
        drop(guard);

        let err = fresh.apply(&game, &ctl, &|_| {}).unwrap_err();
        assert!(
            err.to_string().contains("Missing bundled metadata"),
            "{err:#}"
        );
        assert!(!stage.exists());
        assert_eq!(game.read_dir()?.count(), 0);

        // Simulate a reviewed publisher outage without issuing a request.
        // A single missing signed member disqualifies the entire ZIP.
        let complete = fresh.batches[0].entries().to_vec();
        assert!(!fresh.has_fallback());
        assert!(
            Fallback::new(&fresh.batches, &complete[..1], true)
                .batches
                .is_empty()
        );
        fresh.fallback = Fallback::new(&fresh.batches, &complete, true);
        assert!(fresh.has_fallback());
        let (pending, done) = fresh.stage_publishers(&inventory, &ctl, &|_| {}, |_, _| {
            Err(anyhow::anyhow!(eq_install::pack_download::Unavailable))
        })?;
        assert_eq!(pending, fresh.plan.additions());
        assert_eq!(done, 0);
        let (pending, done) = fresh.stage_publishers(&inventory, &ctl, &|_| {}, |_, _| Ok(()))?;
        assert_eq!(pending, fresh.torrent_files);
        assert_eq!(done, 123);
        let ctx = eframe::egui::Context::default();
        let mut rendered = ctx.run_ui(Default::default(), |ui| {
            crate::view::change_summary(ui, &fresh)
        });
        rendered.textures_delta.clear();
        let labels = rendered
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                eframe::egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect::<Vec<_>>();
        for label in ["Needed", "Available", "via HTTPS", "via BitTorrent"] {
            assert!(labels.contains(&label), "{labels:?}");
        }
        assert!(labels.iter().any(|s| s.contains("can use BitTorrent")));
        assert!(
            !labels
                .iter()
                .any(|s| s.contains("Total download") || s.contains("extra)"))
        );

        std::fs::write(game.join("classic.dat"), b"classic.dat")?;
        // As left by a crash during an installation.
        let abandoned = stage.join(".eq-launcher-torrent-abc123");
        std::fs::create_dir_all(&abandoned)?;
        let only_pack = check()?;
        assert!(!abandoned.exists());
        assert!(only_pack.torrent_files.is_empty());
        assert_eq!(only_pack.download_bytes(), 123);
        std::fs::create_dir_all(game.join("uifiles/demo-rustle"))?;
        std::fs::write(game.join(second), b"present")?;
        let repair = check()?;
        assert!(repair.downloads.is_empty());
        assert_eq!(repair.torrent_files.len(), 1);
        assert_eq!(repair.torrent_files[0].path, "uifiles/demo-rustle/demo.xml");
        assert_eq!(repair.download_bytes(), 28);
        assert!(!repair.budgets().is_empty());

        std::fs::write(game.join(second), b"my edit")?;
        let modified = check()?;
        assert_eq!(modified.plan.kept_modified(), &[second.to_owned()]);
        assert_eq!(modified.download_bytes(), 123);
        assert!(modified.torrent_files.is_empty());
        Ok(())
    }

    #[test]
    fn ambiguous_component_zip_assignment_grants_no_download() -> Result<()> {
        let mut catalog = fixture(true)?;
        catalog.extras.insert("skin-rustle".into());
        let scoped = scope(&catalog, &catalog.selection()?)?;
        assert_eq!(scoped.selected.files.len(), 1);
        assert!(scoped.sources.is_empty() && scoped.available.is_empty());
        Ok(())
    }
}
