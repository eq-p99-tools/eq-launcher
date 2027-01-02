//! A named cursor is an optional cached source. No manifest path here
//! authorizes writes to individual installed UI skins.
use super::{Entry, Kind, Manifest, p99_version, validate_path, validate_publisher_url};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};

/// Check the cursor cache path, kind and size only. The caller still needs
/// to authenticate the manifest and verify the exact published bytes.
pub fn is_cursor(file: &Entry) -> bool {
    let Some((id, leaf)) = file
        .path
        .strip_prefix("cursors/")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    file.kind == Kind::Skin
        && (1..=1 << 20).contains(&file.size)
        && id == file.component
        && crate::packs::validate_pack_id(id).is_ok()
        && validate_path(leaf).is_ok()
        && leaf.strip_suffix(".cur").is_some_and(|stem| {
            stem.starts_with(|c: char| c.is_ascii_alphanumeric())
                && stem
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

/// Return cursor entries and publisher URLs from a validated manifest.
pub fn cursor_sources(json: &[u8]) -> Result<Vec<(Entry, String)>> {
    let doc = Manifest::parse(json)?;
    doc.files
        .into_iter()
        .filter(is_cursor)
        .map(|file| {
            let url = doc
                .components
                .iter()
                .find(|c| c.id == file.component)
                .and_then(|c| c.publisher.as_ref())
                .and_then(|p| p.files.get(&file.path))
                .context("Missing cursor download")?;
            Ok((file, url.clone()))
        })
        .collect()
}

pub(super) fn validate(doc: &Manifest) -> Result<BTreeSet<String>> {
    let mut files = BTreeMap::new();
    for file in &doc.files {
        if file
            .path
            .split('/')
            .next()
            .is_some_and(|dir| dir.eq_ignore_ascii_case("cursors"))
        {
            ensure!(
                is_cursor(file) && files.insert(file.component.as_str(), file).is_none(),
                "Expected one cursor per pack at cursors/<pack>/<name>.cur"
            );
        }
    }
    if files.is_empty() {
        return Ok(BTreeSet::new());
    }
    ensure!(
        doc.files
            .iter()
            .all(|f| !files.contains_key(f.component.as_str()) || is_cursor(f)),
        "Cursor packs may only contain their cursor file"
    );
    for c in &doc.components {
        ensure!(
            !c.requires.iter().any(|id| files.contains_key(id.as_str())),
            "A cursor cannot be selected as a dependency"
        );
        let Some(file) = files.get(c.id.as_str()) else {
            continue;
        };
        ensure!(
            !c.graphics
                && !c.overlay
                && !c.default
                && !p99_version(&c.id)
                && c.requires.is_empty()
                && c.overrides.is_empty()
                && c.map_for.is_none()
                && doc.profiles.iter().all(|p| !p.components.contains(&c.id))
                && doc.profiles.iter().any(|p| p.optional.contains(&c.id)),
            "Cursor {} must be a separate optional pack",
            c.id
        );
        let publisher = c.publisher.as_ref().context("Missing cursor download")?;
        ensure!(
            publisher.archives.is_empty() && publisher.files.len() == 1,
            "Expected a single cursor download"
        );
        validate_publisher_url(
            publisher
                .files
                .get(&file.path)
                .context("Missing cursor file URL")?,
        )?;
    }
    Ok(files.into_keys().map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Control, manifest};
    use serde_json::{Value, json};

    const URL: &str = "https://drive.usercontent.google.com/download?id=123456789012345678901234567890123&export=download&confirm=t";

    fn fixture() -> Value {
        let mut doc = json!({
            "schema":2, "generation":"titanium","revision":"test",
            "profiles":[{"id":"native","server":"eqemu","executable":"native",
                "components":["base"],"optional":["first","second"]}],
            "components":[{"id":"base","type":"content"}],
            "files":[{"path":"zone.s3d","component":"base","size":1,"sha256":"a".repeat(64)}]
        });
        for id in ["first", "second"] {
            let path = format!("cursors/{id}/arrow.cur");
            doc["components"].as_array_mut().unwrap().push(json!({
                "id":id,"type":"cursor","publisher":{"page":"https://drive.google.com/file/d/example/view","files":{(path.clone()):URL}}
            }));
            doc["files"].as_array_mut().unwrap().push(json!({
                "path":path,"component":id,"size":3,
                "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            }));
        }
        doc
    }

    #[test]
    fn cursor_choice_is_explicit_and_exclusive_even_with_both_downloads_cached() -> Result<()> {
        let data = serde_json::to_vec(&fixture())?;
        let options = manifest::choices(&data, "native")?;
        assert_eq!(options.len(), 2);
        assert!(
            options
                .iter()
                .all(|o| o.cursor && !o.graphics && !o.default)
        );
        assert!(manifest::resolve(&data, "native", &["first".into(), "second".into()]).is_err());
        let root = tempfile::tempdir()?;
        for option in options {
            let selected = manifest::resolve(&data, "native", &[option.id])?;
            let entry = selected.files.iter().find(|e| is_cursor(e)).unwrap();
            let path = root.path().join(&entry.path);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, b"abc")?;
        }
        let control = Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        };
        for ma in [false, true] {
            let detected = manifest::detect::packs(root.path(), &data, "native", ma, &control)?;
            assert!(detected.selected.is_empty());
        }
        Ok(())
    }

    #[test]
    fn cursor_links_can_switch_between_direct_and_drive_sources() -> Result<()> {
        let mut doc = fixture();
        let direct = "https://cursors.example.org/files/01%20Normal%20select.cur";
        let set = |doc: &mut Value, url: &str| {
            doc["components"][1]["publisher"]["files"]["cursors/first/arrow.cur"] = json!(url);
        };
        doc["components"][1]["publisher"]["page"] = json!("https://artist.example.org/art/1");
        for url in [direct, URL] {
            set(&mut doc, url);
            Manifest::parse(&serde_json::to_vec(&doc)?)?;
        }
        for url in [
            "http://cursors.example.org/arrow.cur",
            "https://user@cursors.example.org/arrow.cur",
            "https://cursors.example.org/../arrow.cur",
            "https://127.0.0.1/arrow.cur",
        ] {
            set(&mut doc, url);
            assert!(
                Manifest::parse(&serde_json::to_vec(&doc)?).is_err(),
                "{url}"
            );
        }
        Ok(())
    }

    #[test]
    fn cursor_rejects_ambiguous_sources_unsafe_paths_and_implicit_enabling() {
        let parse = |doc: &Value| Manifest::parse(&serde_json::to_vec(doc).unwrap());
        for (ptr, value) in [
            ("/components/1/default", json!(true)),
            ("/components/1/graphics", json!(true)),
            ("/components/1/overlay", json!(true)),
            ("/components/1/requires", json!(["base"])),
            ("/components/0/requires", json!(["first"])),
            ("/components/1/publisher", Value::Null),
            (
                "/components/1/publisher/files",
                json!({"cursors/first/other.cur":URL}),
            ),
            (
                "/components/1/publisher/files",
                json!({"cursors/first/arrow.cur":"file:///arrow.cur"}),
            ),
            ("/files/1/size", json!(0)),
            ("/files/1/size", json!(1048577)),
            ("/files/1/kind", json!("required")),
        ] {
            let mut doc = fixture();
            let (parent, key) = ptr.rsplit_once('/').unwrap();
            doc.pointer_mut(parent).unwrap()[key] = value;
            assert!(parse(&doc).is_err(), "accepted {ptr}");
        }
        let mut doc = fixture();
        doc["files"][1]["size"] = json!(1048576);
        assert!(parse(&doc).is_ok());
        for path in ["cursors/first/other.cur", "uifiles/custom/arrow.cur"] {
            let mut more = doc.clone();
            let mut other = more["files"][1].clone();
            other["path"] = json!(path);
            more["files"].as_array_mut().unwrap().push(other);
            assert!(parse(&more).is_err(), "accepted {path}");
        }
        for leaf in [
            "sub/icon.cur",
            "icon.exe",
            "../icon.cur",
            "con.cur",
            ".cur",
            "x:bad.cur",
            "trailing.cur.",
        ] {
            let mut bad = doc.clone();
            let path = format!("cursors/first/{leaf}");
            bad["files"][1]["path"] = json!(path);
            bad["components"][1]["publisher"]["files"] = json!({(path):URL});
            assert!(parse(&bad).is_err(), "accepted {leaf}");
        }
    }
}
