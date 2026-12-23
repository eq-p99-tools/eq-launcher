use super::*;
use serde_json::json;
use std::{
    fs,
    sync::atomic::{AtomicBool, Ordering},
};

fn control() -> Control<'static> {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &CANCEL,
        progress: &|_, _| {},
    }
}

fn fixture(root: &Path) -> Result<Vec<u8>> {
    let mut files = vec![
        json!({"path":"demo.s3d","component":"base","kind":"required","size":1,"sha256":"a".repeat(64)}),
    ];
    for (pack, name, body) in [
        ("one", "qeynos.txt", "map one"),
        ("one", "lake.txt", "new lake"),
        ("one", "ocean_1.txt", ""),
        ("two", "Qeynos.txt", "map two"),
        ("two", "west.txt", "west"),
    ] {
        let relative = format!("maps/packs/{pack}/{name}");
        let path = root.join(&relative);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, body)?;
        files.push(
            json!({"path":relative,"component":pack,"kind":"map","size":body.len(),
            "sha256":crate::hash_file(&path,&control())?}),
        );
    }
    fs::create_dir_all(root.join("maps/player"))?;
    fs::write(root.join("maps/player/qeynos.txt"), "labels")?;
    fs::write(root.join("maps/Queynos.txt"), "unrelated")?;
    fs::write(root.join("maps/QEYNOS.TXT"), "my map")?;
    fs::write(root.join("maps/lake.txt"), "stock")?;
    Ok(serde_json::to_vec(&json!({
        "schema":1,"revision":"map-test","generation":"titanium",
        "profiles":[{"id":"main","executable":"native","server":"eqemu","components":["base"],"optional":["one","two"]}],
        "components":[{"id":"base"},{"id":"one"},{"id":"two"}],"files":files
    }))?)
}

fn plan(root: &Path, bytes: &[u8], pack: Option<&str>) -> Result<Plan> {
    review(
        root,
        bytes,
        pack,
        Downloads::Missing(&[]),
        &control(),
        Vec::new,
    )
}

#[test]
fn deferred_source_must_arrive_exactly_and_preserve_reviewed_original() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let doc = fixture(root)?;
    let selected = manifest::resolve(&doc, "main", &["one".into()])?;
    let source = selected
        .files
        .iter()
        .find(|e| e.path.ends_with("/qeynos.txt"))
        .unwrap();
    let cache = root.join(&source.path);
    let original = root.join("maps/QEYNOS.TXT");
    fs::remove_file(&cache)?;
    let preview = |files: &[Entry]| {
        review(
            root,
            &doc,
            Some("one"),
            Downloads::Missing(files),
            &control(),
            Vec::new,
        )
    };
    assert!(preview(&[]).is_err());
    let mut wrong = source.clone();
    wrong.component = "two".into();
    assert!(preview(&[wrong]).is_err());
    let expected = std::slice::from_ref(source);
    let approved = preview(expected)?;
    assert!(recheck(&approved, &control()).is_err());
    assert!(apply(&approved, &control()).is_err());
    fs::write(&cache, b"map BAD")?;
    assert!(preview(expected).is_err());
    assert!(apply(&approved, &control()).is_err());
    fs::write(&cache, b"map one")?;
    fs::write(&original, b"edited")?;
    assert!(recheck(&approved, &control()).is_err());
    assert!(apply(&approved, &control()).is_err());
    assert!(!root.join(".eq-launcher-maps").exists());
    assert_eq!(fs::read(&original)?, b"edited");
    fs::write(&original, b"my map")?;
    recheck(&approved, &control())?;
    assert_eq!(apply(&approved, &control())?, 3);
    assert_eq!(fs::read(&original)?, b"map one");
    apply(&plan(root, &doc, None)?, &control())?;
    assert_eq!(fs::read(original)?, b"my map");
    Ok(())
}

#[test]
fn reviewed_map_cache_update_pins_the_previous_bytes_and_reserves_loose_maps() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("game");
    let doc = fixture(&root)?;
    let mut selected = manifest::resolve(&doc, "main", &["one".into()])?;
    selected
        .files
        .retain(|entry| entry.path.ends_with("/qeynos.txt"));
    let file = &selected.files[0];
    let cache = root.join(&file.path);
    fs::write(&cache, b"old map")?;
    let mut old = file.clone();
    old.sha256 = crate::hash_file(&cache, &control())?;
    let repair = torrent::preview_current(
        &root,
        &temp.path().join("stage"),
        &selected,
        &selected.files,
        &control(),
        None,
        torrent::UpdateOptions {
            signed: None,
            previous: &[old],
            include_damaged: false,
        },
    )?;
    assert_eq!(repair.replacements(), selected.files.as_slice());
    let preview = |downloads| review(&root, &doc, Some("one"), downloads, &control(), Vec::new);
    let mut loose = file.clone();
    loose.path = "maps/qeynos.txt".into();
    assert!(preview(Downloads::Missing(&selected.files)).is_err());
    let reviewed = preview(Downloads::Reviewed(&repair))?;
    assert!(recheck(&reviewed, &control()).is_err());
    fs::write(&cache, b"changed")?;
    assert!(preview(Downloads::Reviewed(&repair)).is_err());
    fs::write(&cache, b"map one")?;
    assert!(
        preview(Downloads::Missing(&[loose]))
            .unwrap_err()
            .to_string()
            .contains("overlaps")
    );
    recheck(&reviewed, &control())?;
    assert_eq!(apply(&reviewed, &control())?, 3);
    assert_eq!(fs::read(root.join("maps/QEYNOS.TXT"))?, b"map one");
    Ok(())
}

#[test]
fn switches_preserve_originals_case_and_player_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let doc = fixture(root)?;
    let preview = plan(root, &doc, Some("one"))?;
    assert!(!root.join(".eq-launcher-maps").exists());
    assert!(!preview.budgets().is_empty());
    assert_eq!(apply(&preview, &control())?, 3);
    assert_eq!(active_pack(root)?.as_deref(), Some("one"));
    assert!(!pending(root)?);
    assert_eq!(fs::read(root.join("maps/QEYNOS.TXT"))?, b"map one");
    assert_eq!(fs::read(root.join("maps/lake.txt"))?, b"new lake");
    assert!(root.join("maps/ocean_1.txt").exists());
    assert!(plan(root, &doc, Some("one"))?.changes().is_empty());
    assert!(apply(&preview, &control()).is_err());
    assert_eq!(apply(&plan(root, &doc, Some("two"))?, &control())?, 4);
    assert_eq!(fs::read(root.join("maps/QEYNOS.TXT"))?, b"map two");
    assert_eq!(fs::read(root.join("maps/lake.txt"))?, b"stock");
    assert!(!root.join("maps/ocean_1.txt").exists());
    // Restoration doesn't need the previous pack downloads.
    fs::remove_file(root.join("maps/packs/two/Qeynos.txt"))?;
    assert_eq!(apply(&plan(root, &doc, None)?, &control())?, 2);
    assert_eq!(active_pack(root)?, None);
    assert_eq!(fs::read(root.join("maps/QEYNOS.TXT"))?, b"my map");
    assert_eq!(fs::read(root.join("maps/player/qeynos.txt"))?, b"labels");
    assert_eq!(fs::read(root.join("maps/Queynos.txt"))?, b"unrelated");
    assert!(!root.join("maps/west.txt").exists());
    assert!(plan(root, &doc, None)?.changes().is_empty());
    Ok(())
}

#[test]
fn interrupted_switch_can_be_repreviewed_or_reversed() -> Result<()> {
    for retry in [None, Some("two")] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let doc = fixture(root)?;
        apply(&plan(root, &doc, Some("one"))?, &control())?;
        let next = plan(root, &doc, Some("two"))?;
        let cancel = AtomicBool::new(false);
        let stopped = Control {
            cancel: &cancel,
            progress: &|i, _| {
                if i == 2 {
                    cancel.store(true, Ordering::Relaxed)
                }
            },
        };
        assert!(apply(&next, &stopped).is_err());
        assert!(pending(root)?);
        assert!(apply(&next, &control()).is_err());
        apply(&plan(root, &doc, retry)?, &control())?;
        assert_eq!(active_pack(root)?.as_deref(), retry);
        assert!(!pending(root)?);
        apply(&plan(root, &doc, None)?, &control())?;
        assert_eq!(fs::read(root.join("maps/QEYNOS.TXT"))?, b"my map");
        assert_eq!(fs::read(root.join("maps/lake.txt"))?, b"stock");
        assert!(!root.join("maps/ocean_1.txt").exists());
        assert!(!root.join("maps/west.txt").exists());
    }
    Ok(())
}

#[test]
fn protects_user_edits_and_rechecks_sources_space_and_destinations() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let doc = fixture(root)?;
    let first = plan(root, &doc, Some("one"))?;
    assert!(space::with_available(&[0], || apply(&first, &control())).is_err());
    assert!(!root.join(".eq-launcher-maps").exists());
    fs::write(root.join("maps/QEYNOS.TXT"), "edited")?;
    assert!(apply(&first, &control()).is_err());
    let fresh = plan(root, &doc, Some("one"))?;
    fs::write(root.join("maps/packs/one/qeynos.txt"), "damaged")?;
    assert!(apply(&fresh, &control()).is_err());
    assert!(plan(root, &doc, Some("one")).is_err());
    assert_eq!(fs::read(root.join("maps/QEYNOS.TXT"))?, b"edited");
    apply(&plan(root, &doc, Some("two"))?, &control())?;
    fs::write(root.join("maps/west.txt"), "player edit")?;
    assert!(plan(root, &doc, None).is_err());
    assert_eq!(fs::read(root.join("maps/west.txt"))?, b"player edit");
    Ok(())
}

#[test]
fn rejects_malformed_state_and_linked_destinations() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let doc = fixture(root)?;
    assert!(plan(root, &doc, Some("../bad")).is_err());
    fs::hard_link(
        root.join("maps/player/qeynos.txt"),
        root.join("maps/west.txt"),
    )?;
    assert!(plan(root, &doc, Some("two")).is_err());
    fs::remove_file(root.join("maps/west.txt"))?;
    apply(&plan(root, &doc, Some("two"))?, &control())?;
    let path = root.join(".eq-launcher-maps/state.json");
    let mut saved: State = serde_json::from_slice(&fs::read(&path)?)?;
    saved.files[0].name = "../other.txt".into();
    fs::write(path, serde_json::to_vec(&saved)?)?;
    assert!(plan(root, &doc, None).is_err());
    assert!(active_pack(root).is_err());
    Ok(())
}
