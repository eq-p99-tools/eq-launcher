//! The durable intent is published before the first staged byte. A backup
//! keeps the original bytes and its fingerprint in journal.json. A process
//! exit leaves a per-run folder. Rescan and re-preview with the donor. Never
//! trust a journal, backup or abandoned .part as an authorized source.
//!
//! Publication is per file. For an interrupted replacement the destination
//! is either the original or the verified replacement. No automatic rollback
//! may clobber subsequent edits. To retrieve an original manually, verify its
//! SHA-256 against the journal and copy it out under a new name.
use super::*;
use crate::space::{self, Allocation, VolumeBudget};
use serde::{Deserialize, Serialize};
use tempfile::{NamedTempFile, TempDir};

const PREFIX: &str = ".eq-launcher-repair-";
const RECORD: &str = "journal.json";
const COMPLETE: &str = "complete";
const LIMIT: u64 = 16 << 20;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    files: Vec<Entry>,
    originals: HashMap<String, Fingerprint>,
}

fn encode(
    files: impl Iterator<Item = Entry>,
    originals: &HashMap<String, Fingerprint>,
) -> Result<Vec<u8>> {
    let data = serde_json::to_vec(&Record {
        version: 1,
        files: files.collect(),
        originals: originals.clone(),
    })?;
    ensure!(data.len() as u64 <= LIMIT, "Repair journal exceeds 16 MiB");
    Ok(data)
}

fn operations(plan: &Plan) -> impl Iterator<Item = &Entry> {
    plan.additions.iter().chain(&plan.replacements)
}

pub(super) fn reserve(
    cost: &mut space::Plan,
    root: &Root,
    files: impl Iterator<Item = Entry>,
    before: &HashMap<String, Fingerprint>,
) -> Result<()> {
    let alloc = |bytes| Allocation {
        directory: root.path.clone(),
        bytes,
        present: 0,
    };
    let bytes = encode(files, before)?.len() as u64;
    // Directory, journal and completion marker. The temporary replacement
    // itself becomes the installed file without a second copy.
    cost.scratch.extend([alloc(0), alloc(bytes), alloc(0)]);
    cost.backups
        .extend(before.values().map(|old| alloc(old.size)));
    Ok(())
}

pub(super) fn budget(plan: &Plan) -> Result<Vec<VolumeBudget>> {
    if operations(plan).next().is_none() {
        return Ok(vec![]);
    }
    let mut cost = space::Plan::default();
    let alloc = |bytes| Allocation {
        directory: plan.target.path.clone(),
        bytes,
        present: 0,
    };
    let mut missing = HashSet::new();
    for file in operations(plan) {
        check_mounts(&plan.target, file)?;
        cost.additions.push(alloc(file.size));
        for (end, _) in file.path.match_indices('/') {
            let path = &file.path[..end];
            if missing.insert(path) && !plan.target.path.join(path).try_exists()? {
                cost.additions.push(alloc(0));
            }
        }
    }
    reserve(
        &mut cost,
        &plan.target,
        operations(plan).cloned(),
        &plan.before,
    )?;
    space::check(&cost)
}

pub(crate) fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(all(unix, not(target_os = "macos")))]
    File::open(path)?.sync_all()?;
    // std::fs::File::sync_all uses Apple's F_FULLFSYNC even on directories.
    // Keep full sync for file data, but use fsync for directory entries.
    #[cfg(target_os = "macos")]
    rustix::fs::fsync(File::open(path)?)?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn publish_record(directory: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(directory)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(directory.join(name))
        .map_err(|e| e.error)?;
    sync_dir(directory)
}

fn matches(root: &Root, entry: &Entry, control: &Control<'_>) -> Result<bool> {
    check_mounts(root, entry)?;
    Ok(root.size(entry, false)? == Some(entry.size)
        && hash_file(&root.path.join(&entry.path), control)? == entry.sha256)
}

/// Earlier runs without a completion marker, and what each had planned.
fn interrupted(target: &Root, control: &Control<'_>) -> Result<Vec<(Root, Record)>> {
    let mut runs = Vec::new();
    for item in fs::read_dir(&target.path)? {
        check_cancel(control)?;
        let item = item?;
        if !item.file_name().to_string_lossy().starts_with(PREFIX) {
            continue;
        }
        let folder = Root::open(&item.path())?;
        match fs::symlink_metadata(folder.path.join(COMPLETE)) {
            Ok(meta) => {
                ensure!(
                    meta.is_file() && !linked(&meta),
                    "Invalid repair completion marker"
                );
                continue;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let path = folder.path.join(RECORD);
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            other => other?,
        };
        ensure!(
            meta.is_file() && !linked(&meta) && meta.len() <= LIMIT,
            "Invalid repair journal"
        );
        let mut bytes = Vec::new();
        File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= LIMIT, "Oversized repair journal");
        let record: Record = serde_json::from_slice(&bytes).context("Invalid repair journal")?;
        ensure!(record.version == 1, "Unsupported repair journal");
        for entry in &record.files {
            validate_path(&entry.path)?;
            ensure!(!protected(&entry.path), "Protected path in repair journal");
        }
        runs.push((folder, record));
    }
    Ok(runs)
}

/// Close the journals of interrupted runs that have nothing left to do: each file is as
/// planned, or this run has just installed another version of it. An open journal is compared
/// with the installation in every check, so a later update of one of its files would look like
/// unfinished work, with nothing to apply.
fn close_finished(plan: &Plan, control: &Control<'_>) -> Result<()> {
    let installed: HashSet<_> = operations(plan).map(|entry| &entry.path).collect();
    for (folder, record) in interrupted(&plan.target, control)? {
        let mut done = true;
        for entry in &record.files {
            done =
                done && (installed.contains(&entry.path) || matches(&plan.target, entry, control)?);
        }
        if done {
            publish_record(&folder.path, COMPLETE, b"verified\n")?;
        }
    }
    Ok(())
}

/// Read-only reconciliation of interrupted repairs. Returns unverified
/// manifest-relative paths. Never delete scratch files or restore from these
/// records. A fresh, approved preview can finish the missing work.
pub fn pending(target: &Path) -> Result<Vec<String>> {
    let flag = std::sync::atomic::AtomicBool::new(false);
    pending_with_control(
        target,
        &Control {
            cancel: &flag,
            progress: &|_, _| {},
        },
    )
}

pub fn pending_with_control(target: &Path, control: &Control<'_>) -> Result<Vec<String>> {
    let target = Root::open(target)?;
    let mut unresolved = std::collections::BTreeSet::new();
    unresolved.extend(super::graphics::pending(&target.path)?);
    if super::maps::pending(&target.path)? {
        unresolved.insert("Titanium maps (select the pack again to finish)".to_owned());
    }
    for (_, record) in interrupted(&target, control)? {
        for (i, entry) in record.files.iter().enumerate() {
            check_cancel(control)?;
            if !matches(&target, entry, control)? {
                unresolved.insert(entry.path.clone());
            }
            (control.progress)(i + 1, record.files.len());
        }
    }
    target.check()?;
    check_cancel(control)?;
    Ok(unresolved.into_iter().collect())
}

fn stage(
    source: &Path,
    parent: &Path,
    size: u64,
    hash: &str,
    control: &Control<'_>,
) -> Result<NamedTempFile> {
    let input = File::open(source)?;
    let mut file = tempfile::Builder::new()
        .prefix(".eq-launcher-")
        .suffix(".part")
        .tempfile_in(parent)?;
    copy_exact(input, &mut file, size, control)?;
    file.as_file().sync_all()?;
    ensure!(
        hash_file(file.path(), control)? == hash,
        "Staged checksum mismatch"
    );
    Ok(file)
}

fn confirm_original(
    root: &Root,
    entry: &Entry,
    before: &Fingerprint,
    control: &Control<'_>,
) -> Result<()> {
    root.check()?;
    check_mounts(root, entry)?;
    ensure!(
        root.size(entry, false)? == Some(before.size)
            && crate::fingerprint(&root.path.join(&entry.path), control)? == *before,
        "Original changed since preview. Check files again."
    );
    check_cancel(control)
}

fn install(
    plan: &Plan,
    entry: &Entry,
    index: usize,
    journal: &mut TempDir,
    recheck_idle: &mut impl FnMut() -> Result<()>,
    folder: &Root,
    control: &Control<'_>,
) -> Result<()> {
    check_cancel(control)?;
    plan.donor
        .check()
        .context("source folder unavailable or changed since preview")?;
    plan.target.check()?;
    check_mounts(&plan.target, entry)?;
    let old = plan.before.get(&entry.path);
    let expected = old.map(|fp| fp.size);
    ensure!(
        plan.donor.size(entry, false)? == Some(entry.size),
        "donor changed since preview"
    );
    ensure!(
        plan.target.size(entry, false)? == expected,
        "target changed since preview"
    );
    let mut cost = vec![entry.clone()];
    if let Some(fp) = old {
        cost.push(Entry {
            size: fp.size,
            ..entry.clone()
        });
    }
    space::check_additions(&plan.target.path, &cost)?;
    ensure!(
        plan.target.size(entry, true)? == expected,
        "target changed since preview"
    );
    let destination = plan.target.path.join(&entry.path);
    let parent = destination.parent().context("missing parent")?;
    folder.check()?;
    let staged = stage(
        &plan.donor.path.join(&entry.path),
        &folder.path,
        entry.size,
        &entry.sha256,
        control,
    )?;
    #[cfg(test)]
    checkpoint("staged");
    plan.target.check()?;
    check_mounts(&plan.target, entry)?;
    if let Some(before) = old {
        confirm_original(&plan.target, entry, before, control)?;
        folder.check()?;
        space::check_additions(&plan.target.path, &cost[1..])?;
        let backup = stage(
            &destination,
            &folder.path,
            before.size,
            &before.sha256,
            control,
        )?;
        folder.check()?;
        journal.disable_cleanup(true);
        let path = folder.path.join(format!("{index}.original"));
        backup.persist_noclobber(&path).map_err(|e| e.error)?;
        sync_dir(&folder.path)?;
        #[cfg(test)]
        checkpoint("backup");
        ensure!(
            hash_file(&path, control)? == before.sha256,
            "Backup changed"
        );
        ensure!(
            hash_file(staged.path(), control)? == entry.sha256,
            "Staged file changed"
        );
        confirm_original(&plan.target, entry, before, control)?;
        recheck_idle()?;
        staged.persist(&destination).map_err(|e| e.error)?;
    } else {
        ensure!(
            plan.target.size(entry, false)?.is_none(),
            "target changed during staging"
        );
        recheck_idle()?;
        check_cancel(control)?;
        staged
            .persist_noclobber(&destination)
            .map_err(|e| e.error)?;
        // A handled stop during a missing-only copy needs no backup.
        // A hard process exit still leaves the durable journal on disk.
        if !plan.replacements.is_empty() {
            journal.disable_cleanup(true);
        }
    }
    sync_dir(parent)?;
    #[cfg(test)]
    checkpoint("published");
    ensure!(
        matches(&plan.target, entry, control)?,
        "Published checksum mismatch"
    );
    Ok(())
}

pub(super) fn apply(plan: &Plan, control: &Control<'_>) -> Result<usize> {
    check_cancel(control)?;
    if let Some(error) = plan.space_error() {
        anyhow::bail!("{error}. Preview again after freeing space.")
    }
    plan.target.check()?;
    let total = plan.additions.len() + plan.replacements.len();
    if total == 0 {
        return Ok(0);
    }
    plan.donor.check()?;
    let _maps = super::torrent::guard_maps(&plan.target.path, operations(plan))?;
    let server = crate::titanium::profile::ServerFiles::load(&plan.target.path)?;
    ensure!(
        plan.additions
            .iter()
            .chain(&plan.replacements)
            .all(|entry| !server.conflicts(entry)),
        "P99 server files changed. Preview repair again."
    );
    budget(plan)?;
    crate::play::check_idle(&plan.target.path)?;
    // Recheck before staging and publication during large batches without
    // enumerating all processes twice per tiny file.
    let mut checked = std::time::Instant::now();
    let mut recheck_idle = || -> Result<()> {
        if checked.elapsed() >= std::time::Duration::from_millis(500) {
            crate::play::check_idle(&plan.target.path)?;
            checked = std::time::Instant::now();
        }
        Ok(())
    };
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let mut journal = builder.prefix(PREFIX).tempdir_in(&plan.target.path)?;
    let folder = Root::open(journal.path())?;
    publish_record(
        &folder.path,
        RECORD,
        &encode(operations(plan).cloned(), &plan.before)?,
    )?;
    sync_dir(&plan.target.path)?;
    #[cfg(test)]
    checkpoint("journal");
    for (i, entry) in operations(plan).enumerate() {
        recheck_idle()?;
        install(
            plan,
            entry,
            i,
            &mut journal,
            &mut recheck_idle,
            &folder,
            control,
        )
        .with_context(|| format!("could not install {}", entry.path))?;
        (control.progress)(i + 1, total);
    }
    folder.check()?;
    if plan.replacements.is_empty() {
        drop(folder);
        journal.close()?;
    } else {
        publish_record(&folder.path, COMPLETE, b"verified\n")?;
    }
    // This repair is done. If an older journal stays open, the next one tries again.
    let _ = close_finished(plan, control);
    Ok(total)
}

#[cfg(test)]
fn checkpoint(step: &str) {
    if std::env::var("EQ_TEST_DONOR_CRASH").as_deref() == Ok(step) {
        std::process::exit(73);
    }
}
