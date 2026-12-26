//! Reviewed upgrades of a quiescent launcher-managed installation. Retiring
//! a patch member ends tracking without deleting it. Each rename is atomic.
//! A process crash can require recovery from the retained backup.
use super::super::{INVENTORY, active, inventory};
use super::{Package, archive};
use crate::{
    Control, Entry, Kind, fingerprint,
    lock::Lock,
    manifest,
    repair::{Root, check_mounts},
    space::{self, Allocation, VolumeBudget},
};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

const INVENTORY_LIMIT: u64 = 16 << 20;
const LOCK: &str = ".eq-launcher-p99-update.lock";
const LAYOUT: &str = "P99 file list changed. This update requires a fresh installation.";
const MANAGED: &str = "Expected a launcher-managed Titanium P99 installation";

#[derive(Clone, Debug)]
struct Replacement {
    // A new member or missing default is a create-only operation.
    before: Option<Entry>,
    after: Entry,
}

#[derive(Clone, Debug)]
pub struct Plan {
    root: Root,
    package: Package,
    previous: u32,
    unchanged: Vec<Entry>,
    preserved: Vec<Entry>,
    replacements: Vec<Replacement>,
    document: Vec<u8>,
    changes: Vec<String>,
    budgets: Vec<VolumeBudget>,
}

impl Plan {
    pub fn changes(&self) -> &[String] {
        &self.changes
    }

    pub fn budgets(&self) -> &[VolumeBudget] {
        &self.budgets
    }

    pub fn version(&self) -> u32 {
        self.package.version()
    }

    fn budget(&self) -> Result<Vec<VolumeBudget>> {
        self.remaining_budget(true)
    }

    fn remaining_budget(&self, include_stage: bool) -> Result<Vec<VolumeBudget>> {
        let alloc = |bytes| Allocation {
            directory: self.root.path.clone(),
            bytes,
            present: 0,
        };
        let mut costs = space::Plan::default();
        // The full archive is staged, including files that won't be installed.
        if include_stage {
            for item in self.package.items.iter() {
                costs.additions.push(alloc(item.size));
            }
            costs.additions.push(alloc(self.document.len() as u64));
        }
        for file in self.replacements.iter().filter_map(|r| r.before.as_ref()) {
            costs.backups.push(alloc(file.size));
        }
        // Two temporary trees, lock and all reviewed archive subdirectories.
        costs.scratch.extend(std::iter::repeat_n(alloc(0), 128));
        space::check(&costs)
    }

    fn recheck(&self, updated: bool, control: &Control<'_>) -> Result<()> {
        self.root.check()?;
        for change in &self.replacements {
            if updated {
                verify(&self.root, &change.after, control)?;
            } else if let Some(before) = &change.before {
                verify(&self.root, before, control)?;
            } else {
                active(control)?;
                ensure!(
                    size(&self.root, &change.after)?.is_none(),
                    "A reviewed file appeared: {}",
                    change.after.path
                );
            }
        }
        for file in &self.preserved {
            active(control)?;
            ensure!(
                size(&self.root, file)?.is_some(),
                "A preserved file disappeared: {}",
                file.path
            );
        }
        for file in &self.unchanged {
            verify(&self.root, file, control)?;
        }
        active(control)
    }
}

fn entry(path: &str, bytes: &[u8]) -> Entry {
    use std::fmt::Write;
    let mut sha256 = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(sha256, "{byte:02x}").expect("writing to a String");
    }
    Entry {
        component: "titanium".into(),
        kind: Kind::Required,
        path: path.into(),
        size: bytes.len() as u64,
        sha256,
    }
}

fn size(root: &Root, file: &Entry) -> Result<Option<u64>> {
    check_mounts(root, file)?;
    root.size(file, false)
}

fn verify(root: &Root, file: &Entry, control: &Control<'_>) -> Result<()> {
    active(control)?;
    ensure!(
        size(root, file)? == Some(file.size),
        "Missing or changed file {}",
        file.path
    );
    let actual = fingerprint(&root.path.join(&file.path), control)?;
    ensure!(
        actual.size == file.size && actual.sha256 == file.sha256,
        "Modified file {}. Update stopped to preserve your changes.",
        file.path
    );
    Ok(())
}

pub(in crate::titanium) fn read_inventory(root: &Root) -> Result<Option<Vec<u8>>> {
    let Some(size) = size(root, &entry(INVENTORY, &[]))? else {
        return Ok(None);
    };
    ensure!(size <= INVENTORY_LIMIT, "Oversized Titanium inventory");
    let mut bytes = Vec::new();
    File::open(root.path.join(INVENTORY))?
        .take(INVENTORY_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(size == bytes.len() as u64, "Titanium inventory changed");
    root.check()?;
    Ok(Some(bytes))
}

fn managed(root: &Root) -> Result<(Entry, u32, Vec<Entry>)> {
    let bytes = read_inventory(root)?.context(MANAGED)?;
    let selected = manifest::resolve(&bytes, "titanium", &[])?;
    let version = selected
        .revision
        .strip_prefix("titanium-p99-v")
        .context(MANAGED)?
        .parse::<u32>()
        .context(MANAGED)?;
    ensure!(version >= 62, MANAGED);
    // Compare against the generator including the original file ordering.
    // This rejects extra profiles, optional layers and alternate ownership.
    let doc: serde_json::Value = serde_json::from_slice(&bytes)?;
    let files: Vec<Entry> = serde_json::from_value(doc["files"].clone())?;
    ensure!(
        files.len() == selected.files.len()
            && doc == serde_json::from_slice::<serde_json::Value>(&inventory(&files)?)?,
        MANAGED
    );
    Ok((entry(INVENTORY, &bytes), version, files))
}

pub fn preview(root: &Path, package: Package, control: &Control<'_>) -> Result<Plan> {
    active(control)?;
    let root = Root::open(root)?;
    let (before, previous, installed) = managed(&root)?;
    let version = package.version();
    ensure!(
        version > previous,
        "P99 v{previous} is already installed or newer than the selected package"
    );
    let mut expected: BTreeMap<_, _> = package.items.iter().map(|i| (i.path.as_str(), i)).collect();
    let old = format!("p99-v{previous}");
    let new = format!("p99-v{version}");
    ensure!(
        super::REQUIRED.iter().all(|name| installed
            .iter()
            .any(|f| f.component == old && f.path.eq_ignore_ascii_case(name))),
        MANAGED
    );
    let mut files = Vec::with_capacity(installed.len());
    let mut occupied = std::collections::BTreeSet::new();
    let mut unchanged = vec![];
    let mut defaults = vec![];
    let mut replacements = vec![];
    let mut changes = vec![format!(
        "Back up replaced files and {INVENTORY} in .eq-launcher-p99-v{previous}-backup-*"
    )];
    // Only the reviewed package authorizes patch paths for file operations.
    for mut file in installed {
        active(control)?;
        let key = file.path.to_ascii_lowercase();
        ensure!(
            key != INVENTORY.to_ascii_lowercase() && !package.disable.contains(&key),
            MANAGED
        );
        occupied.insert(key);
        if file.component == "titanium" {
            files.push(file);
            continue;
        }
        ensure!(file.component == old, MANAGED);
        let Some(item) = expected.remove(file.path.as_str()) else {
            // Never open, move or remove a path authorized only by an old receipt.
            changes.push(format!("Stop tracking {} (leave in place)", file.path));
            continue;
        };
        ensure!(file.size <= 32 << 20, "Oversized installed P99 entry");
        let original = file.clone();
        file.component.clone_from(&new);
        if crate::scan::preserve_existing(&file.path) {
            defaults.push((files.len(), item));
        } else if file.size == item.size && file.sha256 == item.sha256 {
            unchanged.push(original);
        } else {
            file.size = item.size;
            file.sha256.clone_from(&item.sha256);
            // A manual patch or repair may already have put this member in place.
            // Recheck it at commit like every other unchanged member.
            if size(&root, &file)? == Some(file.size)
                && fingerprint(&root.path.join(&file.path), control)?.sha256 == file.sha256
            {
                unchanged.push(file.clone());
                files.push(file);
                continue;
            }
            changes.push(format!(
                "Replace {} ({} → {} bytes)",
                file.path, original.size, file.size
            ));
            replacements.push(Replacement {
                before: Some(original),
                after: file.clone(),
            });
        }
        files.push(file);
    }
    // Do not claim Titanium paths or treat a case-only rename as a new file.
    for item in expected.values() {
        let key = item.path.to_ascii_lowercase();
        ensure!(
            key != INVENTORY.to_ascii_lowercase() && !occupied.contains(&key),
            LAYOUT
        );
        let file = package.entry(item);
        if crate::scan::preserve_existing(&file.path) {
            defaults.push((files.len(), *item));
        } else if size(&root, &file)?.is_some() {
            // Already manually installed? Adopt it only if it matches the new package.
            verify(&root, &file, control).with_context(|| {
                format!(
                    "A different file already exists at {}. Move it aside before updating.",
                    file.path
                )
            })?;
            unchanged.push(file.clone());
        } else {
            changes.push(format!("Install {}", file.path));
            replacements.push(Replacement {
                before: None,
                after: file.clone(),
            });
        }
        files.push(file);
    }
    // Keep user settings out of the inventory and backup. Preserve the prior
    // expected bytes when present, or install only the reviewed ZIP default.
    let mut preserved = vec![];
    for (index, item) in defaults {
        let file = &mut files[index];
        active(control)?;
        if size(&root, file)?.is_some() {
            if file.path.eq_ignore_ascii_case("eqhost.txt") {
                changes.push("Keep existing eqhost.txt for login routing".into());
            }
            preserved.push(file.clone());
        } else {
            file.size = item.size;
            file.sha256.clone_from(&item.sha256);
            changes.push(format!("Install missing {}", file.path));
            replacements.push(Replacement {
                before: None,
                after: file.clone(),
            });
        }
    }
    // Changing which original assets are disabled still requires fresh setup.
    let backups = super::disabled_backups(&files);
    ensure!(backups.keys().eq(package.disable.iter()), LAYOUT);
    unchanged.extend(backups.into_values().cloned());
    let document = inventory(&files)?;
    ensure!(
        document.len() as u64 <= INVENTORY_LIMIT,
        "Oversized updated inventory"
    );
    let selection = manifest::resolve(&document, "titanium", &[])?;
    ensure!(
        selection.revision == format!("titanium-p99-v{version}"),
        MANAGED
    );
    replacements.push(Replacement {
        before: Some(before),
        after: entry(INVENTORY, &document),
    });
    changes.push(format!(
        "Update {INVENTORY} from P99 v{previous} to v{version}"
    ));
    let mut plan = Plan {
        root,
        package,
        previous,
        unchanged,
        preserved,
        replacements,
        document,
        changes,
        budgets: vec![],
    };
    plan.recheck(false, control)?;
    plan.budgets = plan.budget()?;
    active(control)?;
    Ok(plan)
}

fn backup_entry(file: &Entry) -> Entry {
    Entry {
        path: format!("{}.original", file.path),
        ..file.clone()
    }
}

fn backup(root: &Root, dest: &Root, file: &Entry, control: &Control<'_>) -> Result<()> {
    root.check()?;
    dest.check()?;
    verify(root, file, control)?;
    let copy = backup_entry(file);
    check_mounts(dest, &copy)?;
    ensure!(dest.size(&copy, true)?.is_none(), "Backup already exists");
    let mut output = File::create_new(dest.path.join(&copy.path))?;
    let source = File::open(root.path.join(&file.path))?;
    ensure!(
        io::copy(&mut source.take(file.size + 1), &mut output)? == file.size,
        "File changed during backup"
    );
    output.sync_all()?;
    drop(output);
    verify(dest, &copy, control)
}

fn replace(
    root: &Root,
    from: &Entry,
    source: &Root,
    to: &Entry,
    control: &Control<'_>,
) -> Result<()> {
    source.check()?;
    root.check()?;
    verify(source, to, control)?;
    verify(root, from, control)?;
    active(control)?;
    fs::rename(source.path.join(&to.path), root.path.join(&from.path))
        .with_context(|| format!("Could not replace {}", from.path))
}

/// Apply only after the caller has obtained approval for this exact plan.
pub fn apply(plan: &Plan, control: &Control<'_>) -> Result<()> {
    active(control)?;
    let root = &plan.root;
    root.check()?;
    crate::play::check_idle(&root.path)?;
    let lock = entry(LOCK, &[]);
    ensure!(
        size(root, &lock)?.unwrap_or(0) == 0,
        "Unexpected P99 lock contents"
    );
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.path.join(LOCK))?;
    let _lock = Lock::exclusive(file).context("Another P99 update is in progress")?;
    plan.recheck(false, control)?;
    plan.budget()?;

    let stage = tempfile::Builder::new()
        .prefix(".eq-launcher-p99-stage-")
        .tempdir_in(&root.path)?;
    let staged = Root::open(stage.path())?;
    archive::extract(
        &plan.package.bytes,
        &staged.path,
        &plan.package.items,
        control,
    )?;
    active(control)?;
    root.check()?;
    staged.check()?;
    File::create_new(staged.path.join(INVENTORY))?.write_all(&plan.document)?;
    plan.remaining_budget(false)?;
    let mut saved = tempfile::Builder::new()
        .prefix(&format!(".eq-launcher-p99-v{}-backup-", plan.previous))
        .tempdir_in(&root.path)?;
    let backups = Root::open(saved.path())?;
    for change in &plan.replacements {
        verify(&staged, &change.after, control)?;
        if let Some(before) = &change.before {
            backup(root, &backups, before, control)?;
        }
    }
    crate::play::check_idle(&root.path)?;
    plan.recheck(false, control)?;
    // A panic in a progress callback must not discard the only verified
    // backup. Re-enable automatic cleanup only after a complete rollback.
    saved.disable_cleanup(true);
    let mut committed = 0;
    let result = (|| -> Result<()> {
        for change in &plan.replacements {
            if let Some(before) = &change.before {
                verify(&backups, &backup_entry(before), control)?;
                replace(root, before, &staged, &change.after, control)?;
            } else {
                let file = &change.after;
                root.check()?;
                staged.check()?;
                verify(&staged, file, control)?;
                check_mounts(root, file)?;
                ensure!(
                    root.size(file, true)?.is_none(),
                    "File appeared during update"
                );
                active(control)?;
                tempfile::TempPath::try_from_path(staged.path.join(&file.path))?
                    .persist_noclobber(root.path.join(&file.path))
                    .map_err(|e| e.error)?;
            }
            committed += 1;
            (control.progress)(committed, plan.replacements.len());
            active(control)?;
        }
        plan.recheck(true, control)
    })();
    if let Err(error) = result {
        let rollback = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let mut failed = vec![];
        for change in plan.replacements[..committed].iter().rev() {
            let restored = if let Some(before) = &change.before {
                replace(
                    root,
                    &change.after,
                    &backups,
                    &backup_entry(before),
                    &rollback,
                )
            } else {
                // Leave any concurrent customization in place.
                root.check()
                    .and_then(|()| verify(root, &change.after, &rollback))
                    .and_then(|()| {
                        fs::remove_file(root.path.join(&change.after.path)).map_err(Into::into)
                    })
            };
            if restored.is_err() {
                failed.push(change.after.path.as_str());
            }
        }
        if !failed.is_empty() {
            return Err(error.context(format!(
                "Rollback incomplete for {}. Backup retained in {}",
                failed.join(", "),
                saved.path().display()
            )));
        }
        saved.disable_cleanup(false);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, path::PathBuf, sync::atomic::Ordering};
    use tempfile::TempDir;
    use zip::{ZipWriter, write::SimpleFileOptions};

    const DISABLED: [&str; 2] = ["arena.eqg", "testzone_EnvironmentEmitters.txt"];

    const PATCH: [&str; 4] = [
        "dsetup.dll",
        "spells_us.txt",
        "eqhost.txt",
        "Resources/GlobalLoad.txt",
    ];

    fn control() -> Control<'static> {
        static CANCEL: AtomicBool = AtomicBool::new(false);
        Control {
            cancel: &CANCEL,
            progress: &|_, _| {},
        }
    }

    fn package(version: u32, names: &[&str]) -> Result<Package> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for &name in names {
            zip.start_file(name, SimpleFileOptions::default())?;
            zip.write_all(if name == PATCH[3] { b"old" } else { b"new" })?;
        }
        let mut package = Package::review(
            version,
            zip.finish()?.into_inner(),
            "synthetic".into(),
            None,
        )?;
        package.disable = DISABLED.iter().map(|s| s.to_ascii_lowercase()).collect();
        Ok(package)
    }

    fn install() -> Result<TempDir> {
        install_with(&PATCH)
    }

    fn install_with(paths: &[&str]) -> Result<TempDir> {
        let root = tempfile::tempdir()?;
        let mut files = vec![];
        for name in DISABLED {
            files.push(entry(
                &format!("Titanium.stock/{}.original", name.to_ascii_uppercase()),
                b"old",
            ));
        }
        for &name in paths {
            let mut file = entry(name, b"old");
            file.component = "p99-v62".into();
            if name.starts_with("uifiles/") {
                file.kind = Kind::Skin;
            }
            files.push(file);
        }
        for file in &files {
            let path = root.path().join(&file.path);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, b"old")?;
        }
        fs::write(root.path().join(INVENTORY), inventory(&files)?)?;
        fs::write(root.path().join("eqhost.txt"), b"custom routing")?;
        fs::write(root.path().join("credentials.ini"), b"private")?;
        Ok(root)
    }

    fn backup_dirs(root: &Path) -> Vec<PathBuf> {
        fs::read_dir(root)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".eq-launcher-p99-v62-backup-")
            })
            .map(|e| e.path())
            .collect()
    }

    #[test]
    fn disabling_or_reenabling_a_stock_asset_requires_new_setup() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let original = fs::read(root.join(INVENTORY))?;
        for add in [true, false] {
            let mut patch = package(63, &PATCH)?;
            if add {
                patch.disable.insert("nextzone.eqg".into());
            } else {
                patch.disable.clear();
            }
            let err = preview(root, patch, &control()).unwrap_err();
            assert_eq!(err.to_string(), LAYOUT);
            assert_eq!(fs::read(root.join(INVENTORY))?, original);
        }
        Ok(())
    }

    #[test]
    fn lost_backup_reserve_preserves_originals() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let old = fs::read(root.join(INVENTORY))?;
        let plan = preview(root, package(63, &PATCH)?, &control())?;
        let result = space::with_available(&[u64::MAX, 0], || apply(&plan, &control()));
        assert!(result.unwrap_err().to_string().contains("shortfall"));
        assert_eq!(fs::read(root.join(INVENTORY))?, old);
        assert!(backup_dirs(root).is_empty());
        for path in &PATCH[..2] {
            assert_eq!(fs::read(root.join(path))?, b"old");
        }
        Ok(())
    }

    #[test]
    fn read_only_preview_and_verified_upgrade_preserve_user_files() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let previous = fs::read(root.join(INVENTORY))?;
        let plan = preview(root, package(63, &PATCH)?, &control())?;
        assert_eq!(plan.version(), 63);
        assert!(!plan.budgets().is_empty());
        assert!(plan.changes().iter().any(|s| s.contains("dsetup.dll")));
        assert!(!root.join(LOCK).exists() && backup_dirs(root).is_empty());
        assert_eq!(fs::read(root.join(INVENTORY))?, previous);
        apply(&plan, &control())?;
        let backups = backup_dirs(root);
        assert_eq!(backups.len(), 1);
        assert_eq!(
            fs::read(backups[0].join("Titanium.inventory.json.original"))?,
            previous
        );
        for path in &PATCH[..2] {
            assert_eq!(fs::read(root.join(path))?, b"new");
            assert_eq!(
                fs::read(backups[0].join(format!("{path}.original")))?,
                b"old"
            );
        }
        assert_eq!(fs::read(root.join(PATCH[2]))?, b"custom routing");
        assert_eq!(fs::read(root.join("credentials.ini"))?, b"private");
        assert_eq!(fs::read(root.join(PATCH[3]))?, b"old");
        let (_, version, files) = managed(&Root::open(root)?)?;
        assert_eq!(version, 63);
        assert!(
            files
                .iter()
                .all(|f| f.component == "titanium" || f.component == "p99-v63")
        );
        assert!(apply(&plan, &control()).is_err());
        assert!(preview(root, package(63, &PATCH)?, &control()).is_err());
        let next = preview(root, package(64, &PATCH)?, &control())?;
        apply(&next, &control())?;
        assert!(preview(root, package(63, &PATCH)?, &control()).is_err());
        Ok(())
    }

    #[test]
    fn update_keeps_customized_defaults_and_restores_only_missing_files() -> Result<()> {
        let ui = [
            "uifiles/default/Arrow.cur",
            "uifiles/velious/defaults.ini",
            "uifiles/default/TargetIndicator.ini",
            "uifiles/velious/desktop.ini",
        ];
        let names = [PATCH.as_slice(), ui.as_slice()].concat();
        let dir = install_with(&names)?;
        let root = dir.path();
        for path in ui {
            fs::write(root.join(path), b"personal")?;
        }
        let plan = preview(root, package(63, &names)?, &control())?;
        fs::write(root.join(PATCH[2]), b"new routing")?;
        apply(&plan, &control())?;
        let backups = backup_dirs(root);
        assert_eq!(backups.len(), 1);
        let (_, version, files) = managed(&Root::open(root)?)?;
        assert_eq!(version, 63);
        assert_eq!(fs::read(root.join(PATCH[2]))?, b"new routing");
        for path in ui {
            assert_eq!(fs::read(root.join(path))?, b"personal");
            assert!(!backups[0].join(format!("{path}.original")).exists());
            let record = files.iter().find(|e| e.path == path).unwrap();
            assert_eq!(record.sha256, entry(path, b"old").sha256);
            fs::remove_file(root.join(path))?;
        }
        fs::remove_file(root.join(PATCH[2]))?;
        let next = preview(root, package(64, &names)?, &control())?;
        apply(&next, &control())?;
        let (_, version, files) = managed(&Root::open(root)?)?;
        assert_eq!(version, 64);
        for path in ui.into_iter().chain([PATCH[2]]) {
            assert_eq!(fs::read(root.join(path))?, b"new");
            let record = files.iter().find(|e| e.path == path).unwrap();
            assert_eq!(record.sha256, entry(path, b"new").sha256);
        }
        Ok(())
    }

    #[test]
    fn update_never_overwrites_settings_that_appear_after_review() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let route = root.join(PATCH[2]);
        let preserve = preview(root, package(63, &PATCH)?, &control())?;
        fs::remove_file(&route)?;
        assert!(apply(&preserve, &control()).is_err());
        let install = preview(root, package(63, &PATCH)?, &control())?;
        fs::write(&route, b"custom")?;
        assert!(apply(&install, &control()).is_err());
        assert_eq!(fs::read(&route)?, b"custom");
        fs::remove_file(&route)?;
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|n, total| {
                if n == 1
                    && total == install.replacements.len()
                    && fs::read(root.join(PATCH[0])).unwrap() == b"new"
                {
                    fs::write(&route, b"custom").unwrap();
                }
            },
        };
        assert!(apply(&install, &control).is_err());
        assert_eq!(fs::read(&route)?, b"custom");
        assert_eq!(fs::read(root.join(PATCH[0]))?, b"old");
        assert!(backup_dirs(root).is_empty());
        Ok(())
    }

    #[test]
    fn rollback_removes_only_unchanged_new_defaults() -> Result<()> {
        for customize in [false, true] {
            let dir = install()?;
            let root = dir.path();
            let route = root.join(PATCH[2]);
            fs::remove_file(&route)?;
            let plan = preview(root, package(63, &PATCH)?, &control())?;
            let cancel = AtomicBool::new(false);
            let control = Control {
                cancel: &cancel,
                progress: &|_, _| {
                    if route.exists() {
                        if customize {
                            fs::write(&route, b"custom").unwrap();
                        }
                        cancel.store(true, Ordering::Relaxed);
                    }
                },
            };
            assert!(apply(&plan, &control).is_err());
            assert!(cancel.load(Ordering::Relaxed));
            if customize {
                assert_eq!(fs::read(&route)?, b"custom");
            } else {
                assert!(!route.exists());
            }
            assert_eq!(fs::read(root.join(PATCH[0]))?, b"old");
        }
        Ok(())
    }

    #[test]
    #[ignore = "Uses local release manifests and patch ZIPs in EQ_PATCH_TEST_DIR"]
    fn upgrade_between_real_packages_in_a_disposable_folder() -> Result<()> {
        use crate::titanium::p99;
        let data =
            PathBuf::from(std::env::var_os("EQ_PATCH_TEST_DIR").context("Set EQ_PATCH_TEST_DIR")?);
        let package = |name: &str| -> Result<Package> {
            let release =
                manifest::p99_release(&fs::read(data.join(name))?)?.context("No P99 release")?;
            p99::acquire(&data, &release, &control(), || {
                anyhow::bail!("Missing test ZIP for v{}", release.version)
            })
        };
        let before = package("previous.json")?;
        let after = package("manifest.json")?;
        let dir = tempfile::tempdir()?;
        let install_patch = |pkg: &Package, subdir: &str| -> Result<PathBuf> {
            let root = dir.path().join(subdir);
            fs::create_dir(&root)?;
            let mut files = vec![];
            for path in &pkg.disable {
                fs::write(root.join(path), b"stock")?;
                files.push(entry(path, b"stock"));
            }
            p99::apply(pkg, &root, &mut files, &control())?;
            fs::write(root.join(INVENTORY), inventory(&files)?)?;
            Ok(root)
        };
        let root = install_patch(&before, "upgrade")?;
        let fresh = install_patch(&after, "fresh")?;
        fs::write(root.join("eqhost.txt"), b"custom route")?;
        let plan = preview(&root, after.clone(), &control())?;
        eprintln!(
            "v{} to v{}: {:?}",
            before.version,
            after.version,
            plan.changes()
        );
        apply(&plan, &control())?;
        let (_, version, updated) = managed(&Root::open(&root)?)?;
        let (_, _, clean) = managed(&Root::open(&fresh)?)?;
        assert_eq!(version, after.version);
        assert_eq!(fs::read(root.join("eqhost.txt"))?, b"custom route");
        let by_path = |files: Vec<Entry>| {
            files
                .into_iter()
                .map(|e| (e.path.clone(), e))
                .collect::<BTreeMap<_, _>>()
        };
        let updated = by_path(updated);
        let clean = by_path(clean);
        assert!(clean.keys().eq(updated.keys()));
        for (path, file) in &clean {
            if !crate::scan::preserve_existing(path) {
                assert_eq!(file, &updated[path]);
                verify(&Root::open(&root)?, file, &control())?;
            }
        }
        for item in before.items.iter().filter(|i| !clean.contains_key(&i.path)) {
            verify(&Root::open(&root)?, &before.entry(item), &control())?;
        }
        assert!(preview(&root, after, &control()).is_err());
        Ok(())
    }

    #[test]
    fn retire_old_members_without_deleting_and_install_new_members() -> Result<()> {
        let mut paths = PATCH;
        paths[3] = "new_assets.s3d";
        let dir = install()?;
        let root = dir.path();
        fs::write(root.join(PATCH[3]), b"personal")?;
        let plan = preview(root, package(64, &paths)?, &control())?;
        assert!(plan.changes().iter().any(|s| s.contains("Stop tracking")));
        assert!(!root.join(paths[3]).exists());
        apply(&plan, &control())?;
        assert_eq!(fs::read(root.join(PATCH[3]))?, b"personal");
        assert_eq!(fs::read(root.join(paths[3]))?, b"new");
        let (_, v, files) = managed(&Root::open(root)?)?;
        assert_eq!(v, 64);
        assert!(!files.iter().any(|f| f.path == PATCH[3]));
        assert!(
            files
                .iter()
                .any(|f| f.path == paths[3] && f.component == "p99-v64")
        );
        Ok(())
    }

    #[test]
    fn already_patched_members_are_adopted_but_edits_still_block() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        fs::write(root.join(PATCH[0]), b"new")?;
        let plan = preview(root, package(64, &PATCH)?, &control())?;
        assert!(!plan.replacements.iter().any(|r| r.after.path == PATCH[0]));
        fs::write(root.join(PATCH[0]), b"mod")?;
        assert!(apply(&plan, &control()).is_err());
        assert!(preview(root, package(64, &PATCH)?, &control()).is_err());
        assert_eq!(fs::read(root.join(PATCH[0]))?, b"mod");
        assert_eq!(fs::read(root.join(PATCH[1]))?, b"old");
        Ok(())
    }

    #[test]
    fn new_members_do_not_clobber_conflicts_or_late_writes() -> Result<()> {
        let mut paths = PATCH.to_vec();
        paths.push("extra.txt");
        let dir = install()?;
        let root = dir.path();
        let extra = root.join("extra.txt");
        let plan = preview(root, package(64, &paths)?, &control())?;
        fs::write(&extra, b"personal")?;
        assert!(apply(&plan, &control()).is_err());
        assert!(preview(root, package(64, &paths)?, &control()).is_err());
        assert_eq!(fs::read(&extra)?, b"personal");
        fs::write(&extra, b"new")?;
        let plan = preview(root, package(64, &paths)?, &control())?;
        assert!(
            !plan
                .replacements
                .iter()
                .any(|r| r.after.path == "extra.txt")
        );
        apply(&plan, &control())?;
        assert_eq!(fs::read(&extra)?, b"new");
        Ok(())
    }

    #[test]
    fn reject_forged_paths_and_unmanaged_profiles() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let path = root.join(INVENTORY);
        let old = fs::read(&path)?;
        let mut doc: serde_json::Value = serde_json::from_slice(&old)?;
        doc["profiles"][0]["server"] = "eqemu".into();
        fs::write(&path, serde_json::to_vec(&doc)?)?;
        assert!(preview(root, package(63, &PATCH)?, &control()).is_err());
        doc["profiles"][0]["server"] = "p99".into();
        doc["files"][DISABLED.len()]["path"] = "credentials.ini".into();
        fs::write(&path, serde_json::to_vec(&doc)?)?;
        let err = preview(root, package(63, &PATCH)?, &control()).unwrap_err();
        assert_eq!(err.to_string(), MANAGED);
        assert_eq!(fs::read(root.join("credentials.ini"))?, b"private");
        Ok(())
    }

    #[test]
    fn lock_and_stale_preview_cannot_overwrite_edits() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let plan = preview(root, package(63, &PATCH)?, &control())?;
        let lock = File::create_new(root.join(LOCK))?;
        lock.try_lock()?;
        assert!(apply(&plan, &control()).is_err());
        drop(lock);
        for path in [
            PATCH[1],
            PATCH[3],
            "Titanium.stock/ARENA.EQG.original",
            INVENTORY,
        ] {
            let path = root.join(path);
            let old = fs::read(&path)?;
            fs::write(&path, b"mod")?;
            assert!(preview(root, package(63, &PATCH)?, &control()).is_err());
            assert!(apply(&plan, &control()).is_err());
            assert_eq!(fs::read(&path)?, b"mod");
            fs::write(path, old)?;
        }
        assert!(backup_dirs(root).is_empty());
        assert_eq!(fs::read(root.join(PATCH[0]))?, b"old");
        Ok(())
    }

    #[test]
    fn cancellation_rolls_back_even_after_inventory_publication() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let plan = preview(root, package(63, &PATCH)?, &control())?;
        let original = fs::read(root.join(INVENTORY))?;
        for stop in 1..=plan.replacements.len() {
            let cancel = AtomicBool::new(false);
            let control = Control {
                cancel: &cancel,
                progress: &|n, total| {
                    if total == plan.replacements.len() && n == stop {
                        cancel.store(true, Ordering::Relaxed);
                    }
                },
            };
            let error = apply(&plan, &control).expect_err("Expected cancellation");
            assert!(
                cancel.load(Ordering::Relaxed),
                "Failed before cancellation at replacement {stop}: {error:#}"
            );
            assert_eq!(
                error.to_string(),
                "Installation cancelled",
                "Replacement {stop}: {error:#}"
            );
            assert_eq!(fs::read(root.join(INVENTORY))?, original);
            assert_eq!(fs::read(root.join(PATCH[0]))?, b"old");
            assert_eq!(fs::read(root.join(PATCH[1]))?, b"old");
            assert!(backup_dirs(root).is_empty());
        }
        Ok(())
    }

    #[test]
    fn interrupted_publication_keeps_verified_backup() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let plan = preview(root, package(63, &PATCH)?, &control())?;
        let interrupted = std::panic::catch_unwind(|| {
            apply(
                &plan,
                &Control {
                    cancel: &AtomicBool::new(false),
                    progress: &|n, total| {
                        if n == 1 && total == plan.replacements.len() {
                            panic!("simulated callback failure");
                        }
                    },
                },
            )
        });
        assert!(interrupted.is_err());
        assert_eq!(fs::read(root.join(PATCH[0]))?, b"new");
        assert_eq!(
            fs::read(backup_dirs(root)[0].join("dsetup.dll.original"))?,
            b"old"
        );
        Ok(())
    }

    #[test]
    fn rollback_keeps_concurrent_edit_and_retains_backup() -> Result<()> {
        let dir = install()?;
        let root = dir.path();
        let plan = preview(root, package(63, &PATCH)?, &control())?;
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|n, total| {
                if n == 1 && total == plan.replacements.len() {
                    fs::write(root.join(PATCH[0]), b"mod").unwrap();
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        };
        let err = apply(&plan, &control).unwrap_err();
        assert!(err.to_string().contains("Rollback incomplete"));
        assert_eq!(fs::read(root.join(PATCH[0]))?, b"mod");
        assert_eq!(
            fs::read(backup_dirs(root)[0].join("dsetup.dll.original"))?,
            b"old"
        );
        Ok(())
    }
}
