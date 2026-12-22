//! Missing-only publisher ZIPs and loose graphics files. Use the same target checks, private staging,
//! and per-file integrity verification as the layered repair path.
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
    pub plan: torrent::Plan,
    pub titanium: Option<Box<crate::pack_change::Plan>>,
    pub downloads: Vec<(String, u64)>,
    bundle: Bundle,
    batches: Vec<Batch>,
    download_bytes: u64,
    settings: Settings,
    base: PathBuf,
    budgets: Vec<VolumeBudget>,
    space_error: Option<String>,
    unresolved: Vec<String>,
}

#[derive(Debug)]
enum Batch {
    Zip(Archive, Vec<Entry>),
    File(String, Entry),
}

impl Batch {
    fn entries(&self) -> &[Entry] {
        match self {
            Self::Zip(_, entries) => entries,
            Self::File(_, entry) => std::slice::from_ref(entry),
        }
    }

    fn size(&self) -> u64 {
        match self {
            Self::Zip(archive, _) => archive.size,
            Self::File(_, entry) => entry.size,
        }
    }

    fn stage(&self, stage: &Path, settings: Settings, control: &Control<'_>) -> Result<()> {
        match self {
            Self::Zip(archive, entries) => {
                eq_install::pack_download::stage(archive, entries, stage, settings, control)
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
    for prefix in ["maps/packs/", "graphics/packs/", "uifiles/"] {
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
    selected: Selection,
    available: Vec<Entry>,
    sources: HashMap<String, HashMap<String, Archive>>,
    files: HashMap<String, String>,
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
    ensure!(
        !selected.files.is_empty(),
        "Select an optional map, UI or graphics pack first."
    );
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
                .context("Missing signed graphics URL")?;
            files.insert(file.path.clone(), source.clone());
            available.push(file.clone());
            continue;
        }
        let folder = pack_folder(&file.path).context("Expected a named pack")?;
        let mut candidates = publisher
            .archives
            .iter()
            .filter(|a| a.destination == folder);
        // No per-member assignment is available for overlapping ZIPs.
        if let (Some(archive), None) = (candidates.next(), candidates.next()) {
            sources
                .entry(file.component.clone())
                .or_default()
                .entry(folder.to_owned())
                .or_insert_with(|| archive.clone());
            available.push(file.clone());
        }
    }
    Ok(Scope {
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
            batches.push(Batch::File(url.clone(), file.clone()));
            continue;
        }
        let folder = pack_folder(&file.path).context("Unrecognized publisher path")?;
        let archive = scope
            .sources
            .get(&file.component)
            .and_then(|folders| folders.get(folder))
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
                .map(|size| (opt.label.clone(), size))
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
    if pending.is_empty() {
        return Ok(vec![]);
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
            Batch::File(..) => None,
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

pub fn preview(
    bundle: Bundle,
    root: &Path,
    staging: &Path,
    selection: &Selection,
    activation: &crate::pack_change::Activation,
    control: &Control<'_>,
) -> Result<Preview> {
    bundle.recheck(control)?;
    let inventory = bundle.inventory()?;
    let scope = scope(&inventory, selection)?;
    let plan = torrent::preview(
        root,
        staging,
        &scope.selected,
        &scope.available,
        control,
        crate::review::repair_config(crate::review::config_path(), false)?.as_deref(),
    )?;
    let batches = batches(&scope, plan.additions())?;
    let downloads = summary(&inventory, &batches)?;
    let download_bytes = batches
        .iter()
        .try_fold(0u64, |total, batch| total.checked_add(batch.size()))
        .context("Pack download size overflow")?;
    let base = stage_base(&plan)?;
    let titanium = if activation.pending() && !plan.additions().is_empty() {
        Some(activation.preview(root, Some(&bundle), plan.additions(), control)?)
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
    let unresolved = plan
        .unresolved()
        .iter()
        .map(|s| {
            s.replace(
                "no matching torrent file",
                "no unique verified HTTPS source for this pack",
            )
            .replace("excluded from torrent repair", "excluded from HTTPS repair")
        })
        .collect();
    let settings = if batches.is_empty() {
        Settings::default()
    } else {
        transfers::load(&eq_install::transfer_settings_path()?)?
    };
    Ok(Preview {
        plan,
        titanium,
        downloads,
        bundle,
        batches,
        download_bytes,
        settings,
        base,
        budgets,
        space_error,
        unresolved,
    })
}

impl Preview {
    pub fn download_bytes(&self) -> u64 {
        self.download_bytes
    }

    pub fn budgets(&self) -> &[VolumeBudget] {
        &self.budgets
    }
    pub fn space_error(&self) -> Option<&str> {
        self.space_error.as_deref()
    }
    pub fn unresolved(&self) -> &[String] {
        &self.unresolved
    }

    pub fn apply(
        &self,
        root: &Path,
        control: &Control<'_>,
        status: &dyn Fn(crate::job::Phase),
    ) -> Result<usize> {
        ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
        self.bundle.recheck(control)?;
        if let Some(message) = self.space_error() {
            anyhow::bail!("{message}")
        }
        if self.batches.is_empty() {
            return Ok(0);
        }
        let inventory = self.bundle.inventory()?;
        let extra = self.titanium.as_ref().and_then(|p| p.budget.as_ref());
        ensure!(
            self.plan.replacements().is_empty()
                && self.downloads == summary(&inventory, &self.batches)?,
            "Reviewed pack list changed"
        );
        self.plan.recheck()?;
        budget(&self.plan, &self.base, &self.batches, 0, extra)?;
        let stage = self.plan.create_stage()?;
        let mut remaining: HashSet<_> = self
            .plan
            .additions()
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        let mut staged = 0u64;
        let total = usize::try_from(self.download_bytes())?;
        let mut downloaded = 0usize;
        for (i, batch) in self.batches.iter().enumerate() {
            ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
            self.bundle.recheck(control)?;
            self.plan.recheck_layer(&remaining)?;
            budget(&self.plan, &self.base, &self.batches[i..], staged, extra)?;
            let component = &batch.entries()[0].component;
            let label = inventory
                .options
                .iter()
                .find(|o| &o.id == component)
                .context("Unknown pack")?;
            status(crate::job::Phase::Downloading(label.label.clone()));
            let transfer = Control {
                cancel: control.cancel,
                progress: &|n, _| (control.progress)(downloaded + n, total),
            };
            batch.stage(stage.path(), self.settings, &transfer)?;
            downloaded += usize::try_from(batch.size())?;
            for file in batch.entries() {
                ensure!(remaining.remove(file.path.as_str()), "Unapproved pack file");
                staged = staged
                    .checked_add(file.size)
                    .context("Pack size overflow")?;
            }
        }
        ensure!(remaining.is_empty(), "Incomplete pack download");
        status(crate::job::Phase::Verifying);
        let verified = torrent::staged(&self.plan, stage.path(), control)?;
        self.bundle.recheck(control)?;
        status(crate::job::Phase::Installing("pack files".into()));
        let downloaded = repair::apply(&verified, control)?;
        if let Some(plan) = &self.titanium {
            self.bundle.recheck(control)?;
            let installed = plan.apply(root, control, status).context(
                "Packs downloaded. Review the remaining Titanium changes before playing",
            )?;
            return Ok(downloaded + installed);
        }
        Ok(downloaded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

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
                "component":id, "kind":"skin", "path":path,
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
        manifest["files"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "component":"luclin", "path":"uifiles/server/main.xml",
                "kind":"skin","size":1,"sha256":"b".repeat(64)
            }));
        catalog = crate::Catalog::load(serde_json::to_vec(&manifest)?, catalog.name)?;
        catalog.extras = ["luclin", "maps"].into_iter().map(String::from).collect();
        assert!(scope(&catalog, &catalog.selection()?).is_err());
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
    fn ambiguous_component_zip_assignment_grants_no_download() -> Result<()> {
        let mut catalog = fixture(true)?;
        catalog.extras.insert("skin-rustle".into());
        let scoped = scope(&catalog, &catalog.selection()?)?;
        assert_eq!(scoped.selected.files.len(), 1);
        assert!(scoped.sources.is_empty() && scoped.available.is_empty());
        Ok(())
    }
}
