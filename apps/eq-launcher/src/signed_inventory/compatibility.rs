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
    let row = app.session.client_section.unwrap();
    assert!(row.actions.contains(&ClientAction::Titanium));
    let mut cat = app.catalog;
    cat.bind_client(root.path(), false);
    assert!(cat.client.is_some(), "{:?}", cat.conflict);
    let layout = cat.layout.as_ref().unwrap();
    let rows = layout.sections(&cat.options, &cat.profile, cat.section_client());
    assert!(
        rows.iter()
            .any(|r| r.key == "content" && !r.entries.is_empty())
    );
    let maps = rows.iter().find(|r| r.key == "map-packs").unwrap();
    if !cat.options.iter().any(|c| c.id == "brewalls") {
        assert!(!cat.extras.contains("brewalls"));
        assert!(
            cat.remembered
                .values()
                .all(|clicks| !clicks.contains_key("brewalls"))
        );
    }
    let goods = *maps
        .entries
        .iter()
        .find(|&&n| cat.options[n].id == "goods")
        .unwrap();
    cat.set_extra(goods, true);
    let files = cat
        .selection()?
        .files
        .into_iter()
        .filter(|f| f.component == "goods")
        .collect::<Vec<_>>();
    assert!(!files.is_empty());
    let mut layers = vec![];
    for (n, id) in ["future", "goods"].iter().enumerate() {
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
    let rows =
        cat.layout
            .as_ref()
            .unwrap()
            .sections(&cat.options, &cat.profile, cat.section_client());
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
    refresh(&v)?;
    refused_by_publisher(&v)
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
    assert!(
        !cat.layout
            .as_ref()
            .unwrap()
            .sections(&cat.options, &cat.profile, cat.section_client())
            .iter()
            .any(|r| r.key == "skins")
    );
    Ok(())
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
