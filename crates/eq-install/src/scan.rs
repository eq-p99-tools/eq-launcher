//! Read-only inspection. Match directory entries against the selection without
//! constructing filesystem paths from manifest strings.
use crate::{Control, Entry, Finding, Fingerprint, Kind, Report, Selection, State, fingerprint};
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, Metadata},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

fn check(control: &Control<'_>) -> Result<()> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(())
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

// Check parents first so an intermediate symlink does not redirect inspection.
// As with hash_file, callers should scan a quiescent tree.
fn metadata(path: &Path) -> Option<Metadata> {
    let mut current = PathBuf::new();
    let mut last = None;
    for part in path.components() {
        current.push(part);
        #[cfg(windows)]
        if matches!(part, std::path::Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&current).ok()?;
        if linked(&meta) {
            return None;
        }
        last = Some(meta);
    }
    last
}

// macOS supports both case-sensitive and case-insensitive volumes. Check
// an actual directory entry, never create a probe or follow an alias.
#[cfg(target_os = "macos")]
fn ignores_case(root: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let mut other = name.to_ascii_lowercase();
        if other == name {
            other.make_ascii_uppercase();
        }
        if other == name {
            continue;
        }
        let Some(original) = metadata(&entry.path()) else {
            continue;
        };
        if !original.is_dir() && original.nlink() != 1 {
            continue;
        }
        return metadata(&root.join(other))
            .is_some_and(|alt| (alt.dev(), alt.ino()) == (original.dev(), original.ino()));
    }
    false
}

fn key(path: &str, ignore_case: bool) -> String {
    if ignore_case {
        path.to_ascii_lowercase()
    } else {
        path.to_owned()
    }
}

fn checked_key(path: &str, ignore_case: bool) -> Result<String> {
    ensure!(
        !path.contains(['\\', ':', '\0']) && path.split('/').all(|p| !matches!(p, "" | "." | "..")),
        "invalid selection path"
    );
    Ok(key(path, ignore_case))
}

fn classify(
    path: &Path,
    entry: &Entry,
    control: &Control<'_>,
) -> Result<(State, Option<Fingerprint>)> {
    let result = fingerprint(path, control);
    check(control)?;
    let Ok(actual) = result else {
        return Ok((State::Unreadable, None));
    };
    let mismatch = if actual.size != entry.size {
        State::SizeMismatch
    } else if !actual.sha256.eq_ignore_ascii_case(&entry.sha256) {
        State::HashMismatch
    } else {
        return Ok((State::Verified, None));
    };
    let state = match entry.kind {
        Kind::Required => mismatch,
        Kind::Map | Kind::Skin => State::Customized,
    };
    Ok((state, Some(actual)))
}

const MAX_WORKERS: usize = 4;

// Use the on-disk spelling from the walk. Never turn a manifest path (or a
// lossy conversion of a non-Unicode filename) into a path to open.
struct Matched<'a> {
    path: Option<PathBuf>,
    entry: &'a Entry,
}

impl Matched<'_> {
    fn inspect(&self, control: &Control<'_>) -> Result<Finding> {
        check(control)?;
        // Recheck every parent immediately before opening the file.
        let (state, actual) = match &self.path {
            Some(path) if metadata(path).is_some_and(|m| m.is_file()) => {
                classify(path, self.entry, control)?
            }
            _ => (State::Unreadable, None),
        };
        Ok(Finding {
            path: self.entry.path.clone(),
            state,
            actual,
        })
    }
}

fn inspect_matched(
    files: &[Matched<'_>],
    findings: &mut Vec<Finding>,
    control: &Control<'_>,
    total: usize,
    workers: usize,
) -> Result<()> {
    // Only the caller touches findings and the UI callback (which need not
    // be thread-safe). Workers borrow the cancellation flag for chunk reads.
    let mut record = |index: usize, result: Result<Finding>| -> Result<()> {
        check(control)?;
        findings.push(result?);
        (control.progress)(index + 1, total);
        Ok(())
    };
    let count = workers.min(files.len()).min(MAX_WORKERS);
    if count <= 1 {
        for (i, file) in files.iter().enumerate() {
            record(i, file.inspect(control))?;
        }
        return Ok(());
    }
    let next = AtomicUsize::new(0);
    let cancel = control.cancel;
    thread::scope(|scope| {
        // Dropping the receiver on error releases any blocked senders before
        // the scope joins them. Never return a partial report.
        let (tx, rx) = mpsc::sync_channel(count);
        let mut started = false;
        for _ in 0..count {
            let sender = tx.clone();
            let next = &next;
            let worker = thread::Builder::new().spawn_scoped(scope, move || {
                let local = Control {
                    cancel,
                    progress: &|_, _| {},
                };
                while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if cancel.load(Ordering::Relaxed) || sender.send(file.inspect(&local)).is_err()
                    {
                        break;
                    }
                }
            });
            if worker.is_err() {
                break;
            }
            started = true;
        }
        drop(tx);
        for (i, file) in files.iter().enumerate() {
            if started {
                let result = rx.recv();
                check(control)?;
                record(i, result?)?;
            } else {
                // Even if the OS cannot create a single worker, finish in place.
                record(i, file.inspect(control))?;
            }
        }
        Ok(())
    })
}

/// Exclude root settings and the exact proxy files verified separately.
/// Never skip entire folders or hide extra files in the signed Mac app.
pub fn local_setting(path: &str) -> bool {
    // MA saves the player's own labels here, separate from all pack layers.
    if path
        .get(.."maps/player/".len())
        .is_some_and(|s| s.eq_ignore_ascii_case("maps/player/"))
    {
        return true;
    }
    if path.contains('/') {
        return cfg!(target_os = "macos")
            && matches!(
                path,
                "P99 Login Proxy.app/Contents/MacOS/P99LoginProxy"
                    | "P99 Login Proxy.app/Contents/Info.plist"
                    | "P99 Login Proxy.app/Contents/Resources/icon.icns"
                    | "P99 Login Proxy.app/Contents/_CodeSignature/CodeResources"
            );
    }
    #[cfg(not(target_os = "macos"))]
    if path.eq_ignore_ascii_case(crate::proxy_install::executable_name()) {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "eqhost.txt"
            | "eqhosts.txt"
            | "login-servers.txt"
            | "eqclient.ini"
            | "eqclient.xml"
            | "loginsettings.ini"
            | "eqlsclient.ini"
            | "proxyconfig.ini"
            | "local_accounts.csv"
            | "local_characters.csv"
            | "proxy.log"
    ) || lower.strip_suffix(".ini").is_some_and(|stem| {
        // Titanium saves <character>_<server> and UI_<character>_<server>.
        let character = stem.strip_prefix("ui_").unwrap_or(stem);
        character.split_once('_').is_some_and(|(name, server)| {
            !name.is_empty() && !server.is_empty() && name.bytes().all(|b| b.is_ascii_alphabetic())
        })
    })
}

/// Existing player settings and UI preferences are never replacement targets.
/// Unlike root settings, the UI defaults are installed when missing.
pub fn preserve_existing(path: &str) -> bool {
    if local_setting(path) {
        return true;
    }
    let mut parts = path.split('/');
    let (Some(dir), Some(skin), Some(file), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    dir.eq_ignore_ascii_case("uifiles")
        && !matches!(skin, "" | "." | "..")
        && (file
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("cur"))
            || ["defaults.ini", "TargetIndicator.ini", "desktop.ini"]
                .iter()
                .any(|name| file.eq_ignore_ascii_case(name)))
}

/// Inspect an existing directory without following links or opening unselected files.
/// Only paths present on disk appear as excluded or unexpected. A selected file
/// below an inaccessible directory is unreadable, never a repairable absence.
pub fn inspect(root: &Path, selected: &Selection, control: &Control<'_>) -> Result<Report> {
    inspect_for_review(root, selected.clone(), control).map(|(report, _)| report)
}

/// Return the precise expectations used to classify each finding. Use this
/// snapshot for display and allowances only, never as a download authorization.
pub fn inspect_for_review(
    root: &Path,
    selected: Selection,
    control: &Control<'_>,
) -> Result<(Report, Selection)> {
    inspect_tree(root, selected, control, false)
}

/// Use the active Titanium projection only for display. Resolve it after any
/// approved changes, then apply the installed server overlay as usual.
pub fn inspect_for_review_with_packs(
    root: &Path,
    mut selected: Selection,
    manifest: Option<&[u8]>,
    control: &Control<'_>,
) -> Result<(Report, Selection)> {
    check(control)?;
    if let Some(json) = manifest {
        let mut active = crate::manifest::detect::managed_graphics(root, json, &selected)?;
        for file in &mut selected.files {
            if let Some(projected) = active.remove(&file.path) {
                *file = projected;
            }
        }
        if !active.is_empty() {
            selected.excluded.retain(|path| !active.contains_key(path));
            selected.files.extend(active.into_values());
            selected.files.sort_by(|a, b| a.path.cmp(&b.path));
        }
    }
    inspect_for_review(root, selected, control)
}

/// Verify the initial configuration too before the player can customize it.
pub(crate) fn inspect_staged(
    root: &Path,
    selected: &Selection,
    control: &Control<'_>,
) -> Result<Report> {
    inspect_tree(root, selected.clone(), control, true).map(|(report, _)| report)
}

fn inspect_tree(
    root: &Path,
    mut selected: Selection,
    control: &Control<'_>,
    staged: bool,
) -> Result<(Report, Selection)> {
    check(control)?;
    ensure!(
        !selected.revision.trim().is_empty()
            && !selected.generation.trim().is_empty()
            && !selected.files.is_empty(),
        "empty selection or unknown revision"
    );
    let root = std::path::absolute(root)?;
    ensure!(
        metadata(&root).is_some_and(|m| m.is_dir()),
        "inaccessible or linked installation directory"
    );

    #[cfg(target_os = "macos")]
    let ignore_case = ignores_case(&root);
    #[cfg(not(target_os = "macos"))]
    let ignore_case = cfg!(windows);
    let mut pending = BTreeMap::new();
    if !staged && selected.generation == "titanium" {
        let server = crate::titanium::profile::ServerFiles::load(&root)?;
        selected.files.retain_mut(|entry| {
            if server.disabled(&entry.path) {
                selected.excluded.push(entry.path.clone());
                return false;
            }
            if let Some(owner) = server.get(&entry.path) {
                entry.clone_from(owner);
            }
            true
        });
    }
    for entry in &selected.files {
        ensure!(
            pending
                .insert(checked_key(&entry.path, ignore_case)?, entry)
                .is_none(),
            "duplicate selection path"
        );
    }
    let mut excluded = BTreeSet::new();
    for path in &selected.excluded {
        let name = checked_key(path, ignore_case)?;
        ensure!(!pending.contains_key(&name), "ambiguous selection");
        excluded.insert(name);
    }

    if !staged {
        pending.retain(|_, entry| !local_setting(&entry.path));
    }
    let total = pending.len();
    (control.progress)(0, total);
    let mut findings = Vec::new();
    let mut matched = Vec::new();
    let mut blocked = BTreeSet::new();
    let mut dirs = vec![(root, String::new())];
    while let Some((dir, prefix)) = dirs.pop() {
        check(control)?;
        let children = metadata(&dir)
            .filter(|m| m.is_dir())
            .and_then(|_| fs::read_dir(&dir).ok());
        let Some(children) = children else {
            ensure!(!prefix.is_empty(), "cannot list installation directory");
            blocked.insert(key(&prefix, ignore_case));
            findings.push(Finding {
                path: prefix,
                actual: None,
                state: State::Unreadable,
            });
            continue;
        };
        for child in children {
            check(control)?;
            let child = child.map_err(|_| anyhow::anyhow!("incomplete directory listing"))?;
            let filename = child.file_name();
            let path = if prefix.is_empty() {
                filename.to_string_lossy().into_owned()
            } else {
                format!("{prefix}/{}", filename.to_string_lossy())
            };
            let name = key(&path, ignore_case);
            let disk_path = child.path();
            if let Some(entry) = pending.remove(&name) {
                blocked.insert(name);
                matched.push(Matched {
                    path: filename.to_str().map(|_| disk_path),
                    entry,
                });
                continue;
            }
            let state = match metadata(&disk_path) {
                Some(m) if m.is_dir() && filename.to_str().is_some() => {
                    dirs.push((disk_path, path));
                    continue;
                }
                Some(m) if m.is_file() && filename.to_str().is_some() => {
                    blocked.insert(name.clone());
                    if excluded.contains(&name) || (!staged && local_setting(&path)) {
                        State::Excluded
                    } else {
                        State::Unexpected
                    }
                }
                _ => {
                    blocked.insert(name);
                    State::Unreadable
                }
            };
            findings.push(Finding {
                path,
                state,
                actual: None,
            });
        }
    }

    let workers = thread::available_parallelism().map_or(1, usize::from);
    inspect_matched(&matched, &mut findings, control, total, workers)?;
    if !staged {
        // Preserve exact matches as verified and leave unreadable paths visible.
        // Only a readable mismatch carries an actual fingerprint.
        for finding in &mut findings {
            if finding.actual.is_some() && preserve_existing(&finding.path) {
                finding.state = State::Excluded;
                finding.actual = None;
            }
        }
    }
    for (i, (name, entry)) in pending.iter().enumerate() {
        check(control)?;
        let inaccessible = name
            .match_indices('/')
            .any(|(end, _)| blocked.contains(&name[..end]));
        findings.push(Finding {
            path: entry.path.clone(),
            actual: None,
            state: if inaccessible {
                State::Unreadable
            } else {
                State::Missing
            },
        });
        (control.progress)(total - pending.len() + i + 1, total);
    }
    check(control)?;
    findings.sort_by(|a, b| a.path.cmp(&b.path));
    let report = Report {
        revision: selected.revision.clone(),
        findings,
    };
    Ok((report, selected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;

    fn fixture(paths: &[&str]) -> Selection {
        Selection {
            revision: "r1".into(),
            generation: "synthetic".into(),
            files: paths
                .iter()
                .map(|path| Entry {
                    path: path.to_string(),
                    size: 3,
                    sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                        .into(),
                    component: "classic".into(),
                    kind: Kind::Required,
                })
                .collect(),
            excluded: vec!["other".into(), "absent".into()],
        }
    }

    fn scan(root: &Path, paths: &[&str]) -> Result<Report> {
        inspect(
            root,
            &fixture(paths),
            &Control {
                cancel: &AtomicBool::new(false),
                progress: &|_, _| {},
            },
        )
    }

    #[test]
    fn mixed_case_installation_uses_the_volume_spelling_rules() -> Result<()> {
        let tmp = tempdir()?;
        let root = tmp.path();
        fs::write(root.join("EQGAME.EXE"), b"abc")?;
        let result = scan(root, &["eqgame.exe"])?;
        let selected = result
            .findings
            .iter()
            .find(|f| f.path == "eqgame.exe")
            .unwrap();
        let expected =
            if cfg!(any(windows, target_os = "macos")) && root.join("eqgame.exe").exists() {
                State::Verified
            } else {
                State::Missing
            };
        assert_eq!(selected.state, expected);
        Ok(())
    }

    #[test]
    fn proxy_exclusions_do_not_hide_nested_or_similarly_named_files() -> Result<()> {
        let tmp = tempdir()?;
        fs::create_dir(tmp.path().join("P99 Login Proxy"))?;
        let paths = [
            "P99 Login Proxy/proxyconfig.ini",
            "local_accounts.csv.bak",
            "P99LoginProxy-copy.exe",
        ];
        for name in paths {
            fs::write(tmp.path().join(name), b"abc")?;
        }
        let report = scan(tmp.path(), &paths)?;
        assert_eq!(report.findings.len(), paths.len());
        assert!(report.findings.iter().all(|f| f.state == State::Verified));
        Ok(())
    }

    #[test]
    fn only_the_exact_mac_proxy_members_are_excluded_on_mac() -> Result<()> {
        let tmp = tempdir()?;
        let files = [
            "P99 Login Proxy.app/Contents/MacOS/P99LoginProxy",
            "P99 Login Proxy.app/Contents/Info.plist",
            "P99 Login Proxy.app/Contents/Resources/icon.icns",
            "P99 Login Proxy.app/Contents/_CodeSignature/CodeResources",
        ];
        let extra = [
            "P99LoginProxy",
            "P99 Login Proxy.app/Contents/MacOS/other",
            "P99 Login Proxy.app/Contents/Resources/icon.icns.bak",
            "elsewhere/P99 Login Proxy.app/Contents/Info.plist",
            "Other.app/Contents/MacOS/P99LoginProxy",
        ];
        for name in files.into_iter().chain(extra) {
            let path = tmp.path().join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, b"abc")?;
        }
        fs::write(tmp.path().join("zone.s3d"), b"abc")?;
        let report = scan(tmp.path(), &["zone.s3d"])?;
        assert_eq!(report.findings.len(), files.len() + extra.len() + 1);
        for item in report.findings {
            let expected = if item.path == "zone.s3d" {
                State::Verified
            } else if cfg!(target_os = "macos") && files.contains(&item.path.as_str()) {
                State::Excluded
            } else {
                State::Unexpected
            };
            assert_eq!(item.state, expected, "{}", item.path);
        }
        Ok(())
    }

    #[test]
    fn played_settings_are_excluded_but_staged_settings_and_stock_files_are_verified() -> Result<()>
    {
        let tmp = tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join("Resources"))?;
        let settings = [
            "EQHOST.txt",
            "eqclient.ini",
            "LoginSettings.ini",
            "eqlsClient.ini",
            "UI_Player_Blue.ini",
            "Player_Blue.ini",
            #[cfg(not(target_os = "macos"))]
            crate::proxy_install::executable_name(),
            "ProxyConfig.ini",
            "local_accounts.csv",
            "local_characters.csv",
            "proxy.log",
        ];
        for name in settings {
            fs::write(root.join(name), b"edited")?;
        }
        for name in ["defaults.ini", "Resources/eqclient.ini", "zone.s3d"] {
            fs::write(root.join(name), b"bad")?;
        }
        let mut paths = settings.to_vec();
        paths.extend([
            "eqhosts.txt",
            "defaults.ini",
            "Resources/eqclient.ini",
            "zone.s3d",
        ]);
        let selected = fixture(&paths);
        let progress = std::cell::Cell::new((0, 0));
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|n, total| progress.set((n, total)),
        };
        let local = inspect(root, &selected, &control)?;
        assert_eq!(progress.get(), (3, 3));
        assert_eq!(local.findings.len(), settings.len() + 3);
        for f in &local.findings {
            if settings.contains(&f.path.as_str()) {
                assert_eq!(f.state, State::Excluded);
                assert!(f.actual.is_none());
            } else {
                assert_eq!(f.state, State::HashMismatch);
            }
        }
        let strict = inspect_staged(root, &selected, &control)?;
        assert_eq!(progress.get(), (paths.len(), paths.len()));
        assert!(
            strict
                .findings
                .iter()
                .any(|f| f.path == "eqhosts.txt" && f.state == State::Missing)
        );
        assert_eq!(
            strict
                .findings
                .iter()
                .filter(|f| f.state == State::SizeMismatch)
                .count(),
            settings.len()
        );
        Ok(())
    }

    #[test]
    fn ui_defaults_are_installable_but_existing_customizations_are_preserved() -> Result<()> {
        let tmp = tempdir()?;
        let root = tmp.path();
        fs::create_dir_all(root.join("uifiles/Theme"))?;
        let paths = [
            "uifiles/Theme/Arrow.CUR",
            "uifiles/Theme/defaults.ini",
            "uifiles/Theme/TargetIndicator.ini",
            "uifiles/Theme/Desktop.INI",
            "uifiles/Theme/other.cur",
            "uifiles/Theme/original.cur",
            "uifiles/Theme/EQUI.xml",
        ];
        for path in &paths[..4] {
            fs::write(root.join(path), b"edited")?;
        }
        fs::write(root.join(paths[5]), b"abc")?;
        fs::write(root.join(paths[6]), b"xyz")?;
        let mut selected = fixture(&paths);
        for entry in &mut selected.files {
            entry.kind = Kind::Skin;
        }
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let local = inspect(root, &selected, &control)?;
        let staged = inspect_staged(root, &selected, &control)?;
        let state = |report: &Report, path: &str| {
            report
                .findings
                .iter()
                .find(|f| f.path == path)
                .unwrap()
                .state
        };
        for path in &paths[..4] {
            assert_eq!(state(&local, path), State::Excluded);
            assert_eq!(state(&staged, path), State::Customized);
        }
        assert!(
            local
                .findings
                .iter()
                .filter(|f| f.state == State::Excluded)
                .all(|f| f.actual.is_none())
        );
        assert_eq!(state(&local, paths[4]), State::Missing);
        assert_eq!(state(&local, paths[5]), State::Verified);
        assert_eq!(state(&local, paths[6]), State::Customized);
        assert!(preserve_existing("EQHOST.txt"));
        assert!(preserve_existing("UIFILES/other/file.cur"));
        for path in [
            "defaults.ini",
            "Resources/Sky/defaults.ini",
            "uifiles/skin/other.ini",
            "uifiles/skin/sub/file.cur",
            "uifiles/skin/file.cur.bak",
            "uifiles/file.cur",
        ] {
            assert!(!preserve_existing(path));
        }
        Ok(())
    }

    #[test]
    fn distinguishes_same_length_corruption_customizations_and_coverage() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join("maps")).unwrap();
        let files = [
            ("zone", "abc"),
            ("bad", "abc!"),
            ("wrong", "bac"),
            ("maps/new", "def"),
            ("skin", "u"),
            ("other", ""),
            ("mine.ini", "xyz"),
        ];
        for (path, data) in files {
            fs::write(root.join(path), data).unwrap();
        }
        let mut selected = fixture(&["zone", "bad", "wrong", "maps/new", "skin", "missing"]);
        selected.files[3].kind = Kind::Map;
        selected.files[4].kind = Kind::Skin;
        let events = std::cell::RefCell::new(Vec::new());
        let report = inspect(
            &root,
            &selected,
            &Control {
                cancel: &AtomicBool::new(false),
                progress: &|n, total| events.borrow_mut().push((n, total)),
            },
        )
        .unwrap();
        assert_eq!(report.revision, "r1");
        assert_eq!(
            events.into_inner(),
            (0..=6).map(|i| (i, 6)).collect::<Vec<_>>()
        );
        let actual: Vec<_> = report
            .findings
            .iter()
            .map(|f| (f.path.as_str(), f.state))
            .collect();
        assert_eq!(
            actual,
            [
                ("bad", State::SizeMismatch),
                ("maps/new", State::Customized),
                ("mine.ini", State::Unexpected),
                ("missing", State::Missing),
                ("other", State::Excluded),
                ("skin", State::Customized),
                ("wrong", State::HashMismatch),
                ("zone", State::Verified),
            ]
        );
        let fingerprints: Vec<_> = report
            .findings
            .iter()
            .filter_map(|f| {
                f.actual
                    .as_ref()
                    .map(|fp| (f.path.as_str(), fp.size, fp.sha256.as_str()))
            })
            .collect();
        assert_eq!(
            fingerprints,
            [
                (
                    "bad",
                    4,
                    "53e0eff3204626f3e256ca636572d7ccdf8eb5a190c9defa3fa567bc63866b76"
                ),
                (
                    "maps/new",
                    3,
                    "cb8379ac2098aa165029e3938a51da0bcecfc008fd6795f401178647f96c5b34"
                ),
                (
                    "skin",
                    1,
                    "0bfe935e70c321c7ca3afc75ce0d0ca2f98b5422e008bb31c00c6d7f1f1c0ad6"
                ),
                (
                    "wrong",
                    3,
                    "268a6cb0fda1c6f872af9fada6e289f31abeb8a9c2e18104ef29a65f0898448d"
                ),
            ]
        );
        for (path, data) in files {
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), data);
        }
        assert!(!root.join("missing").exists());
    }

    #[test]
    fn size_mismatch_fingerprints_include_bytes_past_the_first_chunk() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut data = vec![0; 128 * 1024 + 1];
        let mut observed = |last| {
            *data.last_mut().unwrap() = last;
            fs::write(root.join("zone"), &data).unwrap();
            let report = scan(&root, &["zone"]).unwrap();
            let finding = &report.findings[0];
            assert_eq!(finding.state, State::SizeMismatch);
            finding.actual.clone().unwrap()
        };
        let first = observed(1);
        let second = observed(2);
        assert_eq!(first.size, 128 * 1024 + 1);
        assert_eq!(first.size, second.size);
        assert_ne!(first.sha256, second.sha256);
    }

    #[test]
    fn rejects_bad_selections_and_invalid_roots() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for path in ["../x", "d/../x", "/x", "C:/x", "d\\x", "x:stream", ""] {
            assert!(scan(&root, &[path]).is_err());
        }
        assert!(scan(&root, &[]).is_err());
        assert!(scan(&root, &["dup", "dup"]).is_err());
        assert!(scan(&root, &["other"]).is_err());
        assert!(scan(&root.join("absent"), &["x"]).is_err());
        assert!(!root.join("absent").exists());
    }

    #[test]
    fn blocked_paths_are_not_missing() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("file"), "xy").unwrap();
        let report = scan(&root, &["dir", "file/child"]).unwrap();
        assert_eq!(
            report
                .findings
                .iter()
                .filter(|f| f.state == State::Unreadable)
                .count(),
            2
        );
    }

    #[test]
    fn parallel_verification_matches_serial_and_reports_on_the_caller() -> Result<()> {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        let mut selection = fixture(&["ok", "large", "edit", "folder", "lost", "skin"]);
        selection.files[5].kind = Kind::Skin;
        fs::write(root.join("ok"), "abc")?;
        fs::write(root.join("large"), vec![1; 400_000])?;
        fs::write(root.join("edit"), "abd")?;
        fs::create_dir(root.join("folder"))?;
        fs::write(root.join("skin"), "custom")?;
        let files = selection
            .files
            .iter()
            .map(|entry| Matched {
                path: Some(root.join(&entry.path)),
                entry,
            })
            .collect::<Vec<_>>();
        let caller = thread::current().id();
        let run = |workers| -> Result<Vec<Finding>> {
            let mut results = Vec::new();
            let done = std::cell::Cell::new(0);
            let control = Control {
                cancel: &AtomicBool::new(false),
                progress: &|n, total| {
                    assert_eq!(thread::current().id(), caller);
                    assert_eq!(total, files.len());
                    assert_eq!(n, done.get() + 1);
                    done.set(n);
                },
            };
            inspect_matched(&files, &mut results, &control, files.len(), workers)?;
            assert_eq!(done.get(), files.len());
            results.sort_by(|a, b| a.path.cmp(&b.path));
            Ok(results)
        };
        let serial = run(1)?;
        assert_eq!(serial, run(2)?);
        assert_eq!(serial, run(4)?);
        assert!(
            serial
                .iter()
                .filter(|f| f.path == "lost" || f.path == "folder")
                .all(|f| f.state == State::Unreadable)
        );
        Ok(())
    }

    #[test]
    fn cancellation_while_workers_are_sending_stops_progress() -> Result<()> {
        let tmp = tempdir()?;
        let path = tmp.path().canonicalize()?.join("zone");
        fs::write(&path, "abc")?;
        let selection = fixture(&["zone"]);
        let files = (0..100)
            .map(|_| Matched {
                path: Some(path.clone()),
                entry: &selection.files[0],
            })
            .collect::<Vec<_>>();
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|n, _| {
                assert_eq!(n, 1);
                cancel.store(true, Ordering::Relaxed);
            },
        };
        let result = inspect_matched(&files, &mut Vec::new(), &control, files.len(), 4);
        assert_eq!(result.unwrap_err().to_string(), "cancelled");
        Ok(())
    }

    #[test]
    fn cancellation_does_not_produce_a_partial_report() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cancel = AtomicBool::new(false);
        let result = inspect(
            &root,
            &fixture(&["missing"]),
            &Control {
                cancel: &cancel,
                progress: &|i, _| {
                    if i == 1 {
                        cancel.store(true, Ordering::Relaxed)
                    }
                },
            },
        );
        assert_eq!(result.unwrap_err().to_string(), "cancelled");
    }

    #[cfg(windows)]
    #[test]
    fn locked_file_is_unreadable_and_case_is_preserved_from_the_manifest() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join("Zone"), "abc").unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(root.join("Zone"))
            .unwrap();
        assert_eq!(
            scan(&root, &["zone"]).unwrap().findings,
            [Finding {
                path: "zone".into(),
                actual: None,
                state: State::Unreadable
            }]
        );
        let mut mismatched = fixture(&["zone"]);
        mismatched.files[0].size = 4;
        let report = inspect(
            &root,
            &mismatched,
            &Control {
                cancel: &AtomicBool::new(false),
                progress: &|_, _| {},
            },
        )
        .unwrap();
        assert_eq!(report.findings[0].state, State::Unreadable);
        assert!(report.findings[0].actual.is_none());
        drop(lock);
        assert_eq!(
            scan(&root, &["zone"]).unwrap().findings,
            [Finding {
                path: "zone".into(),
                actual: None,
                state: State::Verified
            }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn skips_linked_files() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("install");
        fs::create_dir(&root).unwrap();
        fs::write(base.join("outside"), "abc").unwrap();
        std::os::unix::fs::symlink(base.join("outside"), root.join("file")).unwrap();
        assert_eq!(
            scan(&root, &["file"]).unwrap().findings,
            [Finding {
                path: "file".into(),
                actual: None,
                state: State::Unreadable
            }]
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn skips_linked_directories_and_rejects_linked_roots() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("install");
        let outside = base.join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(outside.join("sub")).unwrap();
        fs::write(outside.join("sub/test"), "abc").unwrap();
        let link = root.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        {
            // Junctions require no developer-mode symlink privilege.
            let status = std::process::Command::new("cmd.exe")
                .current_dir(&base)
                .args(["/d", "/c", "mklink", "/J", r"install\link", "outside"])
                .output()
                .unwrap()
                .status;
            assert!(status.success());
        }
        let report = scan(&root, &["link/sub/test"]).unwrap();
        assert_eq!(report.findings.len(), 2);
        assert!(report.findings.iter().all(|f| f.state == State::Unreadable));
        assert!(scan(&link, &["sub/test"]).is_err());
        assert!(scan(&link.join("sub"), &["test"]).is_err());
    }
}
