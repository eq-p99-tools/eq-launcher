use super::*;
use serde_json::json;

fn control() -> Control<'static> {
    static CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    Control {
        cancel: &CANCEL,
        progress: &|_, _| {},
    }
}

fn entry(path: &str, component: &str) -> Entry {
    Entry {
        path: path.into(),
        size: 3,
        sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        component: component.into(),
        kind: Kind::Map,
    }
}

fn select(files: Vec<Entry>) -> Selection {
    Selection {
        server_component: None,
        revision: "installed".into(),
        generation: "titanium".into(),
        files,
        excluded: vec![],
    }
}

fn switched(game: &Path, restoring: bool) -> Result<()> {
    let source = entry("maps/packs/atlas/qeynos.txt", "atlas");
    let (pack, before, after) = if restoring {
        (None, Some(source), None)
    } else {
        (Some("atlas"), None, Some(source))
    };
    fs::create_dir_all(game.join(".eq-launcher-maps"))?;
    fs::write(
        game.join(".eq-launcher-maps/state.json"),
        serde_json::to_vec(&json!({
            "version":1,"pack":pack,"pending":restoring,
            "files":[{"name":"Qeynos.txt","original":null,"before":before,"after":after}]
        }))?,
    )?;
    assert_eq!(super::super::maps::pending(game)?, restoring);
    Ok(())
}

#[test]
fn receipt_repair_preserves_active_and_interrupted_maps_but_can_fill_pack_folders() -> Result<()> {
    let game = tempfile::tempdir()?;
    let staging = tempfile::tempdir()?;
    let loose = entry("Maps/Qeynos.txt", "stock");
    let named = entry("Maps/packs/atlas/qeynos.txt", "atlas");
    let selected = select(vec![loose.clone(), named.clone()]);
    let review = || {
        preview_with_replacements(
            game.path(),
            staging.path(),
            &selected,
            &selected.files,
            &control(),
            None,
        )
    };
    assert_eq!(review()?.additions(), selected.files);
    for restoring in [false, true] {
        switched(game.path(), restoring)?;
        let plan = review()?;
        assert_eq!(plan.additions(), std::slice::from_ref(&named));
        assert!(plan.unresolved().iter().any(|s| s.contains("Qeynos.txt")));
        plan.recheck()?;
    }
    fs::write(game.path().join(".eq-launcher-maps/state.json"), b"invalid")?;
    assert_eq!(review()?.additions(), &[named]);
    Ok(())
}

#[test]
fn map_switch_after_transfer_invalidates_publication_even_if_destination_is_still_missing()
-> Result<()> {
    let game = tempfile::tempdir()?;
    let staging = tempfile::tempdir()?;
    let selected = select(vec![entry("maps/qeynos.txt", "stock")]);
    let plan = preview(
        game.path(),
        staging.path(),
        &selected,
        &selected.files,
        &control(),
        None,
    )?;
    let stage = plan.create_stage()?;
    fs::create_dir(stage.path().join("maps"))?;
    fs::write(stage.path().join("maps/qeynos.txt"), b"abc")?;
    let verified = staged(&plan, stage.path(), &control())?;
    let locks = guard_maps(game.path(), plan.additions().iter())?;
    assert!(super::super::graphics::startup_lock(game.path()).is_err());
    drop(locks);

    switched(game.path(), false)?;
    assert!(plan.recheck().is_err());
    assert!(plan.recheck_layer(&HashSet::new()).is_err());
    assert!(staged(&plan, stage.path(), &control()).is_err());
    let error = super::super::apply(&verified, &control()).unwrap_err();
    assert!(error.to_string().contains("Titanium map settings"));
    assert!(!game.path().join("maps/qeynos.txt").exists());
    Ok(())
}
