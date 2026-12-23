//! Apply one verified cursor to each installed UI skin after the reviewed
//! downloads have landed. Each backup retains the skin, name and exact bytes.
use crate::{
    Entry, Fingerprint, Kind,
    manifest::{is_cursor, validate_path},
    play,
    repair::{Root, check_mounts, graphics, recovery::sync_dir},
    space,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const LIMIT: u64 = 1 << 20;

#[derive(Clone, Debug)]
pub struct Plan {
    root: Root,
    source: Entry,
    // Include matching files in the recheck too, so an intervening edit
    // cannot silently change the result of the approved operation.
    expected: BTreeMap<String, Option<Fingerprint>>,
    changes: Vec<String>,
    backups: BTreeMap<String, String>,
    bytes: u64,
}

fn stamp(bytes: &[u8]) -> Fingerprint {
    Fingerprint {
        size: bytes.len() as u64,
        sha256: crate::trust::sha256(bytes),
    }
}

fn pin(entry: &Entry) -> Result<Fingerprint> {
    ensure!(
        (1..=LIMIT).contains(&entry.size)
            && entry.sha256.len() == 64
            && entry
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Invalid cursor fingerprint"
    );
    Ok(Fingerprint {
        size: entry.size,
        sha256: entry.sha256.clone(),
    })
}

fn inspect(root: &Root, path: &str, create: bool) -> Result<Option<u64>> {
    root.check()?;
    let entry = Entry {
        path: path.into(),
        component: String::new(),
        kind: Kind::Skin,
        size: 0,
        sha256: String::new(),
    };
    check_mounts(root, &entry)?;
    let size = root.size(&entry, create)?;
    if create {
        check_mounts(root, &entry)?;
    }
    ensure!(
        size.is_none_or(|n| n <= LIMIT),
        "Oversized cursor at {path}"
    );
    Ok(size)
}

fn read(root: &Root, path: &str) -> Result<Option<Vec<u8>>> {
    let Some(size) = inspect(root, path, false)? else {
        return Ok(None);
    };
    let file = File::open(root.path.join(path))?;
    #[cfg(windows)]
    let links = winapi_util::file::information(&file)?.number_of_links();
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&file.metadata()?);
    ensure!(links == 1, "Refusing a hard-linked cursor at {path}");
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == size, "Cursor changed at {path}");
    Ok(Some(bytes))
}

fn current(root: &Root, path: &str) -> Result<Option<Fingerprint>> {
    Ok(read(root, path)?.map(|b| stamp(&b)))
}

fn marker(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".cur") || n == "sidl.xml" || (n.starts_with("equi") && n.ends_with(".xml"))
}

// A partial skin may only provide individual windows and inherit EQUI.xml.
// Do not descend into nested asset directories or follow links.
fn discover(
    root: &Root,
    name: &str,
    pending: &[Entry],
) -> Result<BTreeMap<String, Option<Fingerprint>>> {
    root.check()?;
    let mut spellings = BTreeMap::new();
    let mut expected = BTreeMap::new();
    let ui = root.path.join("uifiles");
    if !matches!(fs::symlink_metadata(&ui), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        Root::open(&ui)?;
        for item in fs::read_dir(ui)? {
            let item = item?;
            let ty = item.file_type()?;
            if ty.is_file() {
                continue;
            }
            ensure!(ty.is_dir(), "Unsafe UI folder");
            let skin = item
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Invalid skin name"))?;
            if skin.starts_with('.') {
                continue;
            }
            validate_path(&skin)?;
            Root::open(&item.path())?;
            let folder = format!("uifiles/{skin}");
            let mut eligible = skin.eq_ignore_ascii_case("default");
            let mut existing = None;
            for child in fs::read_dir(item.path())? {
                let child = child?;
                let Ok(member) = child.file_name().into_string() else {
                    continue;
                };
                if member.eq_ignore_ascii_case(name) {
                    ensure!(existing.is_none(), "Duplicate cursor in {skin}");
                    existing = Some(member.clone());
                }
                eligible |= marker(&member) && child.file_type()?.is_file();
            }
            if eligible || existing.is_some() {
                let path = format!("{folder}/{}", existing.as_deref().unwrap_or(name));
                expected.insert(path.clone(), current(root, &path)?);
                ensure!(
                    spellings
                        .insert(folder.to_ascii_lowercase(), path)
                        .is_none(),
                    "Ambiguous UI skin names"
                );
            }
        }
    }
    // A new skin may provide Arrow.cur in a different case than the pack.
    // Resolve those destinations before other members, independent of order.
    let mut replacements = BTreeSet::new();
    let cursor = |entry: &&Entry| {
        entry
            .path
            .rsplit('/')
            .next()
            .is_some_and(|leaf| leaf.eq_ignore_ascii_case(name))
    };
    for entry in pending
        .iter()
        .filter(cursor)
        .chain(pending.iter().filter(|e| !cursor(e)))
    {
        let Some((skin, member)) = entry
            .path
            .strip_prefix("uifiles/")
            .and_then(|v| v.split_once('/'))
        else {
            continue;
        };
        if member.contains('/') || !marker(member) {
            continue;
        }
        validate_path(&entry.path)?;
        ensure!(!skin.starts_with('.'), "Invalid pending skin");
        let folder = format!("uifiles/{skin}");
        let path = spellings
            .entry(folder.to_ascii_lowercase())
            .or_insert_with(|| {
                if member.eq_ignore_ascii_case(name) {
                    entry.path.clone()
                } else {
                    format!("{folder}/{name}")
                }
            });
        ensure!(
            path.starts_with(&format!("{folder}/")),
            "Ambiguous pending skin name"
        );
        if let std::collections::btree_map::Entry::Vacant(slot) = expected.entry(path.clone()) {
            slot.insert(current(root, path)?);
        }
        if member.eq_ignore_ascii_case(name) {
            ensure!(
                entry.path == *path && replacements.insert(entry.path.clone()),
                "Ambiguous pending cursor"
            );
            expected.insert(path.clone(), Some(pin(entry)?));
        }
    }
    Ok(expected)
}

pub fn preview(root: &Path, file: &Entry, pending: &[Entry]) -> Result<Plan> {
    ensure!(is_cursor(file), "Expected a signed cursor pack entry");
    let name = file
        .path
        .rsplit('/')
        .next()
        .context("Missing cursor name")?;
    let desired = pin(file)?;
    let root = Root::open(root)?;
    let expected = discover(&root, name, pending)?;
    let mut changes = Vec::new();
    let mut backups = BTreeMap::new();
    let mut budget = space::Plan::default();
    let allocation = |bytes| space::Allocation {
        directory: root.path.clone(),
        bytes,
        present: 0,
    };
    for (dest, old) in &expected {
        if old.as_ref() == Some(&desired) {
            continue;
        }
        changes.push(dest.clone());
        budget.additions.push(allocation(file.size));
        if let Some(original) = old {
            let (folder, cursor) = dest.rsplit_once('/').context("Invalid skin cursor")?;
            let backup = format!(
                ".eq-launcher-cursors/original/{folder}/{}/{cursor}",
                original.sha256
            );
            if let Some(saved) = current(&root, &backup)? {
                ensure!(saved == *original, "Damaged cursor backup for {dest}");
            } else {
                budget.additions.push(allocation(original.size));
            }
            backups.insert(dest.clone(), backup);
        }
    }
    let bytes = cost(&budget)?;
    Ok(Plan {
        root,
        source: file.clone(),
        expected,
        changes,
        backups,
        bytes,
    })
}

fn cost(budget: &space::Plan) -> Result<u64> {
    Ok(space::check(budget)?
        .iter()
        .map(|v| v.required.saturating_sub(space::MARGIN))
        .sum())
}

fn publish(root: &Root, dest: &str, before: Option<&Fingerprint>, bytes: &[u8]) -> Result<()> {
    inspect(root, dest, true)?;
    let path = root.path.join(dest);
    let parent = path.parent().context("Missing cursor folder")?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    ensure!(
        current(root, dest)?.as_ref() == before,
        "Cursor changed at {dest}. Review again."
    );
    if before.is_some() {
        file.persist(&path)?;
    } else {
        file.persist_noclobber(&path)?;
    }
    sync_dir(parent)?;
    ensure!(
        current(root, dest)? == Some(stamp(bytes)),
        "Cursor verification failed at {dest}"
    );
    Ok(())
}

impl Plan {
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.changes.iter().map(String::as_str)
    }
    pub fn backup_count(&self) -> usize {
        self.backups.len()
    }
    pub fn required_bytes(&self) -> u64 {
        self.bytes
    }

    pub fn apply(&self, root: &Path, source: &Path) -> Result<usize> {
        let target = &self.root;
        target.check()?;
        ensure!(
            Root::open(root)?.path == target.path,
            "Cursor installation changed"
        );
        ensure!(
            source == root.join(&self.source.path) || source == target.path.join(&self.source.path),
            "Unexpected cursor source"
        );
        let bytes = read(target, &self.source.path)?.context("Missing installed cursor")?;
        ensure!(stamp(&bytes) == pin(&self.source)?, "Cursor source changed");
        if self.changes.is_empty() {
            ensure!(
                preview(&target.path, &self.source, &[])?.expected == self.expected,
                "UI skins changed. Review again."
            );
            return Ok(0);
        }
        let _startup = graphics::startup_lock(&target.path)?;
        let _guard = graphics::launch_guard(&target.path)?;
        play::check_idle(&target.path)?;
        let next = preview(&target.path, &self.source, &[])?;
        ensure!(
            next.expected == self.expected && next.bytes <= self.bytes,
            "UI skins or cursor backups changed. Review again."
        );
        // Preserve every differing original before replacing any skin file.
        // A previous run may already have saved this exact original.
        for (dest, backup) in &self.backups {
            let original = self.expected[dest]
                .as_ref()
                .context("No cursor to back up")?;
            if let Some(saved) = current(target, backup)? {
                ensure!(&saved == original, "Damaged cursor backup for {dest}");
                continue;
            }
            let old = read(target, dest)?.context("Original cursor disappeared")?;
            ensure!(
                &stamp(&old) == original,
                "Original cursor changed at {dest}"
            );
            publish(target, backup, None, &old)?;
            // Flush newly created backup directories all the way to the game root.
            for parent in Path::new(backup).ancestors().skip(2) {
                sync_dir(&target.path.join(parent))?;
            }
        }
        if !self.backups.is_empty() {
            play::check_idle(&target.path)?;
        }
        for dest in &self.changes {
            let original = self.expected[dest].as_ref();
            if let Some(backup) = self.backups.get(dest) {
                ensure!(
                    current(target, backup)?.as_ref() == original,
                    "Missing cursor backup for {dest}"
                );
            }
            publish(target, dest, original, &bytes)?;
        }
        Ok(self.changes.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const SOURCE: &str = "cursors/test/arrow.cur";

    fn entry(path: &str, bytes: &[u8]) -> Entry {
        Entry {
            path: path.into(),
            component: "test".into(),
            kind: Kind::Skin,
            size: bytes.len() as u64,
            sha256: stamp(bytes).sha256,
        }
    }

    fn put(root: &Path, path: &str, data: &[u8]) -> Result<PathBuf> {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, data)?;
        Ok(path)
    }

    #[test]
    fn covers_existing_and_pending_skins_and_preserves_originals() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let default = put(root, "uifiles/default/Arrow.cur", b"default")?;
        put(root, "uifiles/My UI.2/equi_playerwindow.XML", b"<xml/>")?;
        put(root, "uifiles/partial/SIDL.xml", b"<xml/>")?;
        put(root, "uifiles/same/arrow.cur", b"new")?;
        put(root, "uifiles/notes/readme.txt", b"notes")?;
        let pending = [
            entry("uifiles/added/EQUI.xml", b"xml"),
            entry("uifiles/velious/EQUI.xml", b"xml"),
            entry("uifiles/velious/Arrow.cur", b"velious"),
        ];
        let file = entry(SOURCE, b"new");
        let plan = preview(root, &file, &pending)?;
        assert_eq!(plan.paths().count(), 5);
        assert_eq!(plan.backup_count(), 2);
        assert!(plan.required_bytes() > 0);
        assert!(!root.join(".eq-launcher-cursors").exists());
        assert!(!root.join("uifiles/added").exists());
        let source = put(root, SOURCE, b"new")?;
        assert!(plan.apply(root, &source).is_err());
        assert_eq!(fs::read(&default)?, b"default");
        put(root, &pending[0].path, b"xml")?;
        put(root, &pending[1].path, b"xml")?;
        put(root, &pending[2].path, b"velious")?;
        assert_eq!(plan.apply(root, &source)?, 5);
        assert_eq!(fs::read(&default)?, b"new");
        assert!(!root.join("uifiles/notes/arrow.cur").exists());
        for path in plan.paths() {
            assert_eq!(fs::read(root.join(path))?, b"new");
        }
        for (dest, old) in [
            ("uifiles/default/Arrow.cur", b"default"),
            ("uifiles/velious/Arrow.cur", b"velious"),
        ] {
            assert_eq!(fs::read(root.join(&plan.backups[dest]))?, old);
        }
        assert_eq!(preview(root, &file, &[])?.paths().count(), 0);
        // If a user restores the original, applying again reuses its backup.
        fs::write(&default, b"default")?;
        let again = preview(root, &file, &[])?;
        assert_eq!(again.apply(root, &source)?, 1);
        assert_eq!(
            fs::read(root.join(&plan.backups["uifiles/default/Arrow.cur"]))?,
            b"default"
        );
        Ok(())
    }

    #[test]
    fn rejects_source_substitution_changed_skins_and_damaged_backups() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let dest = "uifiles/default/arrow.cur";
        let old = put(root, dest, b"old")?;
        let source = put(root, SOURCE, b"abc")?;
        let file = entry(SOURCE, b"abc");
        let plan = preview(root, &file, &[])?;
        assert!(preview(root, &entry("cursors/../arrow.cur", b"abc"), &[]).is_err());
        assert!(preview(root, &entry("cursors/test/evil.dll", b"abc"), &[]).is_err());
        assert!(plan.apply(root, &old).is_err());
        fs::write(&source, b"xyz")?;
        assert!(plan.apply(root, &source).is_err());
        fs::write(&source, b"abc")?;
        fs::write(&old, b"my edit")?;
        assert!(plan.apply(root, &source).is_err());
        assert_eq!(fs::read(&old)?, b"my edit");
        fs::write(&old, b"old")?;
        put(root, &plan.backups[dest], b"bad")?;
        assert!(preview(root, &file, &[]).is_err());
        assert!(plan.apply(root, &source).is_err());
        assert_eq!(fs::read(&old)?, b"old");
        Ok(())
    }

    #[test]
    fn refuses_linked_cursors() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let old = put(root, "uifiles/default/arrow.cur", b"old")?;
        fs::hard_link(old, root.join("alias"))?;
        assert!(preview(root, &entry(SOURCE, b"abc"), &[]).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_skin_directories() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        put(root, "uifiles/default/arrow.cur", b"old")?;
        std::os::unix::fs::symlink(root.join("uifiles/default"), root.join("uifiles/alias"))?;
        assert!(preview(root, &entry(SOURCE, b"abc"), &[]).is_err());
        Ok(())
    }
}
