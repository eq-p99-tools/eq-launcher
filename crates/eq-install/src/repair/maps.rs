//! Reversible copies from signed named map packs into Titanium's flat maps
//! directory. A saved record is never permission to overwrite an edited file.
use super::{
    Root, check_cancel, graphics,
    recovery::sync_dir,
    torrent::{self, Downloads},
};
use crate::{Control, Entry, Fingerprint, Kind, manifest, packs, space, trust::data::Release};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

mod storage;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Row {
    name: String,
    original: Option<Fingerprint>,
    // An interrupted publication can have either reviewed set of bytes.
    before: Option<Entry>,
    after: Option<Entry>,
}

fn stamp(entry: &Entry) -> Fingerprint {
    Fingerprint {
        size: entry.size,
        sha256: entry.sha256.clone(),
    }
}

fn named(entry: &Entry) -> Result<(&str, &str)> {
    let (pack, name) = entry
        .path
        .strip_prefix("maps/packs/")
        .and_then(|s| s.split_once('/'))
        .context("Invalid map pack path")?;
    packs::validate_pack_id(pack)?;
    storage::filename(name)?;
    ensure!(
        entry.kind == Kind::Map && entry.component == pack,
        "Invalid pack owner for {}",
        entry.path
    );
    Ok((pack, name))
}

impl Row {
    fn path(&self) -> String {
        format!("maps/{}", self.name)
    }
    fn old(&self) -> Option<Fingerprint> {
        self.before
            .as_ref()
            .map(stamp)
            .or_else(|| self.original.clone())
    }
    fn new_file(&self) -> Option<Fingerprint> {
        self.after
            .as_ref()
            .map(stamp)
            .or_else(|| self.original.clone())
    }
    fn changed(&self) -> bool {
        self.old() != self.new_file()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u8,
    pack: Option<String>,
    pending: bool,
    files: Vec<Row>,
}

impl State {
    fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "Unknown map switch format");
        if let Some(pack) = &self.pack {
            packs::validate_pack_id(pack)?;
        }
        let mut seen = BTreeSet::new();
        for row in &self.files {
            storage::filename(&row.name)?;
            ensure!(
                seen.insert(row.name.to_ascii_lowercase()),
                "Duplicate map record"
            );
            ensure!(
                self.pending || row.before.is_none(),
                "Unexpected pending map"
            );
            ensure!(
                row.after.is_some() || (self.pending && row.before.is_some()),
                "Empty map record"
            );
            if let Some(original) = &row.original {
                storage::backup(original)?;
            }
            for file in row.before.iter().chain(&row.after) {
                let (_, name) = named(file)?;
                ensure!(name.eq_ignore_ascii_case(&row.name), "Mismatched map path");
            }
            if let Some(after) = &row.after {
                ensure!(
                    Some(&after.component) == self.pack.as_ref(),
                    "Mismatched map choice"
                );
            }
        }
        ensure!(
            self.pack.is_some() == self.files.iter().any(|r| r.after.is_some()),
            "Invalid map choice"
        );
        Ok(())
    }

    fn finished(&self) -> Self {
        let mut done = self.clone();
        done.pending = false;
        done.files.retain(|r| r.after.is_some());
        for row in &mut done.files {
            row.before = None;
        }
        done
    }
}

/// The saved selection, including the intended choice of an interrupted switch.
pub fn active_pack(root: &Path) -> Result<Option<String>> {
    Ok(storage::read_state(&Root::open(root)?)?.and_then(|s| s.pack))
}

pub fn pending(root: &Path) -> Result<bool> {
    Ok(storage::read_state(&Root::open(root)?)?.is_some_and(|s| s.pending))
}

#[derive(Clone, Debug)]
pub struct Plan {
    root: Root,
    release: Option<Release>,
    prior: Option<State>,
    next: State,
    backups: BTreeMap<String, (String, Fingerprint)>,
    changes: Vec<String>,
    budgets: Vec<space::VolumeBudget>,
}

impl Plan {
    pub fn changes(&self) -> &[String] {
        &self.changes
    }
    pub fn target(&self) -> &Path {
        &self.root.path
    }
    pub fn budgets(&self) -> &[space::VolumeBudget] {
        &self.budgets
    }

    fn budget(&self) -> Result<Vec<space::VolumeBudget>> {
        if self.changes.is_empty() {
            return Ok(vec![]);
        }
        let allocation = |bytes| space::Allocation {
            directory: self.root.path.clone(),
            bytes,
            present: 0,
        };
        let mut cost = space::Plan::default();
        cost.scratch.extend([
            allocation(0),
            allocation(0),
            allocation(storage::encode(&self.next)?.len() as u64),
            allocation(storage::encode(&self.next.finished())?.len() as u64),
        ]);
        for (_, file) in self.backups.values() {
            cost.backups.push(allocation(file.size));
        }
        for row in &self.next.files {
            if row.changed()
                && let Some(file) = row.new_file()
            {
                cost.additions.push(allocation(file.size));
            }
        }
        space::check(&cost)
    }
}

/// Review a complete installed named pack, or restore all displaced originals
/// with None. This only reads the signed cache and the installation.
pub fn preview(
    root: &Path,
    data: &Release,
    pack: Option<&str>,
    control: &Control<'_>,
) -> Result<Plan> {
    preview_install(root, data, pack, &[], control)
}

/// Preview an activation alongside the approved list of missing downloads.
/// Only an exact signed source can be deferred, never a destination or backup.
pub fn preview_install(
    root: &Path,
    data: &Release,
    pack: Option<&str>,
    downloads: &[Entry],
    control: &Control<'_>,
) -> Result<Plan> {
    preview_with(root, data, pack, Downloads::Missing(downloads), control)
}

/// Accept named map cache replacements only from this installation's
/// reviewed plan. No loose map destination can also be a repair.
pub fn preview_changes(
    root: &Path,
    data: &Release,
    pack: Option<&str>,
    plan: &torrent::Plan,
    control: &Control<'_>,
) -> Result<Plan> {
    preview_with(root, data, pack, Downloads::Reviewed(plan), control)
}

fn preview_with(
    root: &Path,
    data: &Release,
    pack: Option<&str>,
    downloads: Downloads<'_>,
    control: &Control<'_>,
) -> Result<Plan> {
    data.recheck(control)?;
    let mut plan = review(root, data.manifest(), pack, downloads, control, || {
        data.previous_packs()
    })?;
    plan.release = Some(data.clone());
    Ok(plan)
}

fn review(
    root: &Path,
    bytes: &[u8],
    pack: Option<&str>,
    downloads: Downloads<'_>,
    control: &Control<'_>,
    history: impl FnOnce() -> Vec<Entry>,
) -> Result<Plan> {
    check_cancel(control)?;
    let root = Root::open(root)?;
    let prior = storage::read_state(&root)?;
    let profile = manifest::profiles(bytes)?
        .into_iter()
        .next()
        .context("Missing primary map profile")?;
    let ids: Vec<_> = manifest::choices(bytes, &profile)?
        .into_iter()
        .filter(|choice| choice.kind == Kind::Map)
        .map(|choice| choice.id)
        .collect();
    if let Some(id) = pack {
        packs::validate_pack_id(id)?;
        ensure!(ids.iter().any(|s| s == id), "Map pack {id} is unavailable");
    }
    let selected = manifest::resolve(bytes, &profile, &ids)?;
    let mut available = BTreeMap::new();
    let mut wanted = BTreeMap::new();
    for file in selected
        .files
        .iter()
        .filter(|e| e.path.starts_with("maps/packs/"))
    {
        let (id, name) = named(file)?;
        available.insert(&file.path, file);
        if pack == Some(id) {
            ensure!(
                wanted
                    .insert(name.to_ascii_lowercase(), file.clone())
                    .is_none(),
                "Duplicate map destination"
            );
        }
    }
    ensure!(
        pack.is_none() || !wanted.is_empty(),
        "Choose an installed named map pack"
    );
    let mut existing = BTreeMap::new();
    let previous = std::cell::LazyCell::new(history);
    for row in prior.iter().flat_map(|s| &s.files) {
        for file in row.before.iter().chain(&row.after) {
            if available.get(&file.path).copied() != Some(file) {
                ensure!(
                    previous.contains(file),
                    "Cannot verify the previous map source {}. Keep the current files and check the map catalog.",
                    file.path
                );
            }
        }
        existing.insert(row.name.to_ascii_lowercase(), row);
    }
    let names = storage::names(&root)?;
    let mut plan = Plan {
        root,
        release: None,
        prior: None,
        next: State {
            version: 1,
            pack: pack.map(str::to_owned),
            pending: true,
            files: vec![],
        },
        backups: BTreeMap::new(),
        changes: vec![],
        budgets: vec![],
    };
    let pending: BTreeMap<_, _> = downloads.entries().iter().map(|e| (&e.path, e)).collect();
    ensure!(
        pending.len() == downloads.entries().len(),
        "Duplicate pack download"
    );
    let keys: BTreeSet<_> = existing.keys().chain(wanted.keys()).cloned().collect();
    for (i, key) in keys.iter().enumerate() {
        check_cancel(control)?;
        let after = wanted.remove(key);
        let old = existing.get(key);
        let name = names
            .get(key)
            .map(String::as_str)
            .or_else(|| old.map(|r| r.name.as_str()))
            .or_else(|| after.as_ref()?.path.rsplit('/').next())
            .context("Missing map filename")?;
        let path = format!("maps/{name}");
        let actual = storage::current(&plan.root, &path, control)?;
        let (before, original) = if let Some(row) = old {
            ensure!(
                row.name == name,
                "Map filename changed: {name}. Restore its spelling and preview again."
            );
            let before = if actual == row.new_file() {
                row.after.clone()
            } else {
                ensure!(
                    prior.as_ref().is_some_and(|s| s.pending) && actual == row.old(),
                    "{path} has changed since activation. Save your edits elsewhere and restore the pack copy before switching maps."
                );
                row.before.clone()
            };
            if let Some(ref original) = row.original {
                storage::verify(
                    &plan.root,
                    &storage::backup(original)?,
                    Some(original),
                    control,
                )
                .with_context(|| {
                    format!("Restore the original backup for {path} before switching maps.")
                })?;
            }
            (before, row.original.clone())
        } else {
            if let Some(file) = &actual {
                let backup = storage::backup(file)?;
                match storage::current(&plan.root, &backup, control)? {
                    Some(cached) => ensure!(
                        &cached == file,
                        "Map backup damaged for {path}. Check the original backup."
                    ),
                    None => {
                        plan.backups.insert(backup, (path.clone(), file.clone()));
                    }
                }
            }
            (None, actual)
        };
        if let Some(file) = &after {
            let expected = if let Some(incoming) = pending.get(&file.path) {
                ensure!(*incoming == file, "Unexpected map download {}", file.path);
                downloads.previous(file).cloned()
            } else {
                Some(stamp(file))
            };
            storage::verify(&plan.root, &file.path, expected.as_ref(), control).with_context(
                || {
                    format!(
                        "Install or repair {} before activating this map pack.",
                        file.path
                    )
                },
            )?;
        }
        if before.is_some() || after.is_some() {
            let row = Row {
                name: name.into(),
                original,
                before,
                after,
            };
            if row.changed() {
                let action = match (&row.after, &row.original, &row.before) {
                    (None, None, _) => "Remove pack copy",
                    (None, Some(_), _) => "Restore original",
                    (Some(_), Some(_), None) => "Back up and replace",
                    (Some(_), _, Some(_)) => "Replace pack copy",
                    _ => "Install",
                };
                plan.changes.push(format!("{action} {path}"));
            }
            plan.next.files.push(row);
        }
        (control.progress)(i + 1, keys.len());
    }
    plan.next.validate()?;
    downloads.check_switch(&plan.root, plan.next.files.iter().map(Row::path))?;
    if plan.changes.is_empty()
        && (prior.is_some() || pack.is_some())
        && prior.as_ref() != Some(&plan.next.finished())
    {
        plan.changes.push("Save the reviewed map selection".into());
    }
    plan.prior = prior;
    plan.budgets = plan.budget()?;
    Ok(plan)
}

/// Validate both the reviewed targets and every source after installation
/// without writing anything. A combined review can check maps before graphics.
pub fn recheck(plan: &Plan, control: &Control<'_>) -> Result<()> {
    check_cancel(control)?;
    let root = &plan.root;
    root.check()?;
    crate::play::check_idle(&root.path)?;
    if let Some(release) = &plan.release {
        release.recheck(control)?;
    }
    storage::check_state(root, plan.prior.as_ref())?;
    plan.budget()?;
    let names = storage::names(root)?;
    for row in &plan.next.files {
        let path = row.path();
        ensure!(
            names
                .get(&row.name.to_ascii_lowercase())
                .is_none_or(|name| name == &row.name),
            "Map filename changed for {path}. Preview again."
        );
        storage::verify(root, &path, row.old().as_ref(), control)?;
        if let Some(file) = &row.after {
            storage::verify(root, &file.path, Some(&stamp(file)), control)?;
        }
        if let Some(file) = &row.original {
            let path = storage::backup(file)?;
            let expected = (!plan.backups.contains_key(&path)).then_some(file);
            storage::verify(root, &path, expected, control)?;
        }
    }
    check_cancel(control)?;
    storage::check_state(root, plan.prior.as_ref())
}

/// Commit only after the caller approves this exact review. Reserve the game
/// startup gate for the whole switch. A retry always requires a fresh preview.
pub fn apply(plan: &Plan, control: &Control<'_>) -> Result<usize> {
    check_cancel(control)?;
    if plan.changes.is_empty() {
        return Ok(0);
    }
    let root = &plan.root;
    root.check()?;
    let _gate = graphics::startup_lock(&root.path)?;
    let _graphics = graphics::launch_guard(&root.path)?;
    recheck(plan, control)?;
    for (backup, (source, file)) in &plan.backups {
        storage::publish(root, backup, None, source, file, control)?;
    }
    if !plan.backups.is_empty() {
        sync_dir(&root.path.join(".eq-launcher-maps"))?;
    }
    check_cancel(control)?;
    crate::play::check_idle(&root.path)?;
    storage::write_state(root, plan.prior.as_ref(), &plan.next)?;
    let mut idle = Instant::now();
    let mut changed = 0;
    for (i, row) in plan.next.files.iter().enumerate() {
        check_cancel(control)?;
        if idle.elapsed() >= Duration::from_millis(500) {
            crate::play::check_idle(&root.path)?;
            idle = Instant::now();
        }
        if row.changed() {
            let path = row.path();
            let before = row.old();
            if let Some(file) = &row.after {
                storage::publish(
                    root,
                    &path,
                    before.as_ref(),
                    &file.path,
                    &stamp(file),
                    control,
                )?;
            } else if let Some(original) = &row.original {
                storage::publish(
                    root,
                    &path,
                    before.as_ref(),
                    &storage::backup(original)?,
                    original,
                    control,
                )?;
            } else {
                storage::remove(
                    root,
                    &path,
                    before.as_ref().context("Missing previous map")?,
                    control,
                )?;
            }
            changed += 1;
        }
        (control.progress)(i + 1, plan.next.files.len());
    }
    check_cancel(control)?;
    for row in &plan.next.files {
        storage::verify(root, &row.path(), row.new_file().as_ref(), control)?;
    }
    check_cancel(control)?;
    storage::write_state(root, Some(&plan.next), &plan.next.finished())?;
    Ok(changed)
}
