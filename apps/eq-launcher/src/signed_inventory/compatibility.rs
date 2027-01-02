//! The same launcher refreshes from the shipped fixture to each changed list.
use super::*;
use crate::Catalog;
use eq_install::manifest::{Parsed, v2::ClientAction};
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_slice(include_bytes!("../../../../fixtures/sections.json")).unwrap()
}

fn catalog(v: &Value) -> Result<Catalog> {
    Catalog::load(serde_json::to_vec(v)?, torrents::NAME.into())
}

fn refresh(v: &Value) -> Result<Catalog> {
    let mut app = Launcher::new()?;
    app.catalog = catalog(&fixture())?;
    let root = tempfile::tempdir()?;
    let path = root.path().join("maps/packs/brewalls/demo.txt");
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, b"installed")?;
    app.catalog.bind_client(root.path(), false);
    let old = app
        .catalog
        .options
        .iter()
        .position(|c| c.id == "brewalls")
        .unwrap();
    app.catalog.set_extra(old, true);
    assert!(app.catalog.extras.contains("brewalls"));
    app.catalog.remembered.insert(
        (root.path().into(), false),
        [("brewalls".into(), true)].into(),
    );
    app.accept_inventory(Bundle::test_only(), catalog(v)?, None, None)?;
    let row = app.session.client_section;
    assert!(row.actions.contains(&ClientAction::Titanium));
    let mut cat = app.catalog;
    cat.bind_client(root.path(), false);
    assert!(cat.client.is_some(), "{:?}", cat.conflict);
    let rows = cat.sections();
    assert!(
        rows.iter()
            .any(|r| r.key == "content" && !r.entries.is_empty())
    );
    let (row, pack) = if v["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == "map-packs" && r["page"] == "packs")
    {
        assert!(!rows.iter().any(|r| r.key == "map-packs"));
        ("skins", "skin-duxaui")
    } else {
        ("map-packs", "goods")
    };
    let available = rows.iter().find(|r| r.key == row).unwrap();
    if !cat.options.iter().any(|c| c.id == "brewalls") {
        assert!(!cat.extras.contains("brewalls"));
        assert!(
            cat.remembered
                .values()
                .all(|clicks| !clicks.contains_key("brewalls"))
        );
    }
    let option = *available
        .entries
        .iter()
        .find(|&&n| cat.options[n].id == pack)
        .unwrap();
    cat.set_extra(option, true);
    let files = cat
        .selection()?
        .files
        .into_iter()
        .filter(|f| f.component == pack)
        .collect::<Vec<_>>();
    assert!(!files.is_empty());
    let mut layers = vec![];
    for (n, id) in ["future", pack].iter().enumerate() {
        let members = v["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["component"] == *id)
            .collect::<Vec<_>>();
        if !members.is_empty() {
            layers.push(json!({"id":id,"version":"1","torrent":format!("{id}.torrent"),
                "sha256":n.to_string().repeat(64),"infohash":n.to_string().repeat(40),"files":members}));
        }
    }
    let bytes = serde_json::to_vec(&json!({"schema":2,"layers":layers}))?;
    let downloads =
        eq_install::repair::torrent::catalog::published(&Parsed::parse(&cat.bytes)?, &bytes)?;
    assert_eq!(downloads.available(), files);
    assert_eq!(downloads.group(&files)?.len(), 1);
    assert_eq!(std::fs::read(path)?, b"installed");
    Ok(cat)
}

fn refused_by_publisher(v: &Value) -> Result<()> {
    let parsed = Parsed::parse(&serde_json::to_vec(v)?)?;
    assert!(parsed.check_publication().is_err());
    Ok(())
}

#[test]
fn future_type_skips_paths_and_dependents() -> Result<()> {
    let mut v = fixture();
    v["components"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"future","type":"hologram"}));
    v["sections"][1]["entries"]
        .as_array_mut()
        .unwrap()
        .push(json!("future"));
    v["profiles"][0]["optional"]
        .as_array_mut()
        .unwrap()
        .push(json!("future"));
    v["files"]
        .as_array_mut()
        .unwrap()
        .push(json!({"component":"future","path":"../unknown","size":2,"sha256":"a".repeat(64)}));
    v["components"][0]["requires"] = json!(["future"]);
    let cat = refresh(&v)?;
    assert!(
        !cat.options
            .iter()
            .any(|c| matches!(c.id.as_str(), "future" | "brewalls"))
    );
    refused_by_publisher(&v)
}

#[test]
fn additional_section_displays_existing_choices() -> Result<()> {
    let mut v = fixture();
    let moved = v["sections"][3]["entries"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    v["sections"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"more","label":"More","choice":"many","entries":[moved]}));
    let cat = refresh(&v)?;
    let rows = cat.sections();
    let row = rows.iter().find(|r| r.key == "more").unwrap();
    assert_eq!(cat.options[row.entries[0]].id, moved);
    Parsed::parse(&cat.bytes)?.check_publication()
}

#[test]
fn unknown_tool_does_not_block_known_downloads() -> Result<()> {
    let mut v = fixture();
    v["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"other","label":"Other","type":"tool","source":"other"}));
    v["sections"][7]["entries"]
        .as_array_mut()
        .unwrap()
        .push(json!("other"));
    verify_addition(&v)?;
    v["items"][4]["source"] = json!({"provider":"future"});
    verify_addition(&v)?;
    Ok(())
}

#[test]
fn new_field_requires_opt_in_to_disable_an_item() -> Result<()> {
    let mut v = fixture();
    v["components"][0]["future"] = true.into();
    assert!(refresh(&v)?.options.iter().any(|c| c.id == "brewalls"));
    refused_by_publisher(&v)?;
    v["components"][0]["needs"] = json!(["future"]);
    assert!(!refresh(&v)?.options.iter().any(|c| c.id == "brewalls"));
    refused_by_publisher(&v)
}

#[test]
fn removed_choice_leaves_local_files_and_drops_stale_selection() -> Result<()> {
    let mut v = fixture();
    v["components"].as_array_mut().unwrap().remove(0);
    v["files"]
        .as_array_mut()
        .unwrap()
        .retain(|f| f["component"] != "brewalls");
    v["profiles"][0]["optional"]
        .as_array_mut()
        .unwrap()
        .retain(|id| id != "brewalls");
    v["sections"][2]["entries"]
        .as_array_mut()
        .unwrap()
        .retain(|id| id != "brewalls");
    let cat = refresh(&v)?;
    assert!(!cat.extras.contains("brewalls"));
    assert!(
        !cat.selection()?
            .files
            .iter()
            .any(|f| f.component == "brewalls")
    );
    Ok(())
}

#[test]
fn removed_section_does_not_block_the_rest() -> Result<()> {
    let mut v = fixture();
    v["sections"].as_array_mut().unwrap().remove(3);
    let cat = refresh(&v)?;
    assert!(!cat.options.iter().any(|c| c.id == "skin-duxaui"));
    assert!(!cat.sections().iter().any(|r| r.key == "skins"));
    Ok(())
}

fn verify_addition(v: &Value) -> Result<Catalog> {
    let cat = refresh(v)?;
    refused_by_publisher(v)?;
    Ok(cat)
}

#[test]
fn another_server_layer_is_isolated() -> Result<()> {
    let mut v = fixture();
    v["components"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"quarm-files","type":"server_layer","server":"quarm","version":1}));
    verify_addition(&v)?;
    Ok(())
}

#[test]
fn future_profiles_do_not_displace_known_profiles() -> Result<()> {
    for (field, value) in [
        ("server", json!("quarm")),
        ("executable", json!("steam")),
        ("needs", json!(["new"])),
    ] {
        let mut v = fixture();
        let mut p = v["profiles"][0].clone();
        p["id"] = "another".into();
        p[field] = value;
        v["profiles"].as_array_mut().unwrap().push(p);
        assert!(!verify_addition(&v)?.profiles.iter().any(|p| p == "another"));
    }
    Ok(())
}

#[test]
fn profile_and_root_metadata_are_additive() -> Result<()> {
    let mut v = fixture();
    v["profiles"][0]["icon"] = "x".into();
    assert_eq!(verify_addition(&v)?.profile, "zone-and-pack-audit");
    let mut v = fixture();
    v["news"] = json!([]);
    verify_addition(&v)?;
    v["needs"] = json!(["future"]);
    assert!(catalog(&v).is_err());
    Ok(())
}

#[test]
fn future_page_skips_only_its_row() -> Result<()> {
    let mut v = fixture();
    v["sections"][2]["page"] = "packs".into();
    verify_addition(&v)?;
    Ok(())
}

#[test]
fn new_view_uses_standard_controls() -> Result<()> {
    let mut v = fixture();
    v["sections"][3]["view"] = "grid".into();
    let cat = verify_addition(&v)?;
    let rows = cat.sections();
    let skins = rows.iter().find(|r| r.key == "skins").unwrap();
    assert_eq!(
        skins.presentation,
        eq_install::manifest::sections::Presentation::Standard
    );
    assert!(!skins.entries.is_empty());
    Ok(())
}

#[test]
fn future_type_owns_its_package_links_and_files() -> Result<()> {
    for extra in [
        json!({"package":{"url":"x"}}),
        json!({"for":"brewalls"}),
        json!({"for":{"new":1}}),
        json!({}),
    ] {
        let mut v = fixture();
        let mut c = json!({"id":"future","type":"hologram"});
        c.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v["components"].as_array_mut().unwrap().push(c);
        v["files"].as_array_mut().unwrap().push(json!({"component":"future","path":"x/y","size":2,"sha256":"a".repeat(64),"mode":"exec"}));
        verify_addition(&v)?;
    }
    Ok(())
}

#[test]
fn new_file_field_disables_only_its_owner() -> Result<()> {
    let mut v = fixture();
    v["files"][0]["mode"] = "exec".into();
    assert!(
        !verify_addition(&v)?
            .options
            .iter()
            .any(|o| o.id == "brewalls")
    );
    for (key, bad) in [
        ("path", json!("../x")),
        ("size", json!(-1)),
        ("sha256", json!("bad")),
    ] {
        let mut broken = v.clone();
        broken["files"][0][key] = bad;
        assert!(catalog(&broken).is_err());
    }
    Ok(())
}

#[test]
fn titanium_is_local_and_ma_respects_its_pause() -> Result<()> {
    for paused in [true, false] {
        let mut v = fixture();
        v["items"][0]["enabled"] = false.into();
        v["items"][1]["enabled"] = (!paused).into();
        let cat = refresh(&v)?;
        let actions = cat.layout.clients().actions;
        assert_eq!(
            actions,
            [
                ClientAction::Titanium,
                if paused {
                    ClientAction::MaUnavailable("Paused")
                } else {
                    ClientAction::Ma
                }
            ]
        );
    }
    Ok(())
}

#[test]
fn a_paused_ma_client_stays_paused_without_a_readable_play_row() -> Result<()> {
    for change in [
        json!({"needs":["new"]}),
        json!({"page":"home"}),
        json!({"choice":"grid"}),
    ] {
        let mut v = fixture();
        v["items"][1]["enabled"] = false.into();
        let play = v["sections"][0].as_object_mut().unwrap();
        play.extend(change.as_object().unwrap().clone());
        let paused = [
            ClientAction::Titanium,
            ClientAction::MaUnavailable("Paused"),
        ];
        assert_eq!(refresh(&v)?.layout.clients().actions, paused);
    }
    Ok(())
}

#[test]
fn publisher_rejects_unmatched_conditions_and_noncanonical_p99() -> Result<()> {
    for rule in [
        json!({"client":"titanum","hidden":true}),
        json!({"profile":"typo","hidden":true}),
    ] {
        let mut v = fixture();
        v["sections"][0]["when"] = json!([rule]);
        verify_addition(&v)?;
    }
    let mut v = fixture();
    let layer = v["components"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c["type"] == "server_layer")
        .unwrap();
    layer["version"] = 65.into();
    refused_by_publisher(&v)?;
    let doc = Parsed::parse(&serde_json::to_vec(&v)?)?;
    let layers = br#"{"schema":2,"layers":[{"id":"other","future":true,"files":[]}]}"#;
    assert!(eq_install::repair::torrent::catalog::published(&doc, layers).is_err());
    v["components"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"p99-v66","type":"server_layer","server":"p99","version":66}));
    assert!(catalog(&v).is_err());
    Ok(())
}

#[test]
fn missing_sections_do_not_recreate_the_old_layout() -> Result<()> {
    let mut v = fixture();
    v["sections"] = json!([]);
    let cat = catalog(&v)?;
    assert!(cat.sections().is_empty());
    assert!(
        cat.layout
            .clients()
            .actions
            .contains(&ClientAction::Titanium)
    );
    refused_by_publisher(&v)
}

#[test]
fn newest_click_survives_a_new_list() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut app = Launcher::new()?;
    app.catalog = catalog(&fixture())?;
    let at = |c: &Catalog, id: &str| c.options.iter().position(|o| o.id == id).unwrap();
    app.catalog.bind_client(root.path(), true);
    let n = at(&app.catalog, "goods");
    app.catalog.set_extra(n, true);
    app.catalog.bind_client(root.path(), false);
    app.catalog.bind_client(root.path(), true);
    let n = at(&app.catalog, "goods");
    assert!(app.catalog.extras.contains("goods"));
    app.catalog.set_extra(n, false);
    assert!(!app.catalog.extras.contains("goods"));
    let mut v = fixture();
    v["components"][0]["label"] = json!("Changed");
    app.accept_inventory(Bundle::test_only(), catalog(&v)?, None, None)?;
    app.catalog.bind_client(root.path(), true);
    assert!(
        !app.catalog.extras.contains("goods"),
        "an older click came back"
    );
    Ok(())
}

#[test]
fn requirements_are_checked_before_nested_fields() -> Result<()> {
    for (id, field) in [("custom-arrow", "publisher"), ("p99-v64", "package")] {
        let mut v = fixture();
        let item = v["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == id)
            .unwrap();
        item["needs"] = json!(["future"]);
        item[field] = json!({"future":true});
        if id == "p99-v64" {
            let path = "uifiles/default/AboutSIDL.doc";
            item["ui_files"] = json!([path]);
            v["files"].as_array_mut().unwrap().push(json!({
                "component":id, "path":path, "size":1, "sha256":"0".repeat(64)
            }));
        }
        let cat = verify_addition(&v)?;
        assert!(!cat.options.iter().any(|o| o.id == id));
        assert!(Parsed::parse(&cat.bytes)?.into_p99_release().is_none());
    }
    Ok(())
}

#[test]
fn an_unknown_server_file_disables_both_the_profile_and_the_zip() -> Result<()> {
    let mut v = fixture();
    let layer = v["components"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c["type"] == "server_layer")
        .unwrap();
    layer["package"] = json!({"size":123,"sha256":"a".repeat(64),"disable":[],
        "url":"https://www.project1999.com/files/P99FilesV64.zip"});
    let before = Parsed::parse(&serde_json::to_vec(&v)?)?;
    assert!(
        before
            .resolve("p99-v64-graphics", &[])?
            .server_component
            .is_some()
    );
    assert!(before.into_p99_release().is_some());
    let file = v["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|f| f["component"] == "p99-v64")
        .unwrap();
    file["future"] = true.into();
    let cat = verify_addition(&v)?;
    let after = Parsed::parse(&cat.bytes)?;
    assert!(after.resolve("p99-v64-graphics", &[]).is_err());
    assert!(after.into_p99_release().is_none());
    Ok(())
}

#[test]
fn nested_extensions_only_disable_the_affected_choice() -> Result<()> {
    let mut v = fixture();
    v["components"][23]["publisher"]["future"] = true.into();
    assert!(
        !verify_addition(&v)?
            .options
            .iter()
            .any(|o| o.id == "custom-arrow")
    );
    let mut v = fixture();
    v["compositions"] =
        json!([{"archive":"future.s3d","overlays":["better-elementals"],"future":true}]);
    verify_addition(&v)?;
    for (name, value) in [
        ("choice", json!({"variant":"future"})),
        ("when", json!([{"client":["ma"]}])),
    ] {
        let mut v = fixture();
        v["sections"][3][name] = value;
        assert!(
            !verify_addition(&v)?
                .sections()
                .iter()
                .any(|s| s.key == "skins")
        );
    }
    Ok(())
}

#[test]
fn an_unavailable_first_profile_is_never_replaced() -> Result<()> {
    for (key, value, message) in [
        ("enabled", json!(false), "paused"),
        ("needs", json!(["future"]), "newer launcher"),
    ] {
        let mut v = fixture();
        v["components"][1][key] = value;
        let error = Parsed::parse(&serde_json::to_vec(&v)?)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(message), "{error}");
    }
    let mut v = fixture();
    v["profiles"][0]["executable"] = "other".into();
    assert!(catalog(&v).is_err());
    Ok(())
}

#[test]
fn tool_section_controls_order_labels_and_availability() -> Result<()> {
    use eq_install::manifest::v2::Tool;
    let mut v = fixture();
    v["items"][2]["enabled"] = false.into();
    v["items"][3]["label"] = "Loot".into();
    v["sections"][7]["entries"] = json!(["ninjalooter", "proxy"]);
    let parsed = Parsed::parse(&serde_json::to_vec(&v)?)?;
    parsed.check_publication()?;
    let section = parsed.section_data().tools();
    assert_eq!(section.entries[0].tool, Some(Tool::NinjaLooter));
    assert_eq!(section.entries[0].label, "Loot");
    assert_eq!(section.entries[1].unavailable, Some("Paused"));
    v["items"][3]["source"] = "other".into();
    let section = verify_addition(&v)?.layout.tools();
    assert_eq!(section.entries[0].tool, None);
    Ok(())
}

#[test]
fn one_unreadable_member_disables_the_pack_and_its_dependents() -> Result<()> {
    let mut v = fixture();
    let mut other = v["files"][0].clone();
    other["path"] = "maps/packs/brewalls/other.txt".into();
    other["future"] = true.into();
    v["files"].as_array_mut().unwrap().push(other);
    v["components"][3]["requires"] = json!(["brewalls"]);
    let cat = verify_addition(&v)?;
    assert!(
        !cat.options
            .iter()
            .any(|o| matches!(o.id.as_str(), "brewalls" | "skin-duxaui"))
    );
    let selection = cat.selection()?;
    assert!(
        selection
            .excluded
            .contains(&"maps/packs/brewalls/demo.txt".into())
    );
    for key in ["component", "path"] {
        let mut v = fixture();
        v["components"][0]["type"] = "future".into();
        v["files"][0][key] = json!({});
        assert!(catalog(&v).is_err());
    }
    Ok(())
}

fn two_layer_catalog() -> Result<(Parsed, Value)> {
    let v = fixture();
    let doc = Parsed::parse(&serde_json::to_vec(&v)?)?;
    let layer = |id: &str, n: usize| {
        json!({"id":id,"version":"1","torrent":format!("{id}.torrent"),
        "sha256":n.to_string().repeat(64),"infohash":n.to_string().repeat(40),"files":[v["files"][n]]})
    };
    let base = json!({"schema":2,"layers":[layer("brewalls",0),layer("goods",5)]});
    Ok((doc, base))
}

#[test]
fn catalog_metadata_preserves_all_downloads() -> Result<()> {
    use eq_install::repair::torrent::catalog::published;
    let (doc, mut catalog) = two_layer_catalog()?;
    let expected = published(&doc, &serde_json::to_vec(&catalog)?)?;
    catalog["description"] = json!({"en":"Maps"});
    let actual = published(&doc, &serde_json::to_vec(&catalog)?)?;
    assert_eq!(actual.available().len(), 2);
    assert_eq!(actual.available(), expected.available());
    Ok(())
}

#[test]
fn catalog_metadata_must_be_known_for_publication() -> Result<()> {
    use eq_install::repair::torrent::catalog::for_publication;
    let (doc, mut catalog) = two_layer_catalog()?;
    catalog["needs"] = json!([]);
    for_publication(&doc, &serde_json::to_vec(&catalog)?)?;
    catalog["description"] = json!({"en":"Maps"});
    let error = for_publication(&doc, &serde_json::to_vec(&catalog)?).unwrap_err();
    assert!(error.to_string().contains("description"));
    Ok(())
}

#[test]
fn catalog_requirement_applies_to_every_layer() -> Result<()> {
    use eq_install::repair::torrent::catalog::published;
    let (doc, mut catalog) = two_layer_catalog()?;
    catalog["needs"] = json!([]);
    let parsed = published(&doc, &serde_json::to_vec(&catalog)?)?;
    assert_eq!(parsed.available().len(), 2);
    catalog["needs"] = json!(["future"]);
    let error = published(&doc, &serde_json::to_vec(&catalog)?).unwrap_err();
    assert_eq!(error.to_string(), eq_install::manifest::v2::UPGRADE_MESSAGE);
    Ok(())
}

#[test]
fn unknown_catalog_fields_isolate_one_whole_layer() -> Result<()> {
    use eq_install::repair::torrent::catalog::published;
    let (doc, base) = two_layer_catalog()?;
    for pointer in ["/layers/0", "/layers/0/files/0"] {
        let mut c = base.clone();
        c.pointer_mut(pointer).unwrap()["extra"] = true.into();
        let bytes = serde_json::to_vec(&c)?;
        assert!(eq_install::repair::torrent::catalog::for_publication(&doc, &bytes).is_err());
        let catalog = published(&doc, &bytes)?;
        assert_eq!(catalog.available().len(), 1);
        assert_eq!(catalog.available()[0].component, "goods");
        for key in ["component", "path"] {
            let mut broken = c.clone();
            broken["layers"][0]["files"][0][key] = json!(null);
            assert!(published(&doc, &serde_json::to_vec(&broken)?).is_err());
        }
    }
    Ok(())
}
