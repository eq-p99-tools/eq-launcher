use super::*;
use crate::trust::sha256;
use serde_json::json;

mod overlays;

const PATCH: [&str; 3] = ["helmet.s3d", "world.s3d", "other.s3d"];
const STOCK: &str = "titanium-graphics";
const SERVER: &str = "p99-v62-graphics";

fn control() -> Control<'static> {
    static STOP: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &STOP,
        progress: &|_, _| {},
    }
}

fn fixture() -> Result<Vec<u8>> {
    let file = |path: &str, owner: &str, bytes: &[u8]| {
        json!({
            "path":path,"component":owner,"size":bytes.len(),"sha256":sha256(bytes)
        })
    };
    let mut files = vec![
        file("a.s3d", "graphics-stock", b"aaa"),
        file("z.s3d", "graphics-stock", b"zzz"),
        file("a.s3d", "legacy-bright", b"bbb"),
        file("z.s3d", "legacy-dark", b"ddd"),
    ];
    for path in PATCH {
        files.push(file(path, "graphics-stock", b"old"));
        files.push(file(path, "p99-v62", b"new"));
    }
    let replacement = |id: &str| {
        json!({
            "id":id,"type":"graphics_replacement","for":id.trim_start_matches("legacy-"),"requires":["graphics-stock"],"overrides":["graphics-stock"]
        })
    };
    Ok(serde_json::to_vec(&json!({
        "schema":2,"revision":"test","generation":"titanium",
        "profiles":[
            {"id":STOCK,"server":"eqemu","executable":"original","components":["graphics-stock"],"optional":["legacy-bright","legacy-dark"]},
            {"id":SERVER,"server":"p99","executable":"original","components":["graphics-stock","p99-v62"],"optional":["legacy-bright","legacy-dark"]}
        ],
        "components":[{"id":"graphics-stock","type":"content"},{"id":"bright","type":"graphics_pack"},{"id":"dark","type":"graphics_pack"},{"id":"p99-v62","type":"server_layer","server":"p99","version":62},replacement("legacy-bright"),replacement("legacy-dark")],
        "files":files
    }))?)
}

fn setup(profile: &str) -> Result<(tempfile::TempDir, Root, Vec<u8>)> {
    let directory = tempfile::tempdir()?;
    let root = Root::open(directory.path())?;
    for name in PATCH {
        fs::write(
            root.path.join(name),
            if profile == SERVER { b"new" } else { b"old" },
        )?;
    }
    fs::write(root.path.join("a.s3d"), b"aaa")?;
    fs::write(root.path.join("z.s3d"), b"zzz")?;
    fs::create_dir_all(root.path.join("graphics/packs/bright"))?;
    fs::write(root.path.join("graphics/packs/bright/a.s3d"), b"bbb")?;
    Ok((directory, root, fixture()?))
}

#[test]
fn both_profiles_switch_and_restore_without_metadata_repairs() -> Result<()> {
    for profile in [STOCK, SERVER] {
        let (_dir, root, manifest) = setup(profile)?;
        let preview = |extras: &[String]| {
            preview_profile(&root.path, None, &manifest, profile, extras, &control())
        };
        let cache = root.path.join(CACHE);
        let (stock, _) = preview(&[])?;
        assert!(stock.changes().is_empty());
        assert!(!cache.exists());

        let bright = ["legacy-bright".to_string()];
        let (plan, archives) = preview(&bright)?;
        assert_eq!(plan.changes().len(), 1);
        assert_eq!(archives.len(), 2);
        assert!(!cache.exists());
        assert_eq!(apply(&plan, &control())?, 1);
        verify_files(&root, &archives, 0, &control())?;
        assert_eq!(fs::read(root.path.join("a.s3d"))?, b"bbb");
        assert_eq!(fs::read(cache.join("original/a.s3d"))?, b"aaa");
        assert_eq!(fs::read_dir(&cache)?.count(), 2);
        fs::remove_file(cache.join("switch.lock"))?;
        let (unchanged, _) = preview(&bright)?;
        assert!(unchanged.changes().is_empty());
        assert!(unchanged.budgets().is_empty());
        assert_eq!(apply(&unchanged, &control())?, 0);
        assert_eq!(fs::read_dir(&cache)?.count(), 1);

        let (restore, archives) = preview(&[])?;
        assert_eq!(apply(&restore, &control())?, 1);
        verify_files(&root, &archives, 0, &control())?;
        assert_eq!(fs::read(root.path.join("a.s3d"))?, b"aaa");
        assert_eq!(detect(&root, &manifest, &control())?, profile);
    }
    Ok(())
}

#[test]
fn standalone_preview_uses_whole_layer_and_leaves_unrelated_edits_alone() -> Result<()> {
    let (_dir, root, manifest) = setup(SERVER)?;
    let preview = |profile| preview_profile(&root.path, None, &manifest, profile, &[], &control());
    assert!(preview(STOCK).is_err());
    let (_, archives) = preview(SERVER)?;
    fs::create_dir(root.path.join(CACHE))?;
    fs::write(root.path.join(PATCH[2]), b"old")?;
    assert!(preview(SERVER).is_err());
    preview(STOCK)?;
    verify_files(&root, &archives, 0, &control())?;
    Ok(())
}

#[test]
fn existing_replacement_requires_verified_original_for_switching() -> Result<()> {
    let (_dir, root, manifest) = setup(SERVER)?;
    let preview = || {
        preview_profile(
            &root.path,
            None,
            &manifest,
            SERVER,
            &["legacy-bright".into()],
            &control(),
        )
    };
    fs::write(root.path.join("a.s3d"), b"bbb")?;
    assert!(preview().is_err());
    let backup = root.path.join(CACHE).join("original/a.s3d");
    fs::create_dir_all(backup.parent().unwrap())?;
    fs::write(&backup, b"xxx")?;
    assert!(preview().is_err());
    fs::write(&backup, b"aaa")?;
    assert!(preview()?.0.changes().is_empty());
    fs::hard_link(&backup, root.path.join("alias"))?;
    assert!(preview().is_err());
    Ok(())
}

#[test]
fn launch_and_switch_locks_exclude_each_other() -> Result<()> {
    let (_dir, root, _) = setup(STOCK)?;
    fs::create_dir(root.path.join(CACHE))?;
    let open = || File::create(root.path.join(CACHE).join("switch.lock"));
    let switch = open()?;
    let guard = launch_guard(&root.path)?.unwrap();
    let busy = journal::lock_for_switch(switch).unwrap_err();
    assert!(busy.to_string().contains("Close the game"));
    drop(guard);
    let _switch = journal::lock_for_switch(open()?)?;
    assert!(launch_guard(&root.path).is_err());
    Ok(())
}

#[test]
fn switch_preview_rejects_unsafe_cache_directory() -> Result<()> {
    let (_dir, root, manifest) = setup(STOCK)?;
    let preview = || preview_profile(&root.path, None, &manifest, STOCK, &[], &control());
    fs::write(root.path.join(CACHE), b"x")?;
    assert!(preview().is_err());
    fs::remove_file(root.path.join(CACHE))?;
    fs::create_dir(root.path.join(CACHE.to_ascii_uppercase()))?;
    assert!(preview().is_err());
    Ok(())
}

#[test]
fn combined_review_defers_only_exact_signed_downloads_and_checks_targets_before_writing()
-> Result<()> {
    let (_dir, root, manifest) = setup(SERVER)?;
    let source = Entry {
        path: "graphics/packs/bright/a.s3d".into(),
        component: "bright".into(),
        kind: Kind::Skin,
        size: 3,
        sha256: sha256(b"bbb"),
    };
    let mut doc: serde_json::Value = serde_json::from_slice(&manifest)?;
    doc["profiles"].as_array_mut().unwrap().insert(
        0,
        json!({
            "id":"primary", "server":"eqemu", "executable":"native",
            "components":["graphics-stock"], "optional":["bright"]
        }),
    );
    doc["files"]
        .as_array_mut()
        .unwrap()
        .push(json!(crate::manifest::v2::File::from(&source)));
    let bytes = serde_json::to_vec(&doc)?;
    let file = root.path.join(&source.path);
    fs::remove_file(&file)?;
    let preview = |downloads: &[Entry]| {
        pack_plan(
            &root.path,
            &bytes,
            Some("bright"),
            Downloads::Missing(downloads),
            &control(),
        )
    };
    assert!(preview(&[]).is_err());
    let mut wrong = source.clone();
    wrong.sha256 = sha256(b"bad");
    assert!(preview(&[wrong]).is_err());
    let expected = std::slice::from_ref(&source);
    let (plan, _, archives) = preview(expected)?;
    assert_eq!(plan.changes().len(), 1);
    assert!(recheck(&plan, &control()).is_err());
    assert!(apply(&plan, &control()).is_err());
    fs::write(&file, b"bad")?;
    assert!(preview(expected).is_err());
    assert!(apply(&plan, &control()).is_err());
    let stage = tempfile::tempdir()?;
    let mut selected = manifest::resolve(&bytes, "primary", &["bright".into()])?;
    selected.files.retain(|entry| entry == &source);
    let previous = Entry {
        sha256: sha256(b"bad"),
        ..source.clone()
    };
    let repair = torrent::preview_current(
        &root.path,
        stage.path(),
        &selected,
        expected,
        &control(),
        None,
        torrent::UpdateOptions {
            signed: None,
            previous: &[previous],
            include_damaged: false,
        },
    )?;
    assert_eq!(repair.replacements(), expected);
    let preview_repair = || {
        pack_plan(
            &root.path,
            &bytes,
            Some("bright"),
            Downloads::Reviewed(&repair),
            &control(),
        )
    };
    let (repaired, _, _) = preview_repair()?;
    assert!(recheck(&repaired, &control()).is_err());
    fs::write(&file, b"mod")?;
    assert!(preview_repair().is_err());
    let active = root.path.join("a.s3d");
    assert_eq!(fs::read(&active)?, b"aaa");
    fs::write(&file, b"bbb")?;
    recheck(&repaired, &control())?;
    let mut overlap = source.clone();
    overlap.path = "A.S3D".into();
    assert!(
        preview(&[overlap])
            .unwrap_err()
            .to_string()
            .contains("overlaps")
    );
    fs::write(&active, b"mod")?;
    assert!(recheck(&plan, &control()).is_err());
    assert!(apply(&plan, &control()).is_err());
    assert!(!root.path.join(CACHE).exists());
    assert_eq!(fs::read(&active)?, b"mod");
    fs::write(&active, b"aaa")?;
    recheck(&plan, &control())?;
    assert_eq!(apply(&plan, &control())?, 1);
    verify_files(&root, &archives, 0, &control())?;
    assert_eq!(fs::read(&active)?, b"bbb");
    assert_eq!(
        fs::read(root.path.join(CACHE).join("original/a.s3d"))?,
        b"aaa"
    );
    let (restore, _, _) = pack_plan(
        &root.path,
        &bytes,
        None,
        Downloads::Missing(&[]),
        &control(),
    )?;
    assert_eq!(apply(&restore, &control())?, 1);
    assert_eq!(fs::read(&active)?, b"aaa");
    Ok(())
}

#[test]
fn reviewed_server_wins_even_when_its_files_are_missing_or_modified() -> Result<()> {
    let (_dir, root, manifest) = setup(STOCK)?;
    let mut doc: serde_json::Value = serde_json::from_slice(&manifest)?;
    let source = Entry {
        path: format!("graphics/packs/bright/{}", PATCH[0]),
        component: "bright".into(),
        kind: Kind::Skin,
        size: 7,
        sha256: sha256(b"texture"),
    };
    doc["files"]
        .as_array_mut()
        .unwrap()
        .push(json!(crate::manifest::v2::File::from(&source)));
    fs::write(root.path.join(&source.path), b"texture")?;
    let bytes = serde_json::to_vec(&doc)?;
    let path = root.path.join(PATCH[0]);
    let switch = |pack| {
        pack_plan(
            &root.path,
            &bytes,
            pack,
            Downloads::Missing(&[]),
            &control(),
        )
    };
    let (plan, _, _) = switch(Some("bright"))?;
    assert_eq!(apply(&plan, &control())?, 2);
    assert_eq!(fs::read(&path)?, b"texture");
    let (restore, _, _) = switch(None)?;
    assert_eq!(apply(&restore, &control())?, 2);
    assert_eq!(fs::read(&path)?, b"old");

    let stage = tempfile::tempdir()?;
    fs::remove_file(&path)?;
    let mut selected = manifest::resolve(&bytes, SERVER, &[])?;
    selected.files.retain(|entry| entry.component == "p99-v62");
    let review = || {
        torrent::preview_current(
            &root.path,
            stage.path(),
            &selected,
            &selected.files,
            &control(),
            None,
            torrent::UpdateOptions {
                signed: None,
                previous: &[],
                include_damaged: false,
            },
        )
    };
    for missing in [true, false] {
        if !missing {
            fs::write(&path, b"custom")?;
        }
        let repair = review()?;
        assert_eq!(repair.additions().len(), usize::from(missing));
        let (plan, profile, archives) = pack_plan(
            &root.path,
            &bytes,
            Some("bright"),
            Downloads::Reviewed(&repair),
            &control(),
        )?;
        assert_eq!(profile, SERVER);
        assert_eq!(plan.changes().len(), 1);
        assert!(archives.iter().all(|a| a.stock.path != PATCH[0]));
    }
    Ok(())
}

#[test]
fn automatic_pack_switch_uses_installed_cache_and_restores_both_profiles() -> Result<()> {
    for profile in [STOCK, SERVER] {
        let (_dir, root, manifest) = setup(profile)?;
        let preview = |pack| {
            pack_plan(
                &root.path,
                &manifest,
                pack,
                Downloads::Missing(&[]),
                &control(),
            )
        };
        assert_eq!(active_pack(&root.path)?, None);
        let (plan, found, archives) = preview(Some("bright"))?;
        assert_eq!(found, profile);
        assert!(plan.donor.is_none());
        assert!(!root.path.join(CACHE).exists());
        assert_eq!(apply(&plan, &control())?, 1);
        verify_files(&root, &archives, 0, &control())?;
        save_receipt(&root, &archives)?;
        assert_eq!(active_pack(&root.path)?.as_deref(), Some("bright"));
        assert_eq!(fs::read(root.path.join("a.s3d"))?, b"bbb");

        let (restore, found, archives) = preview(None)?;
        assert_eq!(found, profile);
        assert_eq!(apply(&restore, &control())?, 1);
        verify_files(&root, &archives, 0, &control())?;
        save_receipt(&root, &archives)?;
        assert_eq!(active_pack(&root.path)?, None);
        assert_eq!(fs::read(root.path.join("a.s3d"))?, b"aaa");
        assert_eq!(detect(&root, &manifest, &control())?, profile);
    }
    Ok(())
}

#[test]
fn automatic_pack_switch_refuses_unknown_or_missing_packs() -> Result<()> {
    let (_dir, root, manifest) = setup(SERVER)?;
    let preview = |pack| {
        pack_plan(
            &root.path,
            &manifest,
            pack,
            Downloads::Missing(&[]),
            &control(),
        )
    };
    for id in ["../bright", "legacy-bright", "unknown", "dark"] {
        assert!(preview(Some(id)).is_err(), "{id}");
    }
    fs::write(root.path.join(PATCH[0]), b"old")?;
    assert_eq!(preview(Some("bright"))?.1, STOCK);
    assert_eq!(preview(None)?.1, STOCK);
    assert!(!root.path.join(CACHE).exists());
    assert_eq!(fs::read(root.path.join("a.s3d"))?, b"aaa");
    Ok(())
}

#[test]
fn last_pack_is_advisory_and_does_not_override_file_checks() -> Result<()> {
    let (_dir, root, manifest) = setup(STOCK)?;
    fs::create_dir(root.path.join(CACHE))?;
    fs::write(root.path.join(CACHE).join("active.json"), b"obsolete")?;
    assert_eq!(active_pack(&root.path)?, None);
    let preview = || {
        pack_plan(
            &root.path,
            &manifest,
            Some("bright"),
            Downloads::Missing(&[]),
            &control(),
        )
    };
    let (plan, _, archives) = preview()?;
    let receipt = root.path.join(RECEIPT);
    fs::write(&receipt, br#"{"version":1,"pack":"../unsafe"}"#)?;
    assert!(active_pack(&root.path).is_err());
    assert!(save_receipt(&root, &archives).is_err());
    assert!(preview().is_ok());
    fs::remove_file(receipt)?;
    save_receipt(&root, &archives)?;
    let record = Journal::new(&plan);
    record.write(&plan)?;
    assert_eq!(active_pack(&root.path)?, None);
    record.clear(&root)?;
    fs::write(root.path.join("a.s3d"), b"edited")?;
    assert_eq!(active_pack(&root.path)?.as_deref(), Some("bright"));
    assert!(preview().is_err());
    Ok(())
}

#[test]
fn replacement_id_does_not_name_the_cache_or_receipt() -> Result<()> {
    let (_dir, root, bytes) = setup(STOCK)?;
    let manifest = String::from_utf8(bytes)?.replace("legacy-bright", "arbitrary-id");
    let (plan, archives) = preview_profile(
        &root.path,
        None,
        manifest.as_bytes(),
        STOCK,
        &["arbitrary-id".into()],
        &control(),
    )?;
    apply(&plan, &control())?;
    save_receipt(&root, &archives)?;
    assert_eq!(active_pack(&root.path)?.as_deref(), Some("bright"));
    assert_eq!(fs::read(root.path.join("a.s3d"))?, b"bbb");
    assert!(!root.path.join("graphics/packs/arbitrary-id").exists());
    Ok(())
}
