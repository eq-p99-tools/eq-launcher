use super::*;
use std::sync::atomic::AtomicBool;

fn control() -> Control<'static> {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &CANCEL,
        progress: &|_, _| {},
    }
}

#[test]
fn preflight_counts_the_zip_only_until_the_verified_images_exist() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().canonicalize()?;
    let all = allocation_plan(&dir, Remaining::All);
    assert_eq!(all.zip[0].bytes, ZIP_SIZE);
    assert!(all.remove_zip_after_verification);
    assert_eq!(all.isos.iter().map(|s| s.bytes).sum::<u64>(), 3_640_053_760);
    assert_eq!(
        all.cabinets.iter().map(|s| s.bytes).sum::<u64>(),
        3_558_121_323
    );
    let unpack = allocation_plan(&dir, Remaining::UnpackOnly);
    assert_eq!(unpack.isos.len(), 5);
    assert!(unpack.zip.is_empty() && unpack.cabinets.is_empty() && unpack.additions.is_empty());
    let later = allocation_plan(&dir, Remaining::Cabinets);
    assert!(later.zip.is_empty() && later.isos.is_empty());
    assert_eq!(later.cabinets.len(), 7);
    assert_eq!(later.additions[0].bytes, GAME_BYTES);
    let game = allocation_plan(&dir, Remaining::Payload);
    assert!(game.cabinets.is_empty() && game.zip.is_empty() && game.isos.is_empty());
    assert_eq!(game.additions[0].bytes, GAME_BYTES);
    assert!(fs::read_dir(&dir)?.next().is_none());
    Ok(())
}

#[test]
fn cd_install_rechecks_remaining_space_after_the_prompt_before_reading() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let drive = tmp.path().join("cd");
    let dest = tmp.path().join("new");
    assert!(preview(&dest, Source::Cds(drive.clone())).is_err());
    fs::create_dir(&drive)?;
    let plan = space::with_available(&[u64::MAX], || preview(&dest, Source::Cds(drive.clone())))?;
    assert!((GAME_BYTES..4 * 1024 * 1024 * 1024).contains(&plan.budget().required));
    space::with_available(&[space::MARGIN + 128 * 1024 * 1024], || {
        plan.disc_budget(tmp.path(), GAME_BYTES)
    })?;
    let mut prompted = false;
    let result = space::with_available(&[u64::MAX, 0], || {
        install_with_discs(
            plan,
            &control(),
            &|_| panic!("read with no free space"),
            &mut |disc, reason| {
                assert_eq!((disc, reason), (1, None));
                prompted = true;
                Ok(drive.clone())
            },
        )
    });
    assert!(prompted);
    assert!(format!("{:#}", result.unwrap_err()).contains("shortfall"));
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(tmp.path())?.count(), 1);
    Ok(())
}

#[test]
fn archive_retry_and_failed_zip_cleanup_require_fresh_space() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dest = tmp.path().join("new");
    let plan = space::with_available(&[u64::MAX], || preview(&dest, Source::Archive))?;
    space::with_available(&[u64::MAX, 0], || {
        plan.archive_budget(0).unwrap();
        let error = plan.archive_budget(8192).unwrap_err();
        assert!(error.to_string().contains("shortfall"));
    });
    let locked = tmp.path().join("locked.zip");
    fs::create_dir(&locked)?;
    space::with_available(&[0], || {
        let error = plan.release_zip(&locked).unwrap_err();
        assert!(format!("{error:#}").contains("shortfall"));
    });
    space::with_available(&[u64::MAX], || plan.release_zip(&locked))?;
    assert!(locked.is_dir() && !dest.exists());
    Ok(())
}

#[test]
fn even_a_racing_empty_directory_must_survive_publication() -> Result<()> {
    publication_replaces_nothing(publish_new)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn nothing_is_replaced_without_rename_flags_either() -> Result<()> {
    publication_replaces_nothing(publish_over_own)
}

fn publication_replaces_nothing(publish: fn(&Path, &Path) -> Result<()>) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let payload = root.join("staged");
    fs::create_dir(&payload)?;
    fs::write(payload.join("asset.dat"), b"synthetic")?;
    for name in ["empty", "populated", "file"] {
        let dst = root.join(name);
        if name == "file" {
            fs::write(&dst, b"keep")?;
        } else {
            fs::create_dir(&dst)?;
            if name == "populated" {
                fs::write(dst.join("notes"), b"keep")?;
            }
        }
        let original = Handle::from_path(&dst)?;
        assert!(publish(&payload, &dst).is_err());
        assert_eq!(original, Handle::from_path(&dst)?);
        assert!(!dst.join("asset.dat").exists());
        assert_eq!(fs::read(payload.join("asset.dat"))?, b"synthetic");
    }
    let dst = root.join("new");
    publish(&payload, &dst)?;
    assert_eq!(fs::read(dst.join("asset.dat"))?, b"synthetic");
    Ok(())
}

#[test]
fn cancelling_and_changing_destinations_prevent_publication() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let parent = tmp.path().canonicalize()?;
    let dest = parent.join("new");
    let plan = match preview(&dest, Source::Archive) {
        Ok(p) => p,
        Err(e) if e.to_string().contains("Insufficient disk space") => return Ok(()),
        Err(e) => return Err(e),
    };
    let staging = parent.join("payload");
    fs::create_dir(&staging)?;
    let stop = AtomicBool::new(true);
    let cancelled = Control {
        cancel: &stop,
        progress: &|_, _| panic!(),
    };
    assert!(publish(&plan, &staging, &cancelled).is_err());
    assert!(!dest.exists());
    fs::create_dir(&dest)?;
    assert!(publish(&plan, &staging, &control()).is_err());
    assert!(staging.is_dir());
    assert!(install(plan, &cancelled, &|_| panic!()).is_err());
    assert_eq!(fs::read_dir(&parent)?.count(), 2);
    Ok(())
}

#[test]
fn captured_input_is_bounded_and_never_replaces_existing_data() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let src = tmp.path().join("source");
    let dst = tmp.path().join("copy");
    fs::write(&src, b"changed")?;
    assert!(copy_input(&src, &dst, 2, &control()).is_err());
    assert!(!dst.exists());
    fs::write(&dst, b"keep")?;
    assert!(copy_input(&src, &dst, 7, &control()).is_err());
    assert_eq!(fs::read(dst)?, b"keep");
    assert_eq!(fs::read(src)?, b"changed");
    Ok(())
}

#[test]
fn staged_installation_needs_exact_content_before_saving_inventory() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().canonicalize()?;
    let path = dir.join("example.dat");
    fs::write(&path, b"demo")?;
    let files = [Entry {
        path: "example.dat".into(),
        component: "titanium".into(),
        size: 4,
        sha256: hash_file(&path, &control())?,
        kind: crate::Kind::Required,
    }];
    fs::write(&path, b"oops")?;
    assert!(verify_payload(&dir, &files, &control()).is_err());
    assert!(!dir.join(INVENTORY).exists());
    fs::write(&path, b"demo")?;
    fs::write(dir.join("unexpected"), b"extra")?;
    assert!(verify_payload(&dir, &files, &control()).is_err());
    fs::remove_file(dir.join("unexpected"))?;
    let error = space::with_available(&[space::MARGIN], || {
        verify_payload(&dir, &files, &control())
    })
    .unwrap_err();
    assert!(error.to_string().contains("shortfall"));
    assert!(!dir.join(INVENTORY).exists());
    verify_payload(&dir, &files, &control())?;
    let selected = manifest::resolve(&fs::read(dir.join(INVENTORY))?, "titanium", &[])?;
    assert_eq!(selected.files, files);
    Ok(())
}
