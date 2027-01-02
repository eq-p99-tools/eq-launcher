use super::*;
use crate::Kind;
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;

const SHA_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn selection(paths: &[&str]) -> Selection {
    Selection {
        server_component: None,
        revision: "demo".into(),
        generation: "synthetic".into(),
        files: paths
            .iter()
            .map(|path| Entry {
                path: (*path).into(),
                size: 3,
                sha256: SHA_ABC.into(),
                component: "classic".into(),
                kind: if path.starts_with("maps/") {
                    Kind::Map
                } else {
                    Kind::Required
                },
            })
            .collect(),
        excluded: vec!["later.zone".into()],
    }
}

fn control() -> Control<'static> {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &CANCEL,
        progress: &|_, _| {},
    }
}

struct Fixture {
    _tmp: TempDir,
    donor: PathBuf,
    target: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let donor = tmp.path().join("source folder");
        let target = tmp.path().join("target folder");
        fs::create_dir(&donor).unwrap();
        fs::create_dir(&target).unwrap();
        Self {
            _tmp: tmp,
            donor,
            target,
        }
    }

    fn plan(&self, paths: &[&str]) -> Plan {
        preview(&self.target, &self.donor, &selection(paths), &control()).unwrap()
    }

    fn assert_empty(&self) {
        assert_eq!(fs::read_dir(&self.target).unwrap().count(), 0);
    }
}

#[test]
fn reject_mounts_on_the_destination_chain_even_on_the_same_device() {
    let f = Fixture::new();
    let target = Root::open(&f.target).unwrap();
    let maps = f.target.join("maps");
    fs::create_dir_all(maps.join("custom")).unwrap();
    let binding = Handle::from_path(&maps).unwrap();
    let id = |dir: &Handle| {
        // The synthetic mount shares the same filesystem as its parent.
        parse_mount_id(if dir == &binding {
            "pos:\t0\nflags:\t0100000\nmnt_id:\t86\nino:\t34\n"
        } else {
            "mnt_id:\t85\n"
        })
    };
    let files = selection(&["maps/custom/demo.txt", "other/demo.txt", "root.dat"]);
    assert!(check_mounts_with(&target, &files.files[0], id).is_err());
    assert!(check_mounts_with(&target, &files.files[1], id).is_ok());
    assert!(check_mounts_with(&target, &files.files[2], id).is_ok());
    assert!(check_mounts_with(&target, &files.files[0], |_| Ok(85)).is_ok());
    assert!(check_mounts_with(&target, &files.files[0], |_| parse_mount_id("ino: 4")).is_err());
    assert!(parse_mount_id("mnt_id: unknown").is_err());
    assert!(!f.target.join("other").exists());
}

#[test]
fn insufficient_space_prevents_even_the_first_addition() {
    let f = Fixture::new();
    fs::write(f.donor.join("one.dat"), b"abc").unwrap();
    fs::write(f.donor.join("two.dat"), b"abc").unwrap();
    let mut plan = f.plan(&["one.dat", "two.dat"]);
    assert!(plan.space_error().is_none());
    // Simulate a total that cannot fit without filling the host drive.
    plan.additions[1].size = u64::MAX;
    assert!(apply(&plan, &control()).is_err());
    f.assert_empty();

    plan.additions[1].size = 3;
    plan.space_error = Some("space unavailable".into());
    assert!(apply(&plan, &control()).is_err());
    f.assert_empty();
}

#[test]
fn empty_install_is_selective_and_idempotent() {
    let f = Fixture::new();
    fs::create_dir(f.donor.join("maps")).unwrap();
    for file in ["a.dat", "maps/b.dat", "eqclient.ini", "later.zone", "junk"] {
        fs::write(f.donor.join(file), b"abc").unwrap();
    }
    let plan = f.plan(&["a.dat", "maps/b.dat", "eqclient.ini"]);
    f.assert_empty();
    assert_eq!(plan.bytes(), 6);
    assert_eq!(plan.additions().len(), 2);
    assert!(plan.unresolved().is_empty());
    assert_eq!(apply(&plan, &control()).unwrap(), 2);
    assert_eq!(fs::read(f.target.join("maps/b.dat")).unwrap(), b"abc");
    assert_eq!(fs::read(f.target.join("a.dat")).unwrap(), b"abc");
    assert_eq!(fs::read_dir(&f.target).unwrap().count(), 2);
    assert_eq!(fs::read_dir(&f.donor).unwrap().count(), 5);
    assert!(f.plan(&["a.dat", "maps/b.dat"]).additions().is_empty());
}

#[test]
fn unresolved_rows_distinguish_installed_files_from_source_failures() {
    let f = Fixture::new();
    fs::write(f.target.join("short.dat"), b"a").unwrap();
    fs::write(f.target.join("different.dat"), b"xyz").unwrap();
    fs::write(f.donor.join("small.dat"), b"ab").unwrap();
    fs::write(f.donor.join("wrong.dat"), b"xyz").unwrap();
    fs::create_dir(f.donor.join("directory.dat")).unwrap();
    fs::create_dir(f.target.join("folder.dat")).unwrap();
    let plan = f.plan(&[
        "short.dat",
        "different.dat",
        "small.dat",
        "wrong.dat",
        "absent.dat",
        "private.ini",
        "directory.dat",
        "folder.dat",
    ]);
    assert!(plan.additions().is_empty());
    assert_eq!(
        plan.unresolved(),
        [
            "short.dat: installed size differs, file preserved",
            "different.dat: installed SHA-256 differs, file preserved",
            "small.dat: missing, source size differs",
            "wrong.dat: missing, source SHA-256 differs",
            "absent.dat: missing from both installation and source",
            "private.ini: missing, protected path or unsupported file type",
            "directory.dat: missing, source path contains a link or conflicting file type",
            "folder.dat: installation path contains a link or conflicting file type",
        ]
    );
}

#[test]
fn partial_donor_preserves_maps_and_existing_corrupt_files() {
    let f = Fixture::new();
    fs::create_dir(f.target.join("maps")).unwrap();
    for file in ["maps/custom.dat", "existing.dat", "prefs.ini", "unknown"] {
        fs::write(f.target.join(file), b"own").unwrap();
    }
    fs::write(f.donor.join("wrong.dat"), b"bad").unwrap();
    fs::write(f.donor.join("good.dat"), b"abc").unwrap();
    let plan = f.plan(&[
        "good.dat",
        "wrong.dat",
        "missing.dat",
        "maps/custom.dat",
        "existing.dat",
    ]);
    assert_eq!(plan.unresolved().len(), 4);
    assert_eq!(apply(&plan, &control()).unwrap(), 1);
    assert!(!f.target.join("wrong.dat").exists());
    assert!(!f.target.join("missing.dat").exists());
    for file in ["maps/custom.dat", "existing.dat", "prefs.ini", "unknown"] {
        assert_eq!(fs::read(f.target.join(file)).unwrap(), b"own");
    }
}

#[test]
fn invalid_selection_and_overlapping_roots_fail_before_writes() {
    let f = Fixture::new();
    for paths in [
        &[][..],
        &["../bad"][..],
        &["a.dat", "A.dat"],
        &[".eq-launcher-X.part"],
    ] {
        assert!(preview(&f.target, &f.donor, &selection(paths), &control()).is_err());
    }
    let parent = f.target.parent().unwrap();
    for (a, b) in [
        (f.target.as_path(), f.target.as_path()),
        (parent, &f.target),
        (&f.target, parent),
    ] {
        assert!(preview(a, b, &selection(&["a.dat"]), &control()).is_err());
    }
    f.assert_empty();
}

#[test]
fn changed_donor_and_disconnected_share_are_safe_to_retry() {
    let f = Fixture::new();
    fs::write(f.donor.join("a.dat"), b"abc").unwrap();
    let plan = f.plan(&["a.dat"]);
    fs::write(f.donor.join("a.dat"), b"BAD").unwrap();
    assert!(apply(&plan, &control()).is_err());
    f.assert_empty();
    fs::rename(&f.donor, f.donor.with_file_name("offline")).unwrap();
    assert!(apply(&plan, &control()).is_err());
    f.assert_empty();
}

#[test]
fn concurrent_creation_and_swapped_root_are_refused() {
    let f = Fixture::new();
    fs::write(f.donor.join("a.dat"), b"abc").unwrap();
    let plan = f.plan(&["a.dat"]);
    fs::write(f.target.join("a.dat"), b"mine").unwrap();
    assert!(apply(&plan, &control()).is_err());
    assert_eq!(fs::read(f.target.join("a.dat")).unwrap(), b"mine");
    fs::rename(&f.target, f.target.with_file_name("previous")).unwrap();
    fs::create_dir(&f.target).unwrap();
    assert!(apply(&plan, &control()).is_err());
    f.assert_empty();
}

#[test]
fn cancellation_and_restart_recheck_verified_files() {
    let f = Fixture::new();
    for file in ["one.dat", "two.dat"] {
        fs::write(f.donor.join(file), b"abc").unwrap();
    }
    let selected = ["one.dat", "two.dat"];
    let plan = f.plan(&selected);
    let cancel = AtomicBool::new(false);
    let stop = Control {
        cancel: &cancel,
        progress: &|done, _| {
            if done == 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    };
    assert!(apply(&plan, &stop).is_err());
    assert_eq!(fs::read(f.target.join("one.dat")).unwrap(), b"abc");
    assert!(!f.target.join("two.dat").exists());
    assert!(preview(&f.target, &f.donor, &selection(&selected), &stop).is_err());

    // Simulate a crash during the next file. Residual scratch files are
    // never treated as evidence that a selected file was already repaired.
    let residue = f.target.join(".eq-launcher-aborted.part");
    fs::write(&residue, b"ab").unwrap();
    let retry = f.plan(&selected);
    assert_eq!(retry.bytes(), 3);
    assert_eq!(apply(&retry, &control()).unwrap(), 1);
    assert_eq!(fs::read(residue).unwrap(), b"ab");
    assert!(f.plan(&selected).additions().is_empty());
}

#[test]
fn copy_is_bounded_and_propagates_storage_errors() {
    struct Full;
    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let err = copy_exact(&b"abc"[..], Full, 3, &control()).unwrap_err();
    assert_eq!(
        err.downcast_ref::<std::io::Error>().unwrap().kind(),
        ErrorKind::StorageFull
    );
    let mut data = vec![];
    assert!(copy_exact(&b"abcde"[..], &mut data, 3, &control()).is_err());
    assert_eq!(&data, b"abc");
    assert!(copy_exact(&b"ab"[..], std::io::sink(), 3, &control()).is_err());
}

#[cfg(windows)]
#[test]
fn exclusive_lock_is_reported_without_publishing() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    let a = f.donor.join("a.dat");
    fs::write(&a, b"abc").unwrap();
    let plan = f.plan(&["a.dat"]);
    let _lock = File::options().read(true).share_mode(0).open(a).unwrap();
    assert!(f.plan(&["a.dat"]).unresolved()[0].contains("source file is unreadable"));
    assert!(apply(&plan, &control()).is_err());
    f.assert_empty();
}

#[cfg(any(unix, windows))]
#[test]
fn linked_directories_are_rejected_even_after_preview() {
    let f = Fixture::new();
    let source = f.donor.join("maps");
    let destination = f.target.join("maps");
    let outside = f.target.with_file_name("outside");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(source.join("a.dat"), b"abc").unwrap();
    let plan = f.plan(&["maps/a.dat"]);
    assert_eq!(plan.additions().len(), 1);

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &destination).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:JUNCTION_PATH -Target $env:JUNCTION_TARGET | Out-Null"])
        .env("JUNCTION_PATH", &destination)
        .env("JUNCTION_TARGET", &outside)
        .status().unwrap().success());

    assert_eq!(f.plan(&["maps/a.dat"]).unresolved().len(), 1);
    assert!(apply(&plan, &control()).is_err());
    assert!(!outside.join("a.dat").exists());
    assert!(preview(&destination, &f.donor, &selection(&["a.dat"]), &control()).is_err());
    fs::create_dir(outside.join("nested")).unwrap();
    let nested = destination.join("nested");
    assert!(preview(&nested, &f.donor, &selection(&["a.dat"]), &control()).is_err());
    assert!(preview(&f.donor, &nested, &selection(&["a.dat"]), &control()).is_err());
    assert_eq!(
        preview(&f.donor, &f.target, &selection(&["maps/b.dat"]), &control())
            .unwrap()
            .unresolved()
            .len(),
        1
    );
}

#[test]
fn unsigned_manifest_cannot_install_programs_or_configure_git() {
    let f = Fixture::new();
    for ext in [
        "ExE", "DLL", "com", "bat", "cmd", "scr", "ps1", "lnk", "msi", "js", "sh", "desktop",
        "vbs", "jar", "url", "ini", "log",
    ] {
        let name = format!("abc.{ext}");
        fs::write(f.donor.join(&name), b"abc").unwrap();
        let plan = f.plan(&[&name]);
        assert!(plan.additions().is_empty(), "unexpected addition {name}");
        assert_eq!(plan.unresolved().len(), 1);
    }
    for name in [".git/config", "a/.Git/hook.txt"] {
        assert!(preview(&f.target, &f.donor, &selection(&[name]), &control()).is_err());
    }
    let metadata = f.donor.join(".git");
    fs::create_dir(&metadata).unwrap();
    assert!(preview(&metadata, &f.target, &selection(&["a.dat"]), &control()).is_err());
    fs::write(f.target.join("present.exe"), b"abc").unwrap();
    let existing = f.plan(&["present.exe"]);
    assert!(existing.unresolved().is_empty());
    assert!(existing.additions().is_empty());
}

#[test]
fn torrent_rechecks_space_before_next_layer_and_reserves_publication() -> Result<()> {
    let f = Fixture::new();
    let selected = selection(&["one.eqg", "two.s3d"]);
    let plan = torrent::preview(
        &f.target,
        &f.donor,
        &selected,
        &selected.files,
        &control(),
        None,
    )?;
    assert_eq!(plan.additions().len(), 2);
    let remaining = std::collections::HashSet::from(["two.s3d"]);
    let initial = plan.budgets()[0].required;
    crate::space::with_available(&[initial - 1, crate::space::MARGIN], || {
        plan.recheck_layer(&remaining).unwrap();
        assert!(
            plan.recheck_layer(&remaining)
                .unwrap_err()
                .to_string()
                .contains("shortfall")
        );
    });
    assert!(!f.target.join("one.eqg").exists());
    Ok(())
}

#[test]
fn torrent_authorizes_only_missing_eligible_data_then_reuses_local_approval() -> Result<()> {
    let f = Fixture::new();
    let staging = f.donor.join("prefs/cache");
    let mut selected = selection(&[
        "zones/one.eqg",
        "eqgame.exe",
        "broken.dat",
        "maps/custom/private.txt",
        "skin.dds",
        "EQhost.TXT",
        "userdata/notes.txt",
        "present.s3d",
        "not-listed.dat",
    ]);
    selected.files[4].kind = Kind::Skin;
    fs::write(f.target.join("broken.dat"), b"own")?;
    fs::write(f.target.join("present.s3d"), b"abc")?;
    let mut available = selected.files[..8].to_vec();
    available.push(selection(&["extra.dat"]).files.remove(0));
    let plan = torrent::preview(&f.target, &staging, &selected, &available, &control(), None)?;
    assert_eq!(plan.additions(), &selected.files[..1]);
    assert_eq!(plan.bytes(), 3);
    assert_eq!(plan.kept_modified(), ["broken.dat"]);
    assert_eq!(plan.unresolved().len(), 5);
    assert!(plan.unresolved().iter().all(|s| !s.contains("EQhost")));
    assert!(plan.space_error().is_none());
    assert_eq!(plan.budgets().len(), 1);
    // Two files, two relative parent directories, two missing staging
    // ancestors and the private temporary folder on a shared volume.
    assert!(plan.budgets()[0].required >= crate::space::MARGIN + 7 * 4096);
    plan.recheck()?;
    assert!(!f.donor.join("prefs").exists());
    assert!(!f.target.join("zones").exists());

    let stage = plan.create_stage()?;
    let content = stage.path().join("payload");
    fs::create_dir_all(content.join("zones"))?;
    fs::write(content.join("zones/one.eqg"), b"abc")?;
    fs::write(content.join("extra.dat"), b"abc")?;
    let approved = torrent::staged(&plan, &content, &control())?;
    assert!(!f.target.join("zones").exists());
    assert_eq!(approved.additions(), plan.additions());
    assert_eq!(apply(&approved, &control())?, 1);
    assert_eq!(fs::read(f.target.join("zones/one.eqg"))?, b"abc");
    assert_eq!(fs::read(f.target.join("broken.dat"))?, b"own");
    assert!(!f.target.join("extra.dat").exists());
    assert!(plan.recheck().is_err());
    Ok(())
}

#[test]
fn abandoned_stages_are_deleted_but_never_one_in_use() -> Result<()> {
    let f = Fixture::new();
    let parent = f.donor.join("private/staging");
    torrent::remove_abandoned_stages(&parent)?;
    assert!(!parent.exists());

    // As after a crash, beside a resumable download and other folders.
    let abandoned = parent.join(".eq-launcher-torrent-abc123");
    fs::create_dir_all(abandoned.join("zones"))?;
    fs::write(abandoned.join("zones/one.eqg"), b"abc")?;
    let others = [
        ".eq-launcher-resume-v1",
        "other",
        ".eq-launcher-torrent-backups",
        ".eq-launcher-torrent-ab!123",
    ]
    .map(|name| parent.join(name));
    for other in &others {
        fs::create_dir(other)?;
    }
    fs::write(f.target.join("own.dat"), b"own")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&f.target, parent.join(".eq-launcher-torrent-link"))?;

    // Two launchers download at the same time.
    let selected = selection(&["zones/one.eqg"]);
    let stage = || {
        torrent::preview(
            &f.target,
            &parent,
            &selected,
            &selected.files,
            &control(),
            None,
        )?
        .create_stage()
    };
    let mut stages = vec![stage()?, stage()?];
    while let Some(stage) = stages.last() {
        torrent::remove_abandoned_stages(&parent)?;
        assert!(stage.path().is_dir() && abandoned.is_dir());
        let path = stage.path().to_owned();
        stages.pop();
        assert!(!path.exists());
    }
    torrent::remove_abandoned_stages(&parent)?;
    assert!(!abandoned.exists());
    assert!(others.iter().all(|other| other.is_dir()));
    assert_eq!(fs::read(f.target.join("own.dat"))?, b"own");
    assert!(stage()?.path().is_dir());
    Ok(())
}

#[test]
fn abandoned_stage_cleanup_refuses_a_redirected_parent_or_ancestor() -> Result<()> {
    let f = Fixture::new();
    let alias = f.donor.join("alias");
    let stage = ".eq-launcher-torrent-ABC123";
    for dir in [&f.target, &f.target.join("staging")] {
        fs::create_dir_all(dir.join(stage))?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&f.target, &alias)?;
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_dir(&f.target, &alias) {
        if error.raw_os_error() == Some(1314) {
            return Ok(()); // No permission to create symbolic links.
        }
        return Err(error.into());
    }
    for parent in [&alias, &alias.join("staging")] {
        assert!(torrent::remove_abandoned_stages(parent).is_err());
        assert!(parent.join(stage).is_dir());
        assert!(!parent.with_added_extension("lock").exists());
    }
    Ok(())
}

#[test]
fn torrent_invalid_catalog_and_unmatched_entries_cannot_start_staging() -> Result<()> {
    let f = Fixture::new();
    let selected = selection(&["a.dat"]);
    let preview =
        |files: &[Entry]| torrent::preview(&f.target, &f.donor, &selected, files, &control(), None);
    for names in [
        &["../a.dat"][..],
        &["a.dat", "A.DAT"],
        &["a.dat", "a.dat/x.dat"],
        &[".git/a.dat"],
    ] {
        assert!(preview(&selection(names).files).is_err());
    }
    let mut available = selected.files.clone();
    available[0].sha256.clear();
    assert!(preview(&available).is_err());
    available[0].sha256 = "0".repeat(64);
    assert!(preview(&available)?.create_stage().is_err());
    available[0].sha256 = SHA_ABC.into();
    available[0].size = 4;
    assert!(preview(&available)?.additions().is_empty());
    assert!(preview(&[])?.additions().is_empty());
    assert!(
        torrent::preview(
            &f.target,
            &f.target.join("cache"),
            &selected,
            &selected.files,
            &control(),
            None
        )
        .is_err()
    );
    let mut huge = selected.clone();
    huge.files[0].size = u64::MAX;
    let blocked = torrent::preview(&f.target, &f.donor, &huge, &huge.files, &control(), None)?;
    assert!(blocked.space_error().is_some() && blocked.create_stage().is_err());
    assert_eq!(fs::read_dir(&f.donor)?.count(), 0);
    f.assert_empty();
    Ok(())
}

#[test]
fn torrent_rejects_stale_targets_corrupt_stage_and_post_verification_edits() -> Result<()> {
    let f = Fixture::new();
    let selected = selection(&["a.dat", "b.dat"]);
    let plan = torrent::preview(
        &f.target,
        &f.donor,
        &selected,
        &selected.files,
        &control(),
        None,
    )?;
    let stage = plan.create_stage()?;
    let verify = || torrent::staged(&plan, stage.path(), &control());
    assert!(torrent::staged(&plan, &f.donor, &control()).is_err());
    fs::write(stage.path().join("a.dat"), b"abc")?;
    assert!(verify().is_err());
    fs::write(stage.path().join("b.dat"), b"bad")?;
    assert!(verify().is_err());
    f.assert_empty();
    fs::write(stage.path().join("b.dat"), b"abc")?;
    let approved = verify()?;
    fs::write(stage.path().join("a.dat"), b"bad")?;
    assert!(apply(&approved, &control()).is_err());
    f.assert_empty();
    fs::write(stage.path().join("a.dat"), b"abc")?;
    fs::write(f.target.join("b.dat"), b"own")?;
    assert!(verify().is_err());
    assert_eq!(fs::read(f.target.join("b.dat"))?, b"own");
    fs::rename(&f.target, f.target.with_file_name("old"))?;
    fs::create_dir(&f.target)?;
    assert!(verify().is_err());
    f.assert_empty();
    Ok(())
}

#[test]
fn torrent_review_separates_local_edits_from_unavailable_repairs() -> Result<()> {
    let f = Fixture::new();
    let selected = selection(&["new.dat", "short.s3d", "changed.s3d", "absent.dat"]);
    let available = &selected.files[..3];
    fs::write(f.target.join("short.s3d"), b"a")?;
    fs::write(f.target.join("changed.s3d"), b"xyz")?;
    let plan = torrent::preview(&f.target, &f.donor, &selected, available, &control(), None)?;
    assert_eq!(plan.additions(), &selected.files[..1]);
    assert_eq!(plan.kept_modified(), ["short.s3d", "changed.s3d"]);
    assert_eq!(plan.unresolved().len(), 1);
    assert!(plan.unresolved()[0].starts_with("absent.dat:"));

    let opted_in = torrent::preview_with_replacements(
        &f.target,
        &f.donor,
        &selected,
        available,
        &control(),
        None,
    )?;
    assert!(opted_in.kept_modified().is_empty());
    assert_eq!(opted_in.replacements(), &available[1..]);
    assert_eq!(opted_in.unresolved(), plan.unresolved());
    Ok(())
}

#[test]
fn torrent_honors_only_installed_exceptions_and_cancellation() -> Result<()> {
    let f = Fixture::new();
    let selected = selection(&["a.dat"]);
    let config = f.donor.join("rules.json");
    let target = f.target.join("a.dat");
    fs::write(&target, b"own")?;
    let difference = Finding {
        path: "a.dat".into(),
        state: State::HashMismatch,
        actual: Some(crate::fingerprint(&target, &control())?),
    };
    Rules::load(&config, &f.target, &selected)?.set(&[&difference], true)?;
    let inspect = |control: &Control<'_>| {
        torrent::preview(
            &f.target,
            &f.donor,
            &selected,
            &selected.files,
            control,
            Some(&config),
        )
    };
    let kept = inspect(&control())?;
    assert!(kept.additions().is_empty() && kept.unresolved().is_empty());
    assert!(kept.kept_modified().is_empty());
    fs::remove_file(&target)?;
    let plan = inspect(&control())?;
    let stage = plan.create_stage()?;
    fs::write(stage.path().join("a.dat"), b"own")?;
    assert!(torrent::staged(&plan, stage.path(), &control()).is_err());
    let cancelled = Control {
        cancel: &AtomicBool::new(true),
        progress: &|_, _| panic!("cancelled"),
    };
    assert!(inspect(&cancelled).is_err());
    assert!(torrent::staged(&plan, stage.path(), &cancelled).is_err());
    f.assert_empty();
    Ok(())
}

fn replacements(f: &Fixture, paths: &[&str]) -> Result<Plan> {
    preview_with_replacements(&f.target, &f.donor, &selection(paths), &control(), None)
}

fn repair_folder(target: &Path) -> PathBuf {
    fs::read_dir(target)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".eq-launcher-repair-")
        })
        .unwrap()
}

#[test]
fn replacement_opt_in_verifies_and_retains_backups() -> Result<()> {
    let f = Fixture::new();
    let paths = ["missing.dat", "bad.s3d", "short.eqg"];
    for path in paths {
        fs::write(f.donor.join(path), b"abc")?;
    }
    fs::write(f.target.join(paths[1]), b"BAD")?;
    fs::write(f.target.join(paths[2]), b"a")?;
    let default = f.plan(&paths);
    assert_eq!(default.additions().len(), 1);
    assert!(default.replacements().is_empty());
    assert_eq!(default.unresolved().len(), 2);
    let plan = replacements(&f, &paths)?;
    assert_eq!((plan.bytes(), plan.backup_bytes()), (9, 4));
    assert_eq!(plan.replacements(), &selection(&paths).files[1..]);
    assert!(plan.budgets()[0].required > default.budgets()[0].required);
    assert_eq!(fs::read_dir(&f.target)?.count(), 2);
    assert_eq!(apply(&plan, &control())?, 3);
    assert!(pending(&f.target)?.is_empty());
    let archive = repair_folder(&f.target);
    assert_eq!(fs::read(archive.join("1.original"))?, b"BAD");
    assert_eq!(fs::read(archive.join("2.original"))?, b"a");
    assert!(archive.join("complete").is_file());
    assert!(replacements(&f, &paths)?.replacements().is_empty());
    for path in paths {
        assert_eq!(fs::read(f.target.join(path))?, b"abc");
        assert_eq!(fs::read(f.donor.join(path))?, b"abc");
    }
    fs::write(f.target.join(paths[1]), b"own")?;
    assert!(apply(&plan, &control()).is_err());
    assert_eq!(fs::read(f.target.join(paths[1]))?, b"own");
    Ok(())
}

#[test]
fn replacements_refuse_private_assets_customizations_and_exceptions() -> Result<()> {
    let f = Fixture::new();
    let paths = [
        "allowed.dat",
        "maps/custom.dat",
        "uifiles/custom/skin.dat",
        "settings.dat",
        "logs/messages.dat",
        "eqclient.ini",
        "eqhost.txt",
        "eqgame.exe",
        "skin.xml",
        "private.dat",
        "character.dat",
        "graphics/pack.s3d",
    ];
    for path in paths {
        for root in [&f.donor, &f.target] {
            fs::create_dir_all(root.join(path).parent().unwrap())?;
        }
        fs::write(f.donor.join(path), b"abc")?;
        fs::write(f.target.join(path), b"own")?;
    }
    let config = f._tmp.path().join("allowed.json");
    let selected = selection(&paths);
    let mut rules = Rules::load(&config, &f.target, &selected)?;
    let report = crate::scan::inspect(&f.target, &selected, &control())?;
    let finding = report
        .findings
        .iter()
        .find(|row| row.path == paths[0])
        .unwrap();
    rules.set(&[finding], true)?;
    let review =
        || preview_with_replacements(&f.target, &f.donor, &selected, &control(), Some(&config));
    assert!(review()?.replacements().is_empty());
    fs::write(&config, b"{")?;
    assert!(review().is_err());
    for path in paths {
        assert_eq!(fs::read(f.target.join(path))?, b"own");
    }
    Ok(())
}

#[test]
fn stale_replacements_and_donor_changes_never_clobber_edits() -> Result<()> {
    let f = Fixture::new();
    let file = f.target.join("zone.s3d");
    let donor = f.donor.join("zone.s3d");
    fs::write(&file, b"old")?;
    fs::write(&donor, b"abc")?;
    let plan = replacements(&f, &["zone.s3d"])?;
    fs::write(&file, b"own")?;
    assert!(apply(&plan, &control()).is_err());
    assert_eq!(fs::read(&file)?, b"own");
    fs::write(&file, b"old")?;
    fs::write(&donor, b"bad")?;
    assert!(apply(&plan, &control()).is_err());
    assert_eq!(fs::read(&file)?, b"old");
    fs::write(&donor, b"abc")?;
    fs::remove_file(&file)?;
    assert!(apply(&plan, &control()).is_err());
    assert!(!file.exists());
    Ok(())
}

#[test]
fn donor_disconnect_mid_plan_requires_fresh_review() -> Result<()> {
    let f = Fixture::new();
    let paths = ["first.dat", "second.dat"];
    for path in paths {
        fs::write(f.donor.join(path), b"abc")?;
    }
    fs::write(f.target.join(paths[1]), b"old")?;
    let plan = replacements(&f, &paths)?;
    let offline = f.donor.with_file_name("offline");
    let ctl = Control {
        cancel: &AtomicBool::new(false),
        progress: &|done, total| {
            assert_eq!((done, total), (1, 2));
            fs::rename(&f.donor, &offline).unwrap();
        },
    };
    assert!(apply(&plan, &ctl).is_err());
    assert_eq!(pending(&f.target)?, [paths[1]]);
    assert_eq!(fs::read(f.target.join(paths[1]))?, b"old");
    assert_eq!(fs::read(offline.join(paths[0]))?, b"abc");
    fs::rename(&offline, &f.donor)?;
    let retry = replacements(&f, &paths)?;
    assert!(retry.additions().is_empty());
    assert_eq!(apply(&retry, &control())?, 1);
    assert!(pending(&f.target)?.is_empty());
    Ok(())
}

#[test]
fn finishing_an_interrupted_repair_closes_its_journal() -> Result<()> {
    let f = Fixture::new();
    let paths = ["first.dat", "second.dat", "third.dat"];
    for path in paths {
        fs::write(f.donor.join(path), b"abc")?;
        fs::write(f.target.join(path), b"old")?;
    }
    let stop = AtomicBool::new(false);
    let ctl = Control {
        cancel: &stop,
        progress: &|done, _| stop.store(done == 1, Ordering::Relaxed),
    };
    assert!(apply(&replacements(&f, &paths)?, &ctl).is_err());
    assert_eq!(pending(&f.target)?, paths[1..]);

    // A repair of one more file leaves the interrupted one unfinished.
    apply(&replacements(&f, &paths[..2])?, &control())?;
    assert_eq!(pending(&f.target)?, paths[2..]);
    apply(&replacements(&f, &paths)?, &control())?;
    assert!(pending(&f.target)?.is_empty());

    // Later versions of its files are not the interrupted repair's business.
    let mut update = selection(&paths);
    update.files[1].sha256 = crate::trust::sha256(b"new");
    fs::write(f.donor.join(paths[1]), b"new")?;
    let plan = preview_with_replacements(&f.target, &f.donor, &update, &control(), None)?;
    assert_eq!(apply(&plan, &control())?, 1);
    assert!(pending(&f.target)?.is_empty());
    fs::write(f.target.join(paths[0]), b"own")?;
    assert!(pending(&f.target)?.is_empty());

    // All originals stay, in the folder of the run that replaced them.
    let originals = fs::read_dir(&f.target)?
        .flat_map(|item| fs::read_dir(item.unwrap().path()).into_iter().flatten())
        .filter(|item| item.as_ref().unwrap().path().extension() == Some("original".as_ref()))
        .count();
    assert_eq!(originals, 4);
    Ok(())
}

#[test]
fn an_update_closes_an_interrupted_repair_of_an_older_version() -> Result<()> {
    let f = Fixture::new();
    let paths = ["first.dat", "second.dat"];
    for path in paths {
        fs::write(f.donor.join(path), b"abc")?;
        fs::write(f.target.join(path), b"old")?;
    }
    let stop = AtomicBool::new(false);
    let ctl = Control {
        cancel: &stop,
        progress: &|_, _| stop.store(true, Ordering::Relaxed),
    };
    assert!(apply(&replacements(&f, &paths)?, &ctl).is_err());
    assert_eq!(pending(&f.target)?, [paths[1]]);
    let mut update = selection(&paths);
    update.files[1].sha256 = crate::trust::sha256(b"new");
    fs::write(f.donor.join(paths[1]), b"new")?;
    let plan = preview_with_replacements(&f.target, &f.donor, &update, &control(), None)?;
    assert_eq!(apply(&plan, &control())?, 1);
    assert!(pending(&f.target)?.is_empty());
    Ok(())
}

#[test]
fn abrupt_repair_interruption_reconciles_by_verified_bytes() -> Result<()> {
    if std::env::var_os("EQ_TEST_DONOR_CRASH").is_some() {
        let root = std::env::current_dir()?;
        let plan = preview_with_replacements(
            &root.join("target folder"),
            &root.join("source folder"),
            &selection(&["zone.s3d"]),
            &control(),
            None,
        )?;
        apply(&plan, &control())?;
        panic!("Expected a hard exit");
    }
    for phase in ["journal", "staged", "backup", "published"] {
        let f = Fixture::new();
        let file = f.target.join("zone.s3d");
        fs::write(&file, b"old")?;
        fs::write(f.donor.join("zone.s3d"), b"abc")?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "repair::tests::abrupt_repair_interruption_reconciles_by_verified_bytes",
            ])
            .env("EQ_TEST_DONOR_CRASH", phase)
            .current_dir(f._tmp.path())
            .output()?
            .status;
        assert_eq!(status.code(), Some(73), "{phase}");
        let archive = repair_folder(&f.target);
        assert!(archive.join("journal.json").is_file());
        if matches!(phase, "backup" | "published") {
            assert_eq!(fs::read(archive.join("0.original"))?, b"old");
        }
        if phase == "published" {
            assert_eq!(fs::read(&file)?, b"abc");
            assert!(pending(&f.target)?.is_empty());
        } else {
            assert_eq!(fs::read(&file)?, b"old");
            assert_eq!(pending(&f.target)?, ["zone.s3d"]);
            let retry = replacements(&f, &["zone.s3d"])?;
            assert_eq!(apply(&retry, &control())?, 1);
            assert!(pending(&f.target)?.is_empty());
        }
        assert_eq!(fs::read(file)?, b"abc");
    }
    Ok(())
}

#[test]
fn forged_journal_is_never_an_instruction() -> Result<()> {
    let f = Fixture::new();
    let folder = f.target.join(".eq-launcher-repair-test");
    fs::create_dir(&folder)?;
    let journal = serde_json::json!({"version":1,"files":selection(&["../outside.dat"]).files,"originals":{}});
    fs::write(folder.join("journal.json"), serde_json::to_vec(&journal)?)?;
    assert!(pending(&f.target).is_err());
    assert!(!f._tmp.path().join("outside.dat").exists());
    assert!(folder.join("journal.json").is_file());
    Ok(())
}

fn write_profile(f: &Fixture, p99: bool) -> Result<()> {
    use crate::titanium::{
        INVENTORY,
        profile::{self, Profile},
    };
    use serde_json::json;
    let mut files = selection(&["eqgame.exe", "other.s3d", "zone.s3d"]).files;
    for file in &mut files {
        file.component = "titanium".into();
    }
    let mut doc = json!({
        "schema":2,"revision":"titanium-cds-1","generation":"titanium",
        "profiles":[{"id":"titanium","server":"eqemu","executable":"original","components":["titanium"]}],
        "components":[{"id":"titanium","type":"content"}]
    });
    let expected = if p99 {
        let sample = f.donor.join("sample");
        fs::write(&sample, b"p99")?;
        files[2].sha256 = hash_file(&sample, &control())?;
        files.extend(selection(&["DSETUP.DLL", "spells_us.txt"]).files);
        for file in &mut files[2..] {
            file.component = "p99-v62".into();
        }
        doc["revision"] = json!("titanium-p99-v62");
        doc["profiles"][0]["server"] = json!("p99");
        doc["profiles"][0]["components"] = json!(["titanium", "p99-v62"]);
        doc["components"] = json!([{"id":"titanium","type":"content"},{"id":"p99-v62","type":"server_layer","server":"p99","version":62,"ui_files":[]}]);
        Profile::Project1999(62)
    } else {
        Profile::Stock
    };
    doc["files"] = json!(
        files
            .iter()
            .map(crate::manifest::v2::File::from)
            .collect::<Vec<_>>()
    );
    let bytes = serde_json::to_vec(&doc)?;
    assert_eq!(profile::inspect(&bytes)?, expected);
    fs::write(f.target.join(INVENTORY), bytes)?;
    Ok(())
}

fn damaged_stock_preview(f: &Fixture, paths: &[&str]) -> Result<torrent::Plan> {
    let mut selected = selection(paths);
    selected.generation = "titanium".into();
    torrent::preview_current(
        &f.target,
        &f._tmp.path().join("staging"),
        &selected,
        &selected.files,
        &control(),
        None,
        torrent::UpdateOptions {
            signed: None,
            previous: &[],
            include_damaged: true,
        },
    )
}

#[test]
fn p99_wins_scans_switches_restores_and_stale_graphics_approvals() -> Result<()> {
    let f = Fixture::new();
    let zone = f.target.join("zone.s3d");
    let mut stock = selection(&["zone.s3d"]);
    stock.generation = "titanium".into();
    let original = stock.files[0].clone();
    let mut variant = original.clone();
    variant.component = "bright".into();
    fs::write(f.donor.join("zone.s3d"), b"new")?;
    variant.sha256 = hash_file(&f.donor.join("zone.s3d"), &control())?;
    let mut switch = crate::manifest::TextureChange {
        original: original.clone(),
        desired: variant.clone(),
        variants: vec![variant],
    };
    write_profile(&f, false)?;
    fs::write(&zone, b"abc")?;
    let preview = |file| graphics::preview(&f.target, Some(&f.donor), &[file], &control());
    let old = preview(switch.clone())?;
    assert_eq!(old.changes().len(), 1);
    write_profile(&f, true)?;
    assert!(graphics::apply(&old, &control()).is_err());
    assert_eq!(fs::read(&zone)?, b"abc");
    fs::write(&zone, b"p99")?;
    let report = crate::scan::inspect(&f.target, &stock, &control())?;
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.path == "zone.s3d" && f.state == crate::State::Verified)
    );
    assert!(
        damaged_stock_preview(&f, &["zone.s3d"])?
            .unresolved()
            .is_empty()
    );
    assert!(preview(switch.clone())?.changes().is_empty());
    switch.desired = original;
    assert!(preview(switch)?.changes().is_empty());
    assert_eq!(fs::read(zone)?, b"p99");
    Ok(())
}

#[test]
fn identified_graphics_variant_is_preserved_even_before_first_backup() -> Result<()> {
    let f = Fixture::new();
    let zone = f.target.join("zone.s3d");
    fs::write(&zone, b"new")?;
    let selected = selection(&["zone.s3d"]);
    let mut available = selected.files.clone();
    available.push(Entry {
        kind: Kind::Skin,
        path: "graphics/packs/bright/zone.s3d".into(),
        component: "bright".into(),
        size: 3,
        sha256: hash_file(&zone, &control())?,
    });
    let plan = torrent::preview_with_replacements(
        &f.target,
        &f._tmp.path().join("temp"),
        &selected,
        &available,
        &control(),
        None,
    )?;
    assert!(plan.additions().is_empty() && plan.replacements().is_empty());
    Ok(())
}

#[test]
fn repair_preserves_active_titanium_graphics_with_cached_original() -> Result<()> {
    let f = Fixture::new();
    let saved = f.target.join(".eq-launcher-graphics/original");
    fs::create_dir_all(&saved)?;
    fs::write(saved.join("zone.s3d"), b"abc")?;
    fs::write(f.target.join("zone.s3d"), b"new")?;
    let plan = damaged_stock_preview(&f, &["zone.s3d"])?;
    assert!(plan.additions().is_empty() && plan.replacements().is_empty());
    Ok(())
}

fn signed_inventory(files: &[Entry]) -> Result<HashSet<String>> {
    let catalog = serde_json::to_vec(&serde_json::json!({"schema": 1, "layers": [{
        "id":"base", "version":"1", "torrent":"base.torrent",
        "infohash":"1".repeat(40), "sha256":SHA_ABC, "files":files
    }]}))?;
    let catalog = torrent::catalog::parse(&catalog)?;
    let mut changed = files.to_vec();
    changed[0].size += 1;
    assert!(torrent::signed_replacements(&catalog, &changed).is_err());
    torrent::signed_replacements(&catalog, files)
}

#[test]
fn root_text_replacement_requires_review_and_the_exact_signed_entry() -> Result<()> {
    let f = Fixture::new();
    let name = "new_game_data.txt";
    let selected = selection(&[name]);
    let signed = signed_inventory(&selected.files)?;
    let target = f.target.join(name);
    fs::write(&target, b"old")?;
    fs::write(f.donor.join(name), b"abc")?;
    assert!(!replaceable(&selected.files[0]));
    let review = |choice: &Selection, damaged, signed_paths| {
        torrent::preview_impl(
            &f.target,
            &f._tmp.path().join("staging"),
            choice,
            torrent::Sources::torrent_only(&selected.files),
            &control(),
            None,
            Replacements {
                damaged,
                signed_paths,
                ..Replacements::default()
            },
        )
    };
    assert!(review(&selected, true, None)?.additions().is_empty());
    assert!(
        review(&selected, false, Some(&signed))?
            .additions()
            .is_empty()
    );
    let mut edited = selected.clone();
    edited.files[0].sha256 = "0".repeat(64);
    assert!(review(&edited, true, Some(&signed))?.additions().is_empty());
    let plan = review(&selected, true, Some(&signed))?;
    assert_eq!(plan.replacements(), selected.files);
    let stage = plan.create_stage()?;
    fs::write(stage.path().join(name), b"bad")?;
    assert!(torrent::staged(&plan, stage.path(), &control()).is_err());
    assert_eq!(fs::read(&target)?, b"old");
    fs::write(stage.path().join(name), b"abc")?;
    let approved = torrent::staged(&plan, stage.path(), &control())?;
    assert_eq!(apply(&approved, &control())?, 1);
    assert_eq!(fs::read(target)?, b"abc");
    assert_eq!(
        fs::read(repair_folder(&f.target).join("0.original"))?,
        b"old"
    );
    Ok(())
}

#[test]
fn signed_graphics_repair_requires_opt_in_and_respects_exact_allow() -> Result<()> {
    let f = Fixture::new();
    let config = f._tmp.path().join("allow.json");
    let staging = f._tmp.path().join("staging");
    let pack = "graphics/packs/bright/zone.s3d";
    let paths = [pack, "maps/a.txt", "uifiles/custom/skin.dds"];
    let mut selected = selection(&paths);
    selected.files[0].kind = Kind::Skin;
    selected.files[0].component = "bright".into();
    selected.files[2].kind = Kind::Skin;
    for path in paths {
        for root in [&f.target, &f.donor] {
            fs::create_dir_all(root.join(path).parent().unwrap())?;
        }
        fs::write(f.target.join(path), b"own")?;
        fs::write(f.donor.join(path), b"abc")?;
    }
    let graphics = signed_inventory(&selected.files)?;
    let review = |selection: &Selection, damaged| {
        torrent::preview_impl(
            &f.target,
            &staging,
            selection,
            torrent::Sources::torrent_only(&selected.files),
            &control(),
            Some(&config),
            Replacements {
                damaged,
                signed_paths: Some(&graphics),
                ..Replacements::default()
            },
        )
    };
    let unsigned = torrent::preview_current(
        &f.target,
        &staging,
        &selected,
        &selected.files,
        &control(),
        Some(&config),
        torrent::UpdateOptions {
            signed: None,
            previous: &[],
            include_damaged: true,
        },
    )?;
    assert!(unsigned.additions().is_empty());
    assert!(
        preview_with_replacements(&f.target, &f.donor, &selected, &control(), None)?
            .replacements()
            .is_empty()
    );
    assert!(review(&selected, false)?.additions().is_empty());
    let mut wrong = selected.clone();
    wrong.files[0].size += 1;
    assert!(review(&wrong, true)?.additions().is_empty());
    let scan = crate::scan::inspect(&f.target, &selected, &control())?;
    let finding = scan.findings.iter().find(|e| e.path == pack).unwrap();
    assert_eq!(finding.state, State::Customized);
    Rules::load(&config, &f.target, &selected)?.set(&[finding], true)?;
    assert!(review(&selected, true)?.additions().is_empty());

    let path = f.target.join(pack);
    fs::write(&path, b"new")?;
    let plan = review(&selected, true)?;
    assert_eq!(plan.replacements(), &selected.files[..1]);
    assert_eq!(plan.backup_bytes(), 3);
    assert_eq!(fs::read(&path)?, b"new");
    let stage = plan.create_stage()?;
    fs::create_dir_all(stage.path().join(pack).parent().unwrap())?;
    fs::write(stage.path().join(pack), b"abc")?;
    fs::write(&path, b"own")?;
    assert!(torrent::staged(&plan, stage.path(), &control()).is_err());
    fs::write(&path, b"new")?;
    let approved = torrent::staged(&plan, stage.path(), &control())?;
    assert_eq!(apply(&approved, &control())?, 1);
    assert_eq!(fs::read(&path)?, b"abc");
    assert_eq!(
        fs::read(repair_folder(&f.target).join("0.original"))?,
        b"new"
    );
    for path in &paths[1..] {
        assert_eq!(fs::read(f.target.join(path))?, b"own");
    }
    Ok(())
}

#[test]
fn signed_graphics_repair_preserves_active_variants_and_cached_stock() -> Result<()> {
    let f = Fixture::new();
    let zone = f.target.join("zone.s3d");
    let saved = f.target.join(".eq-launcher-graphics/original/zone.s3d");
    fs::create_dir_all(saved.parent().unwrap())?;
    fs::write(&saved, b"abc")?;
    fs::write(&zone, b"mod")?;
    let selected = selection(&["zone.s3d"]);
    let mut available = vec![Entry {
        kind: Kind::Skin,
        path: "graphics/packs/bright/zone.s3d".into(),
        component: "bright".into(),
        size: 3,
        sha256: hash_file(&zone, &control())?,
    }];
    available.extend(selected.files.clone());
    let graphics = signed_inventory(&available)?;
    fs::write(&zone, b"old")?;
    let old_sha = hash_file(&zone, &control())?;
    let history = HashSet::from([(available[0].path.as_str(), 3, old_sha.as_str())]);
    let review = || {
        torrent::preview_impl(
            &f.target,
            &f._tmp.path().join("staging"),
            &selected,
            torrent::Sources::torrent_only(&available),
            &control(),
            None,
            Replacements {
                damaged: true,
                signed_paths: Some(&graphics),
                packs: Some(&history),
            },
        )
    };
    assert!(review()?.additions().is_empty());
    fs::write(&zone, b"mod")?;
    assert!(review()?.additions().is_empty());
    let mut patched = selected.clone();
    patched.files[0].component = "p99-v73".into();
    patched.server_component = Some("p99-v73".into());
    let mut catalog = available.clone();
    catalog[1] = patched.files[0].clone();
    let server_review = torrent::preview_impl(
        &f.target,
        &f._tmp.path().join("staging"),
        &patched,
        torrent::Sources::torrent_only(&catalog),
        &control(),
        None,
        Replacements {
            damaged: true,
            signed_paths: Some(&signed_inventory(&catalog)?),
            packs: Some(&history),
        },
    )?;
    assert_eq!(server_review.replacements(), patched.files);
    assert_eq!(fs::read(&zone)?, b"mod");
    fs::write(&zone, b"damaged")?;
    assert!(
        damaged_stock_preview(&f, &["zone.s3d"])?
            .additions()
            .is_empty()
    );
    let plan = review()?;
    assert_eq!(plan.replacements(), selected.files);
    assert_eq!(fs::read(&zone)?, b"damaged");
    let stage = plan.create_stage()?;
    fs::write(stage.path().join("zone.s3d"), b"abc")?;
    let approved = torrent::staged(&plan, stage.path(), &control())?;
    assert_eq!(apply(&approved, &control())?, 1);
    assert_eq!(fs::read(&zone)?, b"abc");
    assert_eq!(fs::read(&saved)?, b"abc");
    assert_eq!(
        fs::read(repair_folder(&f.target).join("0.original"))?,
        b"damaged"
    );
    Ok(())
}

#[test]
fn p99_disabled_stock_is_never_required_or_restored() -> Result<()> {
    let f = Fixture::new();
    let paths = [
        "ARENA.eqg",
        "arena_environmentemitters.txt",
        "lavastorm.eqg",
        "nektulos.eqg",
        "nektulos_environmentemitters.txt",
        "dynamic_Zone.eqg",
    ];
    for path in paths {
        fs::write(f.donor.join(path), b"abc")?;
    }
    write_profile(&f, false)?;
    let before = damaged_stock_preview(&f, &paths)?;
    assert_eq!(before.additions().len(), paths.len());
    let donor = f.plan(&paths);
    assert_eq!(donor.additions().len(), paths.len());

    write_profile(&f, true)?;
    let receipt = f.target.join(crate::titanium::INVENTORY);
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&receipt)?)?;
    for path in paths {
        let mut backup = doc["files"][0].clone();
        backup["path"] = format!("Titanium.stock/{}.original", path.to_ascii_lowercase()).into();
        doc["files"].as_array_mut().unwrap().push(backup);
    }
    fs::write(&receipt, serde_json::to_vec(&doc)?)?;
    assert!(before.recheck().is_err());
    assert!(apply(&donor, &control()).is_err());
    assert!(f.plan(&paths).additions().is_empty());
    for path in paths {
        assert!(!f.target.join(path).exists());
    }
    let mut selected = selection(&paths);
    selected.generation = "titanium".into();
    let path = f.target.join(paths[0]);
    fs::write(&path, b"edited")?;
    let (report, effective) = crate::scan::inspect_for_review(&f.target, selected, &control())?;
    assert!(effective.files.is_empty());
    assert!(
        !report
            .findings
            .iter()
            .any(|x| x.state == crate::State::Missing)
    );
    assert!(
        report
            .findings
            .iter()
            .any(|x| x.path == paths[0] && x.state == crate::State::Excluded)
    );
    let plan = damaged_stock_preview(&f, &paths)?;
    assert!(plan.additions().is_empty() && plan.replacements().is_empty());
    assert_eq!(fs::read(path)?, b"edited");
    Ok(())
}

#[test]
fn p99_scan_expectations_use_the_same_case_and_digest_as_findings() -> Result<()> {
    let f = Fixture::new();
    write_profile(&f, true)?;
    fs::write(f.target.join("zone.s3d"), b"abc")?;
    let mut selected = selection(&["ZONE.S3D"]);
    selected.generation = "titanium".into();
    let (report, effective) = crate::scan::inspect_for_review(&f.target, selected, &control())?;
    let entry = &effective.files[0];
    assert_eq!(entry.component, "p99-v62");
    assert_eq!(entry.path, "zone.s3d");
    assert_eq!(
        entry.sha256,
        hash_file(&f.donor.join("sample"), &control())?
    );
    let finding = report
        .findings
        .iter()
        .find(|x| x.path == entry.path)
        .unwrap();
    assert_eq!(finding.state, crate::State::HashMismatch);
    assert_eq!(finding.actual.as_ref().unwrap().sha256, SHA_ABC);
    Ok(())
}

#[test]
fn p99_owned_zone_is_excluded_from_stock_repairs_even_when_missing() -> Result<()> {
    let f = Fixture::new();
    write_profile(&f, true)?;
    let zone = f.target.join("zone.s3d");
    for present in [false, true] {
        if present {
            fs::write(&zone, b"p99")?;
        }
        let plan = damaged_stock_preview(&f, &["other.s3d", "zone.s3d"])?;
        assert_eq!(plan.additions(), selection(&["other.s3d"]).files);
        assert!(plan.replacements().is_empty());
        assert_eq!(fs::read(&zone).ok(), present.then(|| b"p99".to_vec()));
    }
    Ok(())
}

#[test]
fn p99_ownership_change_invalidates_stock_repair_before_staging_and_apply() -> Result<()> {
    let f = Fixture::new();
    write_profile(&f, false)?;
    let plan = damaged_stock_preview(&f, &["zone.s3d"])?;
    assert_eq!(plan.additions(), selection(&["zone.s3d"]).files);
    let stage = plan.create_stage()?;
    fs::write(stage.path().join("zone.s3d"), b"abc")?;
    let verified = torrent::staged(&plan, stage.path(), &control())?;
    // The missing destination and donor are unchanged. Only ownership changed.
    write_profile(&f, true)?;
    assert!(torrent::staged(&plan, stage.path(), &control()).is_err());
    assert!(apply(&verified, &control()).is_err());
    assert!(!f.target.join("zone.s3d").exists());
    Ok(())
}

#[test]
fn review_reuses_verified_files_only_for_the_same_folder_and_expectations() -> Result<()> {
    let f = Fixture::new();
    let selected = selection(&["zone.s3d", "missing.s3d", "edit.s3d"]);
    let zone = f.target.join("zone.s3d");
    fs::write(&zone, b"abc")?;
    fs::write(f.target.join("edit.s3d"), b"old")?;
    let report = crate::scan::inspect(&f.target, &selected, &control())?;
    let verified = torrent::VerifiedFiles::from_scan(&f.target, &selected, &report)?;
    let preview = |root: &Path, selection: &Selection| {
        torrent::preview_combined(
            root,
            &f._tmp.path().join("stage"),
            selection,
            torrent::Sources {
                torrents: &selection.files,
                publisher: &[],
                verified: Some(&verified),
            },
            &control(),
            None,
            torrent::UpdateOptions {
                signed: None,
                previous: &[],
                include_damaged: true,
            },
        )
    };
    // A same-size edit after the scan stays out of the reviewed writes.
    // A file previously damaged but now restored is checked again.
    fs::write(&zone, b"new")?;
    fs::write(f.target.join("edit.s3d"), b"abc")?;
    let plan = preview(&f.target, &selected)?;
    assert_eq!(plan.additions(), &selected.files[1..2]);
    assert!(plan.replacements().is_empty());
    fs::write(f.donor.join("zone.s3d"), b"new")?;
    assert_eq!(
        preview(&f.donor, &selected)?.replacements(),
        &selected.files[..1]
    );
    let mut changed = selected.clone();
    changed.files[0].sha256 = "d".repeat(64);
    assert_eq!(
        preview(&f.target, &changed)?.replacements(),
        &changed.files[..1]
    );
    let mut revised = selected.clone();
    revised.revision.push('2');
    assert_eq!(
        preview(&f.target, &revised)?.replacements(),
        &selected.files[..1]
    );
    fs::write(&zone, b"different size")?;
    assert_eq!(
        preview(&f.target, &selected)?.replacements(),
        &selected.files[..1]
    );
    fs::remove_file(&zone)?;
    assert_eq!(
        preview(&f.target, &selected)?.additions(),
        &selected.files[..2]
    );
    Ok(())
}

#[test]
fn combined_sources_only_extend_missing_named_packs_and_stage_once() -> Result<()> {
    let f = Fixture::new();
    let selected = selection(&[
        "base.s3d",
        "maps/packs/classic/both.txt",
        "maps/packs/classic/publisher.txt",
        "maps/packs/classic/changed.txt",
        "maps/packs/classic/wrong.txt",
        "other.s3d",
    ]);
    let changed = &selected.files[3];
    let local = f.target.join(&changed.path);
    fs::create_dir_all(local.parent().unwrap())?;
    fs::write(&local, b"old")?;
    let mut old = changed.clone();
    old.sha256 = hash_file(&local, &control())?;
    let mut publisher = selected.files[1..].to_vec();
    publisher[3].component = "different".into();
    let plan = torrent::preview_combined(
        &f.target,
        &f._tmp.path().join("stage"),
        &selected,
        torrent::Sources {
            torrents: &selected.files[..2],
            publisher: &publisher,
            verified: None,
        },
        &control(),
        None,
        torrent::UpdateOptions {
            signed: None,
            previous: &[old],
            include_damaged: true,
        },
    )?;
    assert_eq!(plan.additions(), &selected.files[..3]);
    assert!(plan.replacements().is_empty());
    assert!(!plan.has_match("classic"));
    assert_eq!(plan.bytes(), 9);
    assert_eq!(plan.unresolved().len(), 3);
    let stage = plan.create_stage()?;
    for file in plan.additions() {
        let path = stage.path().join(&file.path);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, b"abc")?;
    }
    let verified = torrent::staged(&plan, stage.path(), &control())?;
    assert_eq!(apply(&verified, &control())?, 3);
    assert_eq!(fs::read(local)?, b"old");
    let next = torrent::preview(
        &f.target,
        &f._tmp.path().join("stage"),
        &selected,
        &selected.files,
        &control(),
        None,
    )?;
    assert!(next.has_match("classic"));
    assert!(!next.has_match("different"));
    Ok(())
}

#[test]
fn torrent_updates_recognized_pack_files_only_after_review() -> Result<()> {
    let f = Fixture::new();
    let scratch = f._tmp.path().join("staging");
    let selected = selection(&["maps/a.txt", "maps/b.txt"]);
    fs::create_dir(f.target.join("maps"))?;
    let original = f.target.join("maps/a.txt");
    fs::write(&original, b"previous")?;
    fs::write(f.target.join("maps/b.txt"), b"personal")?;
    let previous = crate::fingerprint(&original, &control())?;
    let mut old = selected.files.clone();
    for file in &mut old {
        file.size = previous.size;
        file.sha256.clone_from(&previous.sha256);
    }
    // Later signed versions of the same path must not mask the installed
    // version, authorize a different path, or expand an approved plan.
    for bytes in [b"personal", b"re-edits"] {
        let file = f._tmp.path().join("version");
        fs::write(&file, bytes)?;
        let mut later = old[0].clone();
        later.sha256 = crate::fingerprint(&file, &control())?.sha256;
        old.push(later);
    }
    let plan = torrent::preview_current(
        &f.target,
        &scratch,
        &selected,
        &selected.files,
        &control(),
        None,
        torrent::UpdateOptions {
            signed: None,
            previous: &old,
            include_damaged: false,
        },
    )?;
    assert_eq!(plan.replacements(), &selected.files[..1]);
    assert_eq!(plan.kept_modified(), ["maps/b.txt"]);
    assert!(plan.unresolved().is_empty());
    assert_eq!(fs::read(&original)?, b"previous");
    let stage = plan.create_stage()?;
    fs::create_dir(stage.path().join("maps"))?;
    fs::write(stage.path().join("maps/a.txt"), b"abc")?;
    fs::write(&original, b"re-edits")?;
    assert!(torrent::staged(&plan, stage.path(), &control()).is_err());
    fs::write(&original, b"previous")?;
    let verified = torrent::staged(&plan, stage.path(), &control())?;
    assert_eq!(apply(&verified, &control())?, 1);
    assert_eq!(fs::read(original)?, b"abc");
    assert_eq!(fs::read(f.target.join("maps/b.txt"))?, b"personal");
    assert_eq!(
        fs::read(repair_folder(&f.target).join("0.original"))?,
        b"previous"
    );
    Ok(())
}

#[test]
fn zone_descriptors_need_explicit_replacement_and_keep_the_original() -> Result<()> {
    let f = Fixture::new();
    let paths = [
        "umbral_chr.txt",
        "bazaar_assets.txt",
        "bazaar_EnvironmentEmitters.txt",
    ];
    let mut selected = selection(&paths);
    selected.generation = "titanium".into();
    for path in paths {
        fs::write(f.target.join(path), b"old")?;
    }
    for file in selection(&[
        "notes.txt",
        "eqhost.txt",
        "user_assets.txt",
        "maps/umbral_chr.txt",
        "nested/test_chr.txt",
    ])
    .files
    {
        assert!(!replaceable(&file), "{}", file.path);
    }
    let ordinary = torrent::preview(
        &f.target,
        &f._tmp.path().join("staging"),
        &selected,
        &selected.files,
        &control(),
        None,
    )?;
    assert!(ordinary.replacements().is_empty() && ordinary.additions().is_empty());
    let preview = damaged_stock_preview(&f, &paths)?;
    assert_eq!(preview.replacements().len(), paths.len());
    let stage = preview.create_stage()?;
    for path in paths {
        assert_eq!(fs::read(f.target.join(path))?, b"old");
        fs::write(stage.path().join(path), b"abc")?;
    }
    let verified = torrent::staged(&preview, stage.path(), &control())?;
    assert_eq!(apply(&verified, &control())?, paths.len());
    for (i, path) in paths.iter().enumerate() {
        assert_eq!(fs::read(f.target.join(path))?, b"abc");
        assert_eq!(
            fs::read(repair_folder(&f.target).join(format!("{i}.original")))?,
            b"old"
        );
    }
    assert!(damaged_stock_preview(&f, &paths)?.replacements().is_empty());
    Ok(())
}

#[test]
fn torrent_replacement_requires_matching_original_review_and_verified_stage() -> Result<()> {
    let f = Fixture::new();
    let scratch = f._tmp.path().join("staging");
    let selected = selection(&["damaged.s3d", "missing.dat", "maps/custom.dat"]);
    let target = f.target.join("damaged.s3d");
    fs::write(&target, b"old")?;
    fs::create_dir(f.target.join("maps"))?;
    fs::write(f.target.join("maps/custom.dat"), b"map")?;
    let ordinary = torrent::preview(
        &f.target,
        &scratch,
        &selected,
        &selected.files,
        &control(),
        None,
    )?;
    assert_eq!(ordinary.additions(), &selected.files[1..2]);
    assert!(ordinary.replacements().is_empty());
    let plan = torrent::preview_with_replacements(
        &f.target,
        &scratch,
        &selected,
        &selected.files,
        &control(),
        None,
    )?;
    assert_eq!(plan.additions(), &selected.files[..2]);
    assert_eq!(plan.replacements(), &selected.files[..1]);
    assert_eq!((plan.bytes(), plan.backup_bytes()), (6, 3));
    assert!(!scratch.exists());
    assert!(plan.budgets()[0].required > ordinary.budgets()[0].required);
    let stage = plan.create_stage()?;
    fs::write(stage.path().join("damaged.s3d"), b"bad")?;
    fs::write(stage.path().join("missing.dat"), b"abc")?;
    assert!(torrent::staged(&plan, stage.path(), &control()).is_err());
    fs::write(stage.path().join("damaged.s3d"), b"abc")?;
    fs::write(&target, b"own")?;
    assert!(torrent::staged(&plan, stage.path(), &control()).is_err());
    assert_eq!(fs::read(&target)?, b"own");
    fs::write(&target, b"old")?;
    let verified = torrent::staged(&plan, stage.path(), &control())?;
    assert_eq!(verified.additions(), &selected.files[1..2]);
    assert_eq!(verified.replacements(), &selected.files[..1]);
    assert_eq!(apply(&verified, &control())?, 2);
    assert_eq!(fs::read(target)?, b"abc");
    assert_eq!(fs::read(f.target.join("maps/custom.dat"))?, b"map");
    assert_eq!(
        fs::read(repair_folder(&f.target).join("1.original"))?,
        b"old"
    );
    Ok(())
}
