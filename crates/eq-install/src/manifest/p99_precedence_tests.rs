use super::{resolve, texture_changes};
use anyhow::Result;
use serde_json::{Value, json, to_vec};

fn preset() -> Value {
    let mut doc: Value =
        serde_json::from_slice(include_bytes!("../../../../fixtures/graphics-demo.json")).unwrap();
    doc["profiles"][1]["server"] = json!("p99");
    doc["profiles"][1]["components"] = json!(["base", "p99-v73"]);
    doc["components"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"p99-v73","type":"server_layer","server":"p99","version":73}));
    let mut patch = doc["files"][0].clone();
    patch["component"] = json!("p99-v73");
    patch["sha256"] = json!("a".repeat(64));
    doc["files"].as_array_mut().unwrap().push(patch);
    doc
}

#[test]
fn server_wins_stock_and_pack_in_any_order() -> Result<()> {
    let mut doc = preset();
    for i in [0, 1] {
        let mut extra = doc["files"][i].clone();
        extra["path"] = json!("untouched.s3d");
        doc["files"].as_array_mut().unwrap().push(extra);
    }
    for force in [false, true] {
        if force {
            for field in ["requires", "overrides"] {
                doc["components"][3][field] = json!(["base", "p99-v73"]);
            }
        }
        for _ in 0..2 {
            let raw = to_vec(&doc)?;
            for extras in [vec![], vec!["legacy-bright".into()]] {
                let files = resolve(&raw, "legacy", &extras)?.files;
                assert_eq!(files.len(), 2);
                assert_eq!(files[0].component, "p99-v73");
                assert_eq!(files[0].sha256, "a".repeat(64));
                assert_eq!(
                    files[1].component,
                    if extras.is_empty() {
                        "base"
                    } else {
                        "legacy-bright"
                    }
                );
                let switches = texture_changes(&raw, "legacy", &extras)?;
                assert_eq!(switches.len(), 1);
                // The inventory retains the replacement ID. The switch uses
                // the declared pack as cache owner for exactly those bytes.
                let mut expected = files[1].clone();
                if !extras.is_empty() {
                    expected.component = "bright".into();
                }
                assert_eq!(switches[0].desired, expected);
            }
            doc["files"].as_array_mut().unwrap().reverse();
            doc["components"].as_array_mut().unwrap().reverse();
            doc["profiles"][1]["components"]
                .as_array_mut()
                .unwrap()
                .reverse();
        }
    }
    Ok(())
}

#[test]
fn optional_server_beats_other_explicit_packs_on_the_primary_profile() -> Result<()> {
    let mut doc = preset();
    doc["profiles"][1]["server"] = json!("eqemu");
    doc["profiles"][1]["components"] = json!(["base"]);
    doc["profiles"][1]["optional"] = json!(["legacy-bright", "p99-v73"]);
    doc["sections"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"content","label":"Content","choice":"many","entries":["p99-v73"]}));
    let raw = to_vec(&doc)?;
    let mut extras = ["legacy-bright".into(), "p99-v73".into()];
    for _ in 0..2 {
        let selected = resolve(&raw, "legacy", &extras)?;
        assert_eq!(selected.files[0].component, "p99-v73");
        assert!(texture_changes(&raw, "legacy", &extras)?.is_empty());
        extras.reverse();
    }
    let pack = resolve(&raw, "legacy", &["legacy-bright".into()])?;
    assert_eq!(pack.files[0].component, "legacy-bright");
    Ok(())
}

#[test]
fn non_graphics_layers_cannot_displace_the_patch() -> Result<()> {
    let mut doc = preset();
    doc["components"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"addon","type":"content","requires":["base","p99-v73"],"overrides":["base","p99-v73"]}));
    doc["profiles"][1]["optional"] = json!(["addon"]);
    doc["sections"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"content","label":"Content","choice":"many","entries":["addon"]}));
    let mut extra = doc["files"][0].clone();
    extra["component"] = json!("addon");
    doc["files"].as_array_mut().unwrap().push(extra);
    let extras = ["addon".into()];
    assert_eq!(
        resolve(&to_vec(&doc)?, "legacy", &extras)?.files[0].component,
        "p99-v73"
    );
    doc["profiles"][1]["server"] = json!("eqemu");
    assert_eq!(
        resolve(&to_vec(&doc)?, "legacy", &extras)?.files[0].component,
        "addon"
    );
    doc["profiles"][1]["server"] = json!("p99");
    doc["profiles"][1]["components"] = json!(["base"]);
    assert_eq!(
        resolve(&to_vec(&doc)?, "legacy", &extras)?.files[0].component,
        "addon"
    );
    Ok(())
}

#[test]
fn ambiguous_or_unsafe_contributors_are_rejected() -> Result<()> {
    for (pointer, value) in [
        ("/files/6/path", json!("EXAMPLE.dds")),
        ("/files/6/component", json!("missing")),
        ("/files/6/sha256", json!("bad")),
        ("/components/5/type", json!("graphics_pack")),
        ("/components/3/overrides", json!([])),
    ] {
        let mut doc = preset();
        *doc.pointer_mut(pointer).unwrap() = value;
        assert!(
            resolve(&to_vec(&doc)?, "legacy", &["legacy-bright".into()]).is_err(),
            "{pointer}"
        );
    }
    let mut doc = preset();
    assert!(
        resolve(
            &to_vec(&doc)?,
            "legacy",
            &["legacy-bright".into(), "legacy-dark".into()]
        )
        .is_err()
    );
    doc["components"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"p99-v74","type":"server_layer","server":"p99","version":74}));
    doc["profiles"][1]["components"] = json!(["p99-v73", "p99-v74", "base"]);
    assert!(resolve(&to_vec(&doc)?, "legacy", &[]).is_err());
    assert!(texture_changes(&to_vec(&doc)?, "legacy", &[]).is_err());
    for id in [
        "p99-v073",
        "p99-v+73",
        "p99-v73-alt",
        "p99-v0",
        "p99-v",
        "p99-v4294967296",
    ] {
        assert!(!super::canonical_server_id(id, 73));
    }
    Ok(())
}
