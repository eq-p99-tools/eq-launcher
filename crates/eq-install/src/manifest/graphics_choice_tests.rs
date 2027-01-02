use super::{resolve, single_graphics};
use serde_json::{Value, json};

const DEMO: &[u8] = include_bytes!("../../../../fixtures/graphics-demo.json");

#[test]
fn executable_controls_selection_mode() {
    assert!(single_graphics(DEMO, "legacy").unwrap());
    assert!(!single_graphics(DEMO, "native").unwrap());
    assert!(single_graphics(DEMO, "unknown").is_err());
    assert!(resolve(DEMO, "native", &["bright".into(), "dark".into()]).is_ok());
    assert!(resolve(DEMO, "legacy", &[]).is_ok());
    let one = "legacy-dark".to_string();
    assert!(resolve(DEMO, "legacy", &[one.clone(), one]).is_ok());
}

#[test]
fn original_rejects_distinct_packs_even_on_disjoint_paths() {
    let mut doc: Value = serde_json::from_slice(DEMO).unwrap();
    let files = doc["files"].as_array_mut().unwrap();
    let mut base = files
        .iter()
        .find(|f| f["component"] == "base")
        .unwrap()
        .clone();
    let dark = files
        .iter_mut()
        .find(|f| f["component"] == "legacy-dark")
        .unwrap();
    dark["path"] = json!("other.dds");
    base["path"] = dark["path"].clone();
    files.push(base);

    let disjoint = serde_json::to_vec(&doc).unwrap();
    for id in ["legacy-bright", "legacy-dark"] {
        assert!(resolve(&disjoint, "legacy", &[id.into()]).is_ok());
    }
    let both = ["legacy-dark".into(), "legacy-bright".into()];
    let error = resolve(&disjoint, "legacy", &both).unwrap_err().to_string();
    for detail in ["one graphics pack", "EQ Classic HD", "Highres 4X HD"] {
        assert!(error.contains(detail), "{error}");
    }
    let switch = super::texture_changes(&disjoint, "legacy", &["legacy-dark".into()]).unwrap();
    assert_eq!(switch.len(), 2);
    assert_eq!(switch[0].desired, switch[0].original);
    assert_eq!(switch[1].desired.component, "dark");

    let components = doc["components"].as_array_mut().unwrap();
    let bright = components
        .iter_mut()
        .find(|c| c["id"] == "legacy-bright")
        .unwrap();
    bright["requires"] = json!(["base", "legacy-dark"]);
    let implicit = serde_json::to_vec(&doc).unwrap();
    let error = resolve(&implicit, "legacy", &["legacy-bright".into()]).unwrap_err();
    assert!(error.to_string().contains("one graphics pack"));
}

#[test]
fn overlapping_original_packs_still_report_the_specific_file() {
    let both = ["legacy-bright".into(), "legacy-dark".into()];
    let error = resolve(DEMO, "legacy", &both).unwrap_err().to_string();
    for detail in ["EQ Classic HD", "Highres 4X HD", "example.dds"] {
        assert!(error.contains(detail), "{error}");
    }
}
