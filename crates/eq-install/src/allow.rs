//! Local display exceptions for scanned differences. Never change a finding,
//! the expected manifest, or the criteria for accepting a donor file.
use crate::{Finding, Fingerprint, Selection, State, lock::Lock, manifest::validate_path};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata},
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    installation: String,
    generation: String,
    path: String,
    expected: Fingerprint,
    actual: Fingerprint,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u32,
    rules: Vec<Rule>,
}

/// A snapshot for one selection. Reload after changing install, selection or
/// manifest. A new revision with unchanged expected bytes retains its rules.
#[derive(Debug)]
pub struct Rules {
    path: PathBuf,
    root: PathBuf,
    installation: String,
    generation: String,
    expected: BTreeMap<String, Fingerprint>,
    active: BTreeMap<String, Rule>,
    others: Vec<Rule>,
    snapshot: Option<Vec<u8>>,
}

fn digest_ok(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

// Refuse redirected storage and aliased ancestors before making directories.
// The caller chooses a private per-user config directory.
fn check_path(path: &Path, root: &Path) -> Result<()> {
    ensure!(
        path.file_name().is_some() && !path.components().any(|part| part == Component::ParentDir),
        "invalid exceptions path"
    );
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = match fs::symlink_metadata(part) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        };
        ensure!(!linked(&meta), "exceptions path contains a link");
        if part == path {
            ensure!(meta.is_file(), "expected an exceptions file");
        } else {
            ensure!(
                meta.is_dir() && !same_file::is_same_file(part, root)?,
                "choose an exceptions directory outside the game installation"
            );
        }
    }
    Ok(())
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl Rules {
    /// Load the shared per-user JSON file without writing. Missing is empty.
    /// An unreadable, invalid or newer file is an error, never a blank slate.
    pub fn load(path: &Path, root: &Path, selection: &Selection) -> Result<Self> {
        let root = root.canonicalize()?;
        ensure!(
            root.is_dir() && !selection.generation.trim().is_empty(),
            "invalid installation"
        );
        let path = std::path::absolute(path)?;
        check_path(&path, &root)?;
        let snapshot = read(&path)?;
        // Keep machine-specific absolute paths out of the file.
        let mut installation = String::with_capacity(64);
        for byte in Sha256::digest(root.as_os_str().as_encoded_bytes()) {
            use std::fmt::Write;
            write!(installation, "{byte:02x}")?;
        }
        let mut expected = BTreeMap::new();
        for entry in &selection.files {
            validate_path(&entry.path)?;
            let fp = Fingerprint {
                size: entry.size,
                sha256: entry.sha256.clone(),
            };
            ensure!(
                digest_ok(&fp.sha256) && expected.insert(entry.path.clone(), fp).is_none(),
                "invalid selection for exceptions"
            );
        }
        let mut active = BTreeMap::new();
        let mut others = Vec::new();
        if let Some(bytes) = &snapshot {
            let store: Store = serde_json::from_slice(bytes).context("invalid exceptions file")?;
            ensure!(store.version == 1, "unsupported exceptions format");
            let mut seen = BTreeSet::new();
            for rule in store.rules {
                validate_path(&rule.path)?;
                ensure!(
                    digest_ok(&rule.installation)
                        && !rule.generation.trim().is_empty()
                        && digest_ok(&rule.expected.sha256)
                        && digest_ok(&rule.actual.sha256)
                        && rule.expected != rule.actual
                        && seen.insert((
                            rule.installation.clone(),
                            rule.generation.clone(),
                            rule.path.clone()
                        )),
                    "invalid or duplicate exception"
                );
                if rule.installation == installation && rule.generation == selection.generation {
                    active.insert(rule.path.clone(), rule);
                } else {
                    others.push(rule);
                }
            }
        }
        Ok(Self {
            path,
            root,
            installation,
            generation: selection.generation.clone(),
            expected,
            active,
            others,
            snapshot,
        })
    }

    fn pair<'a>(&'a self, finding: &'a Finding) -> Option<(&'a Fingerprint, &'a Fingerprint)> {
        if !matches!(
            finding.state,
            State::SizeMismatch | State::HashMismatch | State::Customized
        ) {
            return None;
        }
        let expected = self.expected.get(&finding.path)?;
        let actual = finding.actual.as_ref()?;
        (expected != actual && digest_ok(&actual.sha256)).then_some((expected, actual))
    }

    /// True only for the exact selected path and both matching fingerprints.
    /// A local exception never makes the actual file verified.
    pub fn allows(&self, finding: &Finding) -> bool {
        let Some((expected, actual)) = self.pair(finding) else {
            return false;
        };
        self.active
            .get(&finding.path)
            .is_some_and(|rule| rule.expected == *expected && rule.actual == *actual)
    }

    /// Change the whole batch or none of it. Re-scan and reload after a
    /// concurrent edit. A sibling lock file serializes cooperating launchers
    /// even when the JSON file is replaced or does not yet exist.
    pub fn set(&mut self, findings: &[&Finding], allowed: bool) -> Result<()> {
        if findings.is_empty() {
            return Ok(());
        }
        let mut next = self.active.clone();
        for finding in findings {
            let (expected, actual) = self
                .pair(finding)
                .context("only readable selected differences can be allowed")?;
            if allowed {
                next.insert(
                    finding.path.clone(),
                    Rule {
                        installation: self.installation.clone(),
                        generation: self.generation.clone(),
                        path: finding.path.clone(),
                        expected: expected.clone(),
                        actual: actual.clone(),
                    },
                );
            } else if self.allows(finding) {
                next.remove(&finding.path);
            }
        }
        let bytes = serde_json::to_vec_pretty(&Store {
            version: 1,
            rules: self.others.iter().chain(next.values()).cloned().collect(),
        })?;
        check_path(&self.path, &self.root)?;
        let parent = self.path.parent().context("missing exceptions directory")?;
        fs::create_dir_all(parent)?;
        let lock_path = self.path.with_added_extension("lock");
        check_path(&lock_path, &self.root)?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        let _lock = Lock::exclusive(file).context("another launcher is saving exceptions")?;

        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        check_path(&self.path, &self.root)?;
        ensure!(
            read(&self.path)? == self.snapshot,
            "exceptions changed on disk, reload before saving"
        );
        if self.snapshot.is_some() {
            temp.persist(&self.path)?;
        } else {
            temp.persist_noclobber(&self.path)?;
        }
        self.active = next;
        self.snapshot = Some(bytes);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Control, Entry, Kind, repair, scan};
    use std::sync::atomic::AtomicBool;

    fn selection() -> Selection {
        Selection {
            revision: "1".into(),
            generation: "titanium".into(),
            files: [
                ("one.dat", Kind::Required),
                ("skin.xml", Kind::Skin),
                ("map.txt", Kind::Map),
            ]
            .into_iter()
            .map(|(path, kind)| Entry {
                path: path.into(),
                component: "classic".into(),
                kind,
                size: 3,
                sha256: "a".repeat(64),
            })
            .collect(),
            excluded: vec![],
        }
    }

    fn control() -> Control<'static> {
        static CANCEL: AtomicBool = AtomicBool::new(false);
        Control {
            cancel: &CANCEL,
            progress: &|_, _| {},
        }
    }

    fn fixture(dir: &Path) -> (PathBuf, PathBuf, Vec<Finding>) {
        let root = dir.join("private-install-name");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("one.dat"), b"xyz").unwrap();
        fs::write(root.join("skin.xml"), b"custom").unwrap();
        fs::write(root.join("map.txt"), b"custom").unwrap();
        let findings = scan::inspect(&root, &selection(), &control())
            .unwrap()
            .findings;
        (dir.join("config/exceptions.json"), root, findings)
    }

    #[test]
    fn batch_persists_exact_choices_and_never_approves_donor_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, root, files) = fixture(tmp.path());
        let mut rules = Rules::load(&path, &root, &selection()).unwrap();
        assert!(!path.parent().unwrap().exists());
        let all = files.iter().collect::<Vec<_>>();
        assert_eq!(all[0].state, State::Customized);
        assert_eq!(all[1].state, State::HashMismatch);
        assert_eq!(all[2].state, State::Customized);
        rules.set(&all, true).unwrap();
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("private-install-name")
        );
        let mut loaded = Rules::load(&path, &root.join("."), &selection()).unwrap();
        assert!(files.iter().all(|f| loaded.allows(f)));
        loaded.set(&all[..1], false).unwrap();
        let fresh = Rules::load(&path, &root, &selection()).unwrap();
        assert!(!fresh.allows(all[0]));
        assert!(fresh.allows(all[1]));
        assert!(fresh.allows(all[2]));
        assert_eq!(
            scan::inspect(&root, &selection(), &control())
                .unwrap()
                .findings,
            files
        );
        let target = tmp.path().join("another");
        fs::create_dir(&target).unwrap();
        let plan = repair::preview(&target, &root, &selection(), &control()).unwrap();
        assert!(plan.additions().is_empty());
        assert_eq!(plan.unresolved().len(), 3);
    }

    #[test]
    fn changing_expected_or_observed_bytes_invalidates_an_exception() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, root, files) = fixture(tmp.path());
        let mut selected = selection();
        let mut rules = Rules::load(&path, &root, &selected).unwrap();
        rules.set(&[&files[1]], true).unwrap();
        for bytes in [&b"123"[..], &b"longer"[..]] {
            fs::write(root.join("one.dat"), bytes).unwrap();
            let changed = scan::inspect(&root, &selected, &control()).unwrap();
            assert!(!rules.allows(&changed.findings[1]));
        }
        selected.revision = "2".into();
        assert!(
            Rules::load(&path, &root, &selected)
                .unwrap()
                .allows(&files[1])
        );
        selected.files[0].size += 1;
        assert!(
            !Rules::load(&path, &root, &selected)
                .unwrap()
                .allows(&files[1])
        );
        selected.files[0].size -= 1;
        selected.files[0].sha256 = "b".repeat(64);
        assert!(
            !Rules::load(&path, &root, &selected)
                .unwrap()
                .allows(&files[1])
        );
    }

    #[test]
    fn shared_store_preserves_other_installs_and_generations() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, root, files) = fixture(tmp.path());
        let second = tmp.path().join("different");
        fs::create_dir(&second).unwrap();
        let mut rof = selection();
        rof.generation = "rof2".into();
        let a = selection();
        for (dir, sel) in [(&root, &a), (&root, &rof), (&second, &a)] {
            let mut rules = Rules::load(&path, dir, sel).unwrap();
            assert!(!rules.allows(&files[1]));
            rules.set(&[&files[1]], true).unwrap();
        }
        for (dir, sel) in [(&root, &a), (&root, &rof), (&second, &a)] {
            assert!(Rules::load(&path, dir, sel).unwrap().allows(&files[1]));
        }
    }

    #[test]
    fn invalid_batches_cannot_write_or_modify_loaded_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, root, files) = fixture(tmp.path());
        let mut rules = Rules::load(&path, &root, &selection()).unwrap();
        for state in [
            State::Verified,
            State::Missing,
            State::Unreadable,
            State::Unexpected,
            State::Excluded,
        ] {
            let mut bad = files[1].clone();
            bad.state = state;
            assert!(rules.set(&[&files[0], &bad], true).is_err());
            assert!(!rules.allows(&bad));
        }
        let mut invalid = files[1].clone();
        invalid.path = "not-selected".into();
        assert!(rules.set(&[&invalid], true).is_err());
        let mut unreadable = files[1].clone();
        unreadable.actual = None;
        assert!(rules.set(&[&unreadable], true).is_err());
        assert!(!path.exists());
        assert!(!rules.allows(&files[0]));
        assert!(Rules::load(&root.join("sub/config.json"), &root, &selection()).is_err());
        assert!(!root.join("sub").exists());
    }

    #[test]
    fn stale_or_corrupt_store_is_not_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, root, files) = fixture(tmp.path());
        let load = || Rules::load(&path, &root, &selection());
        let mut a = load().unwrap();
        let mut b = load().unwrap();
        a.set(&[&files[0]], true).unwrap();
        assert!(b.set(&[&files[1]], true).is_err());
        assert!(!b.allows(&files[1]));
        assert!(load().unwrap().allows(&files[0]));
        let valid = fs::read(&path).unwrap();
        let mut store: Store = serde_json::from_slice(&valid).unwrap();
        store.rules[0].actual.sha256 = "wrong".into();
        fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
        assert!(load().is_err());
        for malformed in ["truncated", r#"{"version":2,"rules":[]}"#] {
            fs::write(&path, malformed).unwrap();
            assert!(load().is_err());
            assert!(a.set(&[&files[0]], false).is_err());
            assert!(a.allows(&files[0]));
            assert_eq!(fs::read_to_string(&path).unwrap(), malformed);
        }
    }
}
