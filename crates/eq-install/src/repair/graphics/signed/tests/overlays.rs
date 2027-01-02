use super::*;
use crate::s3d;

fn entry(path: &str, component: &str, kind: Kind, data: &[u8]) -> Entry {
    Entry {
        path: path.into(),
        component: component.into(),
        kind,
        size: data.len() as u64,
        sha256: sha256(data),
    }
}

// Exercise the full switch, including cache population, compose, independent
// inspection, switching the base, removal, rollback protection and restoration.
#[test]
fn combine_restore_and_detect() -> Result<()> {
    let stock = s3d::tests::fixture(0x61580ac9, false)?;
    let hd = s3d::tests::fixture(u32::MAX, true)?;
    let image = s3d::tests::texture();
    let textures = BTreeMap::from([("clk0401.bmp".to_owned(), image.clone())]);
    let first = s3d::compose(&stock, &textures)?;
    let second = s3d::compose(&hd, &textures)?;
    let archive = "world.s3d";
    let member = entry(
        "graphics/packs/lights/world.s3d/clk0401.bmp",
        "lights",
        Kind::Skin,
        &image,
    );
    let replacement = entry("graphics/packs/hd/world.s3d", "hd", Kind::Skin, &hd);
    let composition = |b: &[u8], out: &[u8]| json!({"archive":archive,"base_sha256":sha256(b),"overlays":["lights"],"size":out.len(),"sha256":sha256(out)});
    let mut doc = json!({
        "schema":2,"revision":"demo","generation":"titanium",
        "profiles":[
            {"id":"native","server":"eqemu","executable":"native","components":["base"],"optional":["hd","lights"]},
            {"id":"legacy","server":"eqemu","executable":"original","components":["base"],"optional":["replacement-world"]}],
        "components":[{"id":"base","type":"content"},{"id":"hd","type":"graphics_pack"},
            {"id":"replacement-world","type":"graphics_replacement","for":"hd","requires":["base"],"overrides":["base"]},
            {"id":"lights","type":"texture_addon"}],
        "files":[entry(archive,"base",Kind::Required,&stock),replacement,member],
        "compositions":[composition(&stock,&first),composition(&hd,&second)]
    });
    for f in doc["files"].as_array_mut().unwrap() {
        f.as_object_mut().unwrap().remove("kind");
    }
    // Pausing a pack, or only its replacement, drops the add-on's recipe for it.
    // The recipe for the stock archive and the rest of the list stay.
    for id in ["hd", "replacement-world"] {
        for (key, value) in [("enabled", json!(false)), ("needs", json!(["new"]))] {
            let mut off = doc.clone();
            off["sections"] =
                json!([{"id":"addons","label":"Add-ons","choice":"many","entries":["lights"]}]);
            let list = off["components"].as_array_mut().unwrap();
            list.iter_mut().find(|c| c["id"] == id).unwrap()[key] = value;
            let mut bytes = serde_json::to_vec(&off)?;
            let found = manifest::resolve(&bytes, "native", &["lights".into()])?;
            assert!(found.files.iter().any(|f| f.component == "lights"));
            // A recipe for bytes that nothing declares is still an error.
            off["compositions"][1]["base_sha256"] = "0".repeat(64).into();
            bytes = serde_json::to_vec(&off)?;
            assert!(manifest::resolve(&bytes, "native", &[]).is_err());
        }
    }
    let bytes = serde_json::to_vec(&doc)?;
    let dir = tempfile::tempdir()?;
    let target = Root::open(dir.path())?;
    let root = &target.path;
    fs::write(root.join(archive), &stock)?;
    let addons = vec!["lights".to_owned()];
    let plan = |pack, ids: &[String], incoming: &[Entry]| -> Result<Plan> {
        Ok(layer_plan(
            root,
            &bytes,
            pack,
            ids,
            Downloads::Missing(incoming),
            &control(),
        )?
        .0)
    };
    let reviewed = plan(None, &addons, std::slice::from_ref(&member))?;
    assert!(!root.join(CACHE).exists());
    let path = root.join(&member.path);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, b"changed")?;
    assert!(apply(&reviewed, &control()).is_err());
    assert_eq!(fs::read(root.join(archive))?, stock);
    fs::write(&path, &image)?;
    apply(&reviewed, &control())?;
    assert_eq!(fs::read(root.join(archive))?, first);
    let found = manifest::detect::packs(root, &bytes, "native", false, &control())?;
    assert!(found.selected.contains("lights"));
    let next = plan(Some("hd"), &addons, std::slice::from_ref(&replacement))?;
    let h = root.join(&replacement.path);
    fs::create_dir_all(h.parent().unwrap())?;
    fs::write(h, &hd)?;
    apply(&next, &control())?;
    let imported = manifest::detect::packs(root, &bytes, "native", false, &control())?;
    assert!(imported.selected.contains("lights") && imported.selected.contains("hd"));
    for id in ["lights", "hd"] {
        let enabled = std::collections::BTreeSet::from([id.to_owned()]);
        let projected = imported.with_imports(
            manifest::resolve(&bytes, "native", &[])?,
            &enabled,
            &Default::default(),
            true,
        );
        assert_eq!(projected.files.len(), 1);
        assert_eq!(projected.files[0].sha256, sha256(&second));
    }
    write_receipt(&target, Some("hd".into()), addons.clone())?;
    assert_eq!(fs::read(root.join(archive))?, second);
    let selected = manifest::resolve(&bytes, "native", &[])?;
    let active = manifest::detect::managed_graphics(root, &bytes, &selected)?;
    assert_eq!(active[archive].sha256, sha256(&second));
    assert!(
        manifest::detect::protect_managed_graphics(root, &bytes, &selected)?
            .files
            .is_empty()
    );
    apply(&plan(Some("hd"), &[], &[])?, &control())?;
    assert_eq!(fs::read(root.join(archive))?, hd);
    apply(&plan(None, &addons, &[])?, &control())?;
    assert_eq!(fs::read(root.join(archive))?, first);
    apply(&plan(None, &[], &[])?, &control())?;
    assert_eq!(fs::read(root.join(archive))?, stock);
    assert_eq!(
        fs::read(root.join(CACHE).join("original").join(archive))?,
        stock
    );
    let mut bad = doc.clone();
    bad["compositions"][0]["sha256"] = json!("0".repeat(64));
    let bad = layer_plan(
        root,
        &serde_json::to_vec(&bad)?,
        None,
        &addons,
        Downloads::Missing(&[]),
        &control(),
    )?
    .0;
    assert!(apply(&bad, &control()).is_err());
    assert_eq!(fs::read(root.join(archive))?, stock);
    fs::write(root.join(archive), b"custom texture")?;
    assert!(plan(None, &addons, &[]).is_err());
    assert_eq!(fs::read(root.join(archive))?, b"custom texture");
    Ok(())
}
