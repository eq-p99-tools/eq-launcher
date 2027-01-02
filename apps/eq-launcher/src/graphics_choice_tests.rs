use super::*;
use serde_json::json;

const DEMO: &[u8] = include_bytes!("../../../fixtures/graphics-demo.json");

fn frame(catalog: &mut Catalog, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput {
        events,
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800., 600.),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        catalog.controls(ui).unwrap();
    });
    output.textures_delta.clear();
    output
}

fn label(output: &egui::FullOutput, text: &str) -> egui::Pos2 {
    output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == text => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing label {text}"))
}

// Click the rendered checkbox text so the tests cover egui's second pass,
// including clicks on an option painted after the previously active option.
fn click(catalog: &mut Catalog, ctx: &egui::Context, text: &str) -> egui::FullOutput {
    let pos = label(&frame(catalog, ctx, vec![]), text);
    let mut events = vec![egui::Event::PointerMoved(pos)];
    for pressed in [true, false] {
        events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
    }
    frame(catalog, ctx, events)
}

#[test]
fn original_switches_graphics_and_can_return_to_stock_without_losing_maps() -> Result<()> {
    let mut doc: serde_json::Value = serde_json::from_slice(DEMO)?;
    doc["components"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"atlas","type":"map_pack","stock":true,"label":"Brewall's (demo)"}));
    doc["sections"].as_array_mut().unwrap().insert(0,json!({"id":"maps","label":"Map packs","choice":"many","entries":["atlas"],"when":[{"client":"titanium","choice":"one","stock":"Stock maps"}]}));
    doc["profiles"][1]["optional"]
        .as_array_mut()
        .unwrap()
        .push(json!("atlas"));
    doc["files"].as_array_mut().unwrap().push(json!({
        "path":"maps/demo.txt","component":"atlas",
        "size":5,"sha256":"a".repeat(64)
    }));
    let mut catalog = Catalog::load(serde_json::to_vec(&doc)?, "demo".into())?;
    catalog.switch_profile("legacy".into())?;
    let ctx = egui::Context::default();
    let out = frame(&mut catalog, &ctx, vec![]);
    assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::Text(t) if matches!(t.galley.text(), TITANIUM_CLIENT | MA_CLIENT))));
    label(&out, "Choose one or none");
    click(&mut catalog, &ctx, "Brewall's (demo)");
    click(&mut catalog, &ctx, "EQ Classic HD (demo)");
    assert_eq!(
        catalog.extras,
        BTreeSet::from(["atlas".into(), "legacy-bright".into()])
    );
    let switched = click(&mut catalog, &ctx, "Highres 4X HD (demo)");
    assert!(switched.platform_output.num_completed_passes > 1);
    assert_eq!(
        catalog.extras,
        BTreeSet::from(["atlas".into(), "legacy-dark".into()])
    );
    assert!(catalog.conflict.is_none());
    click(&mut catalog, &ctx, "Highres 4X HD (demo)");
    assert_eq!(catalog.extras, BTreeSet::from(["atlas".into()]));
    assert!(
        catalog
            .selection()?
            .files
            .iter()
            .any(|f| f.component == "base")
    );
    Ok(())
}

#[test]
fn titanium_pack_download_selects_the_verified_cache_and_preserves_stock() -> Result<()> {
    let mut doc: serde_json::Value = serde_json::from_slice(DEMO)?;
    doc["profiles"][1]["label"] = "Titanium graphics".into();
    let select = |doc: &serde_json::Value| -> Result<Selection> {
        let mut catalog = Catalog::load(serde_json::to_vec(doc)?, torrents::NAME.into())?;
        catalog.switch_profile("legacy".into())?;
        let out = frame(&mut catalog, &egui::Context::default(), vec![]);
        assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if matches!(t.galley.text(), "Profile" | "Titanium graphics"))));
        assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if t.galley.text() == TITANIUM_CLIENT)));
        catalog.extras.insert("legacy-bright".into());
        catalog.repair_selection()
    };
    let plan = select(&doc)?;
    assert_eq!(
        plan.files
            .iter()
            .filter(|f| f.component == "bright")
            .count(),
        2
    );
    assert!(
        plan.files
            .iter()
            .any(|f| f.path == "example.dds" && f.component == "base")
    );
    assert!(
        plan.files
            .iter()
            .all(|f| !plan.excluded.contains(&f.path) && f.component != "dark")
    );
    doc["files"][3]["sha256"] = "b".repeat(64).into();
    assert!(select(&doc).is_err());
    Ok(())
}

#[test]
fn native_accepts_multiple_packs_and_profile_switches_refresh_the_rule() -> Result<()> {
    let mut catalog = Catalog::load(DEMO.to_vec(), "demo".into())?;
    assert_eq!(catalog.profile, "native");
    assert!(!catalog.single_graphics);
    let ctx = egui::Context::default();
    let out = frame(&mut catalog, &ctx, vec![]);
    assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::Text(t) if matches!(t.galley.text(), TITANIUM_CLIENT | MA_CLIENT))));
    assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::Text(t) if t.galley.text()=="Select any")));
    click(&mut catalog, &ctx, "EQ Classic HD (demo)");
    click(&mut catalog, &ctx, "Highres 4X HD (demo)");
    assert_eq!(
        catalog.extras,
        BTreeSet::from(["bright".into(), "dark".into()])
    );
    assert!(catalog.conflict.is_none());
    catalog.switch_profile("legacy".into())?;
    assert!(catalog.single_graphics && catalog.extras.is_empty());
    catalog.switch_profile("native".into())?;
    assert!(!catalog.single_graphics && catalog.extras.is_empty());
    Ok(())
}

#[test]
fn rustle_skins_toggle_independently_on_both_clients() -> Result<()> {
    let mut catalog = Catalog::demo()?;
    for profile in ["classic", "classic-original"] {
        catalog.switch_profile(profile.into())?;
        let ctx = egui::Context::default();
        click(&mut catalog, &ctx, "Rustle");
        click(&mut catalog, &ctx, "Rustle 4K");
        assert_eq!(
            catalog.extras,
            BTreeSet::from(["skin-rustle".into(), "skin-rustle-4k".into()])
        );
        let plan = catalog.repair_selection()?;
        for path in [
            "uifiles/demo-rustle/demo.xml",
            "uifiles/demo-rustle-4k/demo.xml",
        ] {
            assert!(plan.files.iter().any(|entry| entry.path == path));
        }
        click(&mut catalog, &ctx, "Rustle");
        assert_eq!(catalog.extras, BTreeSet::from(["skin-rustle-4k".into()]));
        click(&mut catalog, &ctx, "Rustle 4K");
        assert!(catalog.extras.is_empty());
    }
    Ok(())
}

#[test]
fn verify_requires_a_target_and_accepts_packs_without_archives() -> Result<()> {
    let target = tempfile::tempdir()?;
    let mut app = Launcher::new()?;
    app.enable_torrents(Some(torrents::Bundle::test_only()))?;
    let mut doc: serde_json::Value = serde_json::from_slice(&app.catalog.bytes)?;
    let skin = doc["components"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|item| item["id"] == "skin-rustle")
        .unwrap();
    skin["publisher"] = json!({
        "page": "https://www.eqinterface.com/downloads/fileinfo.php?id=1234",
        "archives": [{
            "url": "https://www.eqinterface.com/example.zip", "size": 123,
            "sha256": "a".repeat(64), "strip_prefix": "demo",
            "destination": "uifiles/demo-rustle"
        }]
    });
    app.catalog = Catalog::load(serde_json::to_vec(&doc)?, torrents::NAME.into())?;
    // Inspect keyboard focus without clicking or starting a transfer.
    let accessible = |app: &mut Launcher| {
        let ctx = egui::Context::default();
        for step in 0..50 {
            let mut input = egui::RawInput::default();
            if step > 0 {
                for pressed in [true, false] {
                    input.events.push(egui::Event::Key {
                        key: egui::Key::Tab,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
            }
            let mut out = ctx.run_ui(input, |ui| app.settings(ui));
            out.textures_delta.clear();
            let pos = label(&out, "Verify files");
            if let Some(button) = ctx
                .memory(|memory| memory.focused())
                .and_then(|id| ctx.read_response(id))
                && button.rect.contains(pos)
                && button.enabled()
            {
                return true;
            }
        }
        false
    };
    app.catalog.extras.insert("skin-rustle".into());
    assert!(!accessible(&mut app));
    app.target = Some(target.path().to_owned());
    assert!(accessible(&mut app));
    app.catalog.extras.clear();
    app.catalog.extras.insert("skin-rustle-4k".into());
    assert!(accessible(&mut app));
    assert!(app.job.is_none());
    Ok(())
}

fn signed_choices() -> Result<Catalog> {
    let mut doc: serde_json::Value = serde_json::from_slice(DEMO)?;
    for (id, label, path, kind) in [
        ("stock", "Default zone maps", "maps/Qeynos.txt", "map"),
        ("atlas", "Atlas", "maps/packs/atlas/qeynos.txt", "map"),
        ("routes", "Routes", "maps/packs/routes/qeynos.txt", "map"),
        ("one", "First skin", "uifiles/one/wnd.xml", "skin"),
        ("two", "Second skin", "uifiles/two/wnd.xml", "skin"),
        ("kunark", "Kunark", "kunark.s3d", "required"),
        ("velious", "Velious", "velious.s3d", "required"),
    ] {
        doc["profiles"][0]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!(id));
        doc["components"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":id,"type":match kind {"required"=>"content","map"=>"map_pack",_=>"ui_skin"},"stock":id=="stock","label":label,"default":kind == "required"}));
        doc["files"].as_array_mut().unwrap().push(json!({
            "component":id,"path":path,"size":1,"sha256":"a".repeat(64)
        }));
    }
    doc["components"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c["id"] == "stock")
        .unwrap()["when"] = json!([{"client":"titanium","hidden":true},{"client":"ma","maps_protected":true,"hidden":true}]);
    doc["sections"].as_array_mut().unwrap().splice(0..0,[
        json!({"id":"content","label":"Content","choice":"many","entries":["kunark","velious"]}),
        json!({"id":"maps","label":"Map packs","choice":"many","entries":["stock","atlas","routes"],"when":[{"client":"titanium","choice":"one","stock":"Stock maps"}]}),
        json!({"id":"skins","label":"UI skins","choice":"many","entries":["one","two"]})
    ]);
    Catalog::load(serde_json::to_vec(&doc)?, torrents::NAME.into())
}

#[test]
fn texture_addons_are_independent_of_the_graphics_base() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = egui::Context::default();
    let mut doc: serde_json::Value = serde_json::from_slice(&signed_choices()?.bytes)?;
    doc["files"].as_array_mut().unwrap().push(json!({
        "path":"actors.s3d","component":"base","size":100,"sha256":"c".repeat(64)
    }));
    doc["sections"].as_array_mut().unwrap().push(json!({"id":"addons","label":"Texture add-ons","choice":"many","entries":["rocks","flames"]}));
    // Display order differs from the canonical order of composition IDs.
    for (id, label) in [("rocks", "Rocks"), ("flames", "Flames")] {
        doc["profiles"][0]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!(id));
        doc["components"].as_array_mut().unwrap().push(json!({
            "id":id, "label":label, "type":"texture_addon"
        }));
        doc["files"].as_array_mut().unwrap().push(json!({
            "path":format!("graphics/packs/{id}/actors.s3d/{id}.bmp"),
            "component":id,"size":42,"sha256":"b".repeat(64)
        }));
    }
    let mut catalog = Catalog::load(serde_json::to_vec(&doc)?, torrents::NAME.into())?;
    catalog.bind_client(root.path(), false);
    label(&frame(&mut catalog, &ctx, vec![]), "Texture add-ons");
    let mut found = manifest::detect::Detected::default();
    found.selected.insert("flames".into());
    found.projected.insert(
        "flames".into(),
        vec![eq_install::Entry {
            path: "actors.s3d".into(),
            component: "flames".into(),
            kind: Kind::Required,
            size: 103,
            sha256: "d".repeat(64),
        }],
    );
    catalog.recognize(found);
    assert!(!catalog.activation().pending());
    let named = "graphics/packs/flames/actors.s3d/flames.bmp";
    assert!(
        catalog
            .inspection()?
            .files
            .iter()
            .any(|f| f.path == "actors.s3d" && f.size == 103)
    );
    assert!(
        catalog
            .repair_selection()?
            .files
            .iter()
            .all(|f| f.path != named && f.path != "actors.s3d")
    );
    click(&mut catalog, &ctx, "Rocks");
    let request = catalog.activation();
    assert_eq!(request.graphics, Some(None));
    assert_eq!(request.overlays, ["flames", "rocks"]);
    assert!(!request.restoring());
    assert!(
        catalog
            .repair_selection()?
            .files
            .iter()
            .any(|f| f.path == named)
    );
    click(&mut catalog, &ctx, "EQ Classic HD (demo)");
    click(&mut catalog, &ctx, "Highres 4X HD (demo)");
    assert_eq!(catalog.activation().graphics, Some(Some("dark".into())));
    assert_eq!(catalog.activation().overlays, ["flames", "rocks"]);
    catalog.activation_done();
    assert!(catalog.detected().unwrap().projected.is_empty());
    assert!(!catalog.activation().pending());
    click(&mut catalog, &ctx, "Flames");
    assert_eq!(catalog.activation().graphics, Some(Some("dark".into())));
    assert_eq!(catalog.activation().overlays, ["rocks"]);
    click(&mut catalog, &ctx, "Original graphics");
    assert_eq!(catalog.activation().overlays, ["rocks"]);
    click(&mut catalog, &ctx, "Rocks");
    assert!(catalog.activation().restoring());

    std::fs::create_dir(root.path().join(".eq-launcher-graphics"))?;
    std::fs::write(
        root.path().join(".eq-launcher-graphics/last-pack.json"),
        br#"{"version":1,"pack":null,"overlays":["rocks"]}"#,
    )?;
    catalog.bind_client(root.path(), true);
    assert!(!catalog.extras.contains("rocks"));
    for name in [
        "Flames",
        "Rocks",
        "EQ Classic HD (demo)",
        "Highres 4X HD (demo)",
    ] {
        click(&mut catalog, &ctx, name);
    }
    assert!(!catalog.activation().pending());
    assert!(
        catalog
            .repair_selection()?
            .files
            .iter()
            .any(|f| f.path == named)
    );
    catalog.bind_client(root.path(), false);
    assert!(catalog.extras.contains("rocks") && !catalog.extras.contains("flames"));
    assert!(!catalog.activation().pending());
    click(&mut catalog, &ctx, "EQ Classic HD (demo)");
    assert_eq!(catalog.activation().overlays, ["rocks"]);
    Ok(())
}

#[test]
fn detecting_loose_files_never_requests_a_switch_or_repairs_the_cache() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut catalog = signed_choices()?;
    catalog.bind_client(root.path(), false);
    assert!(catalog.needs_detection());
    let mut map = manifest::resolve(&catalog.bytes, &catalog.profile, &["atlas".into()])?
        .files
        .into_iter()
        .find(|f| f.component == "atlas")
        .unwrap();
    map.path = "maps/qeynos.txt".into();
    let mut found = manifest::detect::Detected::default();
    found
        .selected
        .extend(["atlas", "one", "two", "kunark"].map(String::from));
    found.projected.insert("atlas".into(), vec![map]);
    let ctx = egui::Context::default();
    click(&mut catalog, &ctx, "Kunark");
    click(&mut catalog, &ctx, "First skin");
    click(&mut catalog, &ctx, "First skin");
    catalog.recognize(found);
    assert!(!catalog.needs_detection());
    assert!(!catalog.activation().pending());
    assert_eq!(
        catalog.extras,
        BTreeSet::from(["atlas", "two", "velious"].map(String::from))
    );
    let files = catalog.inspection()?.files;
    assert!(files.iter().any(|f| f.path == "maps/qeynos.txt"));
    assert!(!files.iter().any(|f| f.path.starts_with("maps/packs/")));
    assert!(
        !catalog
            .repair_selection()?
            .files
            .iter()
            .any(|f| f.kind == Kind::Map)
    );
    assert!(catalog.detected().unwrap().selected.contains("two"));
    assert!(!catalog.explicit("two"));
    let out = frame(&mut catalog, &ctx, vec![]);
    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::Text(t) if t.galley.text().contains("A dash means"))));
    click(&mut catalog, &ctx, "Second skin");
    catalog.bind_client(root.path(), false);
    assert!(!catalog.needs_detection() && !catalog.extras.contains("two"));
    click(&mut catalog, &ctx, "Second skin");
    assert!(catalog.extras.contains("two") && catalog.explicit("two"));
    let out = frame(&mut catalog, &ctx, vec![]);
    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::Text(t) if t.galley.text().contains("A dash means"))));
    for enabled in [false, true] {
        click(&mut catalog, &ctx, "Second skin");
        assert_eq!(catalog.extras.contains("two"), enabled);
        assert!(catalog.explicit("two"));
    }
    click(&mut catalog, &ctx, "Routes");
    assert_eq!(catalog.activation().maps, Some(Some("routes".into())));
    assert!(
        catalog
            .inspection()?
            .files
            .iter()
            .any(|f| f.path == "maps/packs/routes/qeynos.txt")
    );
    catalog.bind_client(root.path(), true);
    assert!(catalog.needs_detection());
    Ok(())
}

#[test]
fn imported_ma_graphics_do_not_require_a_cache_until_explicitly_requested() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut catalog = signed_choices()?;
    catalog.bind_client(root.path(), true);
    let projected = manifest::resolve(&catalog.bytes, "legacy", &["legacy-dark".into()])?;
    let mut found = manifest::detect::Detected::default();
    found.selected.insert("dark".into());
    found.projected.insert("dark".into(), projected.files);
    catalog.recognize(found);
    let loose = "example.dds";
    let named = "graphics/packs/dark/example.dds";
    assert!(catalog.extras.contains("dark") && !catalog.explicit("dark"));
    let files = catalog.inspection()?.files;
    assert!(
        files
            .iter()
            .any(|e| e.path == loose && e.component == "legacy-dark")
    );
    assert!(files.iter().all(|e| e.path != named));
    assert!(
        catalog
            .repair_selection()?
            .files
            .iter()
            .all(|e| e.path != named && e.path != loose)
    );

    let ctx = egui::Context::default();
    click(&mut catalog, &ctx, "Highres 4X HD (demo)");
    assert!(!catalog.extras.contains("dark"));
    for files in [catalog.inspection()?, catalog.repair_selection()?] {
        assert!(
            files
                .files
                .iter()
                .all(|e| e.path != loose && e.path != named)
        );
        assert!(files.excluded.iter().any(|p| p == loose));
    }
    click(&mut catalog, &ctx, "Highres 4X HD (demo)");
    assert!(catalog.extras.contains("dark") && catalog.explicit("dark"));
    let repair = catalog.repair_selection()?;
    assert!(repair.files.iter().any(|e| e.path == named));
    assert!(repair.files.iter().all(|e| e.path != loose));
    assert!(!catalog.activation().pending());
    Ok(())
}

#[test]
fn titanium_requests_only_clicked_switches_and_ma_installs_multiple_packs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut catalog = signed_choices()?;
    let ctx = egui::Context::default();
    catalog.bind_client(root.path(), false);
    let out = frame(&mut catalog, &ctx, vec![]);
    assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
        egui::Shape::Text(t) if matches!(t.galley.text(), "Profile" | "native" | "legacy" | "Default zone maps"))));
    click(&mut catalog, &ctx, "First skin");
    click(&mut catalog, &ctx, "Second skin");
    assert!(!catalog.activation().pending());
    click(&mut catalog, &ctx, "Atlas");
    assert_eq!(catalog.activation().graphics, None);
    click(&mut catalog, &ctx, "Routes");
    click(&mut catalog, &ctx, "EQ Classic HD (demo)");
    click(&mut catalog, &ctx, "Highres 4X HD (demo)");
    catalog.bind_client(root.path(), false);
    assert_eq!(catalog.activation().maps, Some(Some("routes".into())));
    assert_eq!(catalog.activation().graphics, Some(Some("dark".into())));
    assert_eq!(
        catalog.extras,
        BTreeSet::from(["kunark", "velious", "one", "two", "routes", "dark"].map(String::from))
    );
    catalog.activation_done();
    assert!(!catalog.activation().pending());
    click(&mut catalog, &ctx, "Stock maps");
    click(&mut catalog, &ctx, "Original graphics");
    assert_eq!(catalog.activation().maps, Some(None));
    assert_eq!(catalog.activation().graphics, Some(None));
    assert!(!catalog.extras.contains("stock"));

    catalog.bind_client(root.path(), true);
    for label in [
        "Atlas",
        "Routes",
        "EQ Classic HD (demo)",
        "Highres 4X HD (demo)",
    ] {
        click(&mut catalog, &ctx, label);
    }
    catalog.bind_client(root.path(), true);
    assert!(!catalog.activation().pending());
    assert_eq!(catalog.extras.len(), 8);
    let files = catalog.repair_selection()?.files;
    for path in [
        "maps/packs/atlas/qeynos.txt",
        "maps/packs/routes/qeynos.txt",
        "graphics/packs/bright/example.dds",
        "graphics/packs/dark/example.dds",
    ] {
        assert!(files.iter().any(|f| f.path == path));
    }
    assert!(
        files
            .iter()
            .all(|f| f.kind != Kind::Map || f.path.starts_with("maps/packs/"))
    );
    assert!(
        files
            .iter()
            .any(|f| f.path == "example.dds" && f.component == "base")
    );
    Ok(())
}

#[test]
fn active_receipts_are_display_only_and_protect_loose_maps_for_both_clients() -> Result<()> {
    use std::fs;
    let game = tempfile::tempdir()?;
    let root = game.path();
    let mut catalog = signed_choices()?;
    catalog.bind_client(root, true);
    let ctx = egui::Context::default();
    click(&mut catalog, &ctx, "Default zone maps");
    assert!(
        catalog
            .selection()?
            .files
            .iter()
            .any(|f| f.component == "stock")
    );
    fs::create_dir(root.join(".eq-launcher-graphics"))?;
    fs::write(
        root.join(".eq-launcher-graphics/last-pack.json"),
        br#"{"version":1,"pack":"dark"}"#,
    )?;
    fs::create_dir(root.join(".eq-launcher-maps"))?;
    let state = root.join(".eq-launcher-maps/state.json");
    let entry = json!({"kind":"map","component":"atlas","path":"maps/packs/atlas/qeynos.txt",
        "size":1,"sha256":"a".repeat(64)});
    fs::write(
        &state,
        serde_json::to_vec(&json!({
            "version":1,"pending":false,"pack":"atlas","files":[
                {"name":"Qeynos.txt","original":null,"before":null,"after":entry}
            ]
        }))?,
    )?;
    // A different launcher has activated a map after the original review.
    assert!(
        catalog
            .repair_selection()?
            .excluded
            .contains(&"maps/Qeynos.txt".into())
    );
    catalog.bind_client(root, false);
    assert!(catalog.extras.contains("atlas") && catalog.extras.contains("dark"));
    assert!(!catalog.activation().pending());
    click(&mut catalog, &ctx, "Stock maps");
    assert_eq!(catalog.activation().maps, Some(None));
    assert_eq!(catalog.activation().graphics, None);
    assert!(
        catalog
            .selection()?
            .excluded
            .contains(&"maps/Qeynos.txt".into())
    );
    catalog.bind_client(root, true);
    assert!(!catalog.activation().pending());
    assert!(!catalog.extras.contains("atlas") && !catalog.extras.contains("dark"));
    catalog.extras.insert("stock".into());
    assert!(
        catalog
            .selection()?
            .excluded
            .contains(&"maps/Qeynos.txt".into())
    );

    fs::write(
        state,
        serde_json::to_vec(&json!({
            "version":1,"pending":true,"pack":null,"files":[
                {"name":"Qeynos.txt","original":null,"before":entry,"after":null}
            ]
        }))?,
    )?;
    catalog.bind_client(root, false);
    click(&mut catalog, &ctx, "Stock maps");
    assert!(
        catalog
            .repair_selection()?
            .excluded
            .contains(&"maps/Qeynos.txt".into())
    );
    let other = tempfile::tempdir()?;
    catalog.bind_client(other.path(), false);
    assert!(!catalog.activation().pending());
    assert!(!catalog.extras.contains("dark"));
    Ok(())
}

#[test]
fn loose_map_survives_a_client_round_trip_as_detection_only() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut doc: serde_json::Value = serde_json::from_slice(&signed_choices()?.bytes)?;
    // On Titanium, maps are radios. A detected skin also exercises the dash.
    for entry in doc["files"].as_array_mut().unwrap() {
        if entry["component"] == "atlas" || entry["component"] == "one" {
            entry["sha256"] =
                "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881".into();
        }
    }
    for path in ["maps/qeynos.txt", "uifiles/one/wnd.xml"] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, b"x")?;
    }
    let mut cat = Catalog::load(serde_json::to_vec(&doc)?, torrents::NAME.into())?;
    let ctx = egui::Context::default();
    let mut initial = None;
    for ma in [false, true, false] {
        cat.bind_client(root.path(), ma);
        let found = manifest::detect::packs(
            root.path(),
            &cat.bytes,
            &cat.profile,
            ma,
            &eq_install::Control {
                cancel: &false.into(),
                progress: &|_, _| {},
            },
        )?;
        cat.recognize(found);
        if ma {
            continue;
        }
        assert!(cat.extras.contains("atlas") && !cat.explicit("atlas"));
        assert!(cat.extras.contains("one") && !cat.explicit("one"));
        assert!(cat.detected().unwrap().projected.contains_key("atlas"));
        let out = frame(&mut cat, &ctx, vec![]);
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if t.galley.text().contains("A dash means"))));
        let plan = (cat.inspection()?, cat.repair_selection()?);
        assert!(!plan.1.files.iter().any(|f| f.kind == Kind::Map));
        assert!(!cat.activation().pending());
        assert_eq!(initial.get_or_insert_with(|| plan.clone()), &plan);
    }
    Ok(())
}
