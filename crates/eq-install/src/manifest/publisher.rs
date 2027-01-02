//! Publisher references are data only. Schema validation neither authenticates
//! a manifest nor authorizes opening a URL or extracting archive members.
use super::{Manifest, validate_path};
use crate::{Entry, repair::torrent, trust::valid_pin};
use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Publisher {
    pub page: String,
    #[serde(default)]
    pub archives: Vec<Archive>,
    /// Exact signed pack path to public download URL for loose S3D or cursor files.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

impl Publisher {
    pub fn downloadable(&self) -> bool {
        !self.archives.is_empty() || !self.files.is_empty()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Archive {
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub strip_prefix: String,
    pub destination: String,
}

fn domain(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && !part.starts_with("xn--")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
        && host.rsplit_once('.').is_some_and(|(_, tld)| {
            tld.len() >= 2
                && tld.bytes().all(|c| c.is_ascii_lowercase())
                && !matches!(
                    tld,
                    "localhost"
                        | "local"
                        | "internal"
                        | "lan"
                        | "home"
                        | "arpa"
                        | "onion"
                        | "test"
                        | "example"
                        | "invalid"
                )
        })
}

/// The signed manifest determines the publisher, download URL and expected
/// bytes. File type and destination come from the entry, never the URL.
pub(crate) fn validate_publisher_url(raw: &str) -> Result<()> {
    let url = Url::parse(raw)?;
    ensure!(
        url.scheme() == "https"
            && url.domain().is_some_and(domain)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.as_str() == raw,
        "Expected a public HTTPS URL without credentials or a fragment"
    );
    Ok(())
}

impl Archive {
    /// A ZIP can unpack at the pack root, or supply flat texture files
    /// for one named S3D directory inside a graphics pack.
    pub fn covers(&self, entry: &Entry) -> bool {
        destination(entry).is_ok_and(|root| {
            self.destination == root || texture_folder(entry, root) == Some(&self.destination)
        })
    }

    /// Recheck the URL and archive pin immediately before use.
    pub fn validate(&self) -> Result<()> {
        archive(self)
    }
}

fn archive(a: &Archive) -> Result<()> {
    validate_publisher_url(&a.url)?;
    ensure!(
        valid_pin(&a.sha256) && (1..=8u64 << 30).contains(&a.size),
        "Invalid publisher ZIP pin"
    );
    if !a.strip_prefix.is_empty() {
        validate_path(&a.strip_prefix)?;
        ensure!(
            a.strip_prefix.len() <= 1024
                && a.strip_prefix.split('/').all(|part| !part.starts_with('.')),
            "Invalid ZIP folder prefix"
        );
    }
    validate_path(&a.destination)?;
    Ok(())
}

fn destination(entry: &Entry) -> Result<&str> {
    ensure!(torrent::eligible(entry), "Unsafe publisher file");
    let path = entry.path.as_str();
    let prefix = ["uifiles/", "maps/packs/", "graphics/packs/"]
        .into_iter()
        .find(|prefix| path.starts_with(prefix))
        .context("Expected a separate pack folder")?;
    let (folder, _) = path[prefix.len()..]
        .split_once('/')
        .context("Missing pack file")?;
    crate::packs::validate_pack_id(folder)?;
    ensure!(
        prefix != "uifiles/" || !folder.eq_ignore_ascii_case("default"),
        "Refusing default UI replacement"
    );
    Ok(&path[..prefix.len() + folder.len()])
}

fn texture_folder<'a>(entry: &'a Entry, root: &str) -> Option<&'a str> {
    let (folder, name) = entry.path.rsplit_once('/')?;
    let archive = folder.strip_prefix(root)?.strip_prefix('/')?;
    (root.strip_prefix("graphics/packs/")? == entry.component
        && !archive.contains('/')
        && archive.ends_with(".s3d")
        && archive.len() > 4
        && matches!(
            name.to_ascii_lowercase().rsplit_once('.'),
            Some((_, "bmp" | "dds"))
        ))
    .then_some(folder)
}

pub(super) fn validate(doc: &Manifest) -> Result<()> {
    let mut sources = BTreeMap::new();
    for component in &doc.components {
        let Some(publisher) = &component.publisher else {
            continue;
        };
        validate_publisher_url(&publisher.page)?;
        if doc.cursors.contains(&component.id) {
            // The one exact file and its URL were checked in cursors::validate.
            continue;
        }
        if !publisher.files.is_empty() {
            ensure!(
                component.graphics
                    && publisher.archives.is_empty()
                    && publisher.files.len() <= 2048,
                "Expected a standalone graphics file list"
            );
            let prefix = format!("graphics/packs/{}/", component.id);
            let mut urls = BTreeSet::new();
            for file in doc.files.iter().filter(|f| f.component == component.id) {
                let url = publisher
                    .files
                    .get(&file.path)
                    .context("Missing graphics file URL")?;
                validate_publisher_url(url)?;
                ensure!(
                    file.kind == crate::Kind::Skin
                        && file
                            .path
                            .strip_prefix(&prefix)
                            .is_some_and(|name| !name.contains('/')
                                && name.to_ascii_lowercase().ends_with(".s3d"))
                        && (1..=512 << 20).contains(&file.size)
                        && urls.insert(url),
                    "Invalid graphics file mapping"
                );
            }
            ensure!(
                urls.len() == publisher.files.len(),
                "Unowned graphics file URL"
            );
        }
        if publisher.archives.is_empty() {
            continue;
        }
        ensure!(publisher.archives.len() <= 16, "Too many publisher ZIPs");
        let mut urls = BTreeSet::new();
        let mut folders = BTreeMap::new();
        for a in &publisher.archives {
            archive(a)?;
            ensure!(urls.insert(&a.url), "Duplicate publisher ZIP");
            folders.insert(a.destination.as_str(), false);
        }
        sources.insert(component.id.as_str(), (component.overlay, folders));
    }
    if !sources.is_empty() {
        for file in &doc.files {
            if let Some((overlay, folders)) = sources.get_mut(file.component.as_str()) {
                let root = destination(file)?;
                let folder = if *overlay && !folders.contains_key(root) {
                    texture_folder(file, root).context("Expected an S3D texture folder")?
                } else {
                    root
                };
                *folders
                    .get_mut(folder)
                    .context("Publisher mapping does not cover component")? = true;
            }
        }
        ensure!(
            sources
                .values()
                .all(|(_, folders)| folders.values().all(|used| *used)),
            "Unowned publisher destination"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn fixture() -> Value {
        let mut doc: Value =
            serde_json::from_slice(include_bytes!("../../../../fixtures/demo.json")).unwrap();
        let skin = doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == "skin-rustle")
            .unwrap();
        skin["publisher"] = json!({
            "page":"https://www.eqinterface.com/downloads/fileinfo.php?id=1234",
            "archives":[{
                "url":"https://www.eqinterface.com/example.zip","size":123,"sha256":"a".repeat(64),
                "strip_prefix":"Example's UI","destination":"uifiles/demo-rustle"
            }]
        });
        doc
    }

    fn publisher(doc: &mut Value) -> &mut Value {
        &mut doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == "skin-rustle")
            .unwrap()["publisher"]
    }

    fn parse(doc: &Value) -> Result<Publisher> {
        let bytes = serde_json::to_vec(doc)?;
        Ok(super::super::choices(&bytes, "classic")?
            .into_iter()
            .find(|choice| choice.id == "skin-rustle")
            .unwrap()
            .publisher
            .unwrap())
    }

    #[test]
    fn loose_graphics_require_exact_signed_ownership() -> Result<()> {
        let mut doc = fixture();
        let file = doc["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["component"] == "eq-classic-hd")
            .unwrap();
        let path = "graphics/packs/eq-classic-hd/demo.s3d";
        file["path"] = path.into();
        let url = "https://drive.usercontent.google.com/download?id=123456789012345678901234567890123&export=download&confirm=t";
        let idx = doc["components"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c["id"] == "eq-classic-hd")
            .unwrap();
        doc["components"][idx]["publisher"] =
            json!({"page":"https://drive.google.com/drive/folders/demo","files":{(path):url}});
        parse(&doc)?;
        for bad in [
            json!({"other.s3d":url}),
            json!({(path):url, "other.s3d":url}),
            json!({(path):"http://drive.google.com/other"}),
        ] {
            doc["components"][idx]["publisher"]["files"] = bad;
            assert!(parse(&doc).is_err());
        }
        Ok(())
    }

    #[test]
    fn signed_sources_are_independent_of_hosts_and_url_spelling() -> Result<()> {
        let mut doc = fixture();
        publisher(&mut doc)["page"] = json!("https://artist.example.org/about?pack=2");
        for url in [
            "https://cdn.example.org/files/01%20Normal%20select.cur",
            "https://cdn.example.org:8443/get?id=42&revision=1",
            "https://drive.usercontent.google.com/download?id=short&export=download",
            "https://codeload.github.com/example/art/zip/main",
        ] {
            publisher(&mut doc)["archives"][0]["url"] = json!(url);
            let pack = parse(&doc)?;
            assert_eq!(pack.archives[0].url, url);
            pack.archives[0].validate()?;
        }
        Ok(())
    }

    #[test]
    fn independent_sources_and_page_only_choices() -> Result<()> {
        let mut doc = fixture();
        let mut second = publisher(&mut doc)["archives"][0].clone();
        second["url"] = format!(
            "https://codeload.github.com/example/pack/zip/{}",
            "b".repeat(40)
        )
        .into();
        second["strip_prefix"] = "".into();
        publisher(&mut doc)["archives"]
            .as_array_mut()
            .unwrap()
            .push(second);
        let parsed = parse(&doc)?;
        assert_eq!(parsed.archives.len(), 2);
        assert_eq!(parsed.archives[0].destination, "uifiles/demo-rustle");
        assert_eq!(parsed.archives[1].strip_prefix, "");
        for url in [
            "https://drive.google.com/file/d/example/view",
            "https://drive.google.com/drive/folders/123456789012345678901234567890123",
            "https://wiki.project1999.com/Example_UI",
            "https://www.project1999.com/forums/archive/index.php/t-123.html",
        ] {
            *publisher(&mut doc) = json!({"page":url});
            assert!(parse(&doc)?.archives.is_empty());
        }
        *publisher(&mut doc) = json!({"page":"https://publisher.example.org/skins"});
        assert_eq!(parse(&doc)?.page, "https://publisher.example.org/skins");
        Ok(())
    }

    #[test]
    fn maps_and_graphics_need_explicit_pack_directories() -> Result<()> {
        let mut doc = fixture();
        let mut source = publisher(&mut doc).clone();
        source["page"] = "https://www.redguides.com/community/resources/example.123/".into();
        source["archives"][0]["url"] = "https://www.eqmaps.info/example.zip".into();
        source["archives"][0]["destination"] = "maps/packs/maps".into();
        doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == "maps")
            .unwrap()["stock"] = false.into();
        doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == "maps")
            .unwrap()["publisher"] = source.clone();
        assert!(parse(&doc).is_err());
        doc["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["component"] == "maps")
            .unwrap()["path"] = "maps/packs/maps/zones.txt".into();
        source["archives"][0]["destination"] = "graphics/packs/eq-classic-hd".into();
        doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == "eq-classic-hd")
            .unwrap()["publisher"] = source;
        parse(&doc)?;
        Ok(())
    }

    #[test]
    fn archive_hosts_are_independent_of_landing_pages() -> Result<()> {
        let mut doc = fixture();
        let url = "https://assets.example.org/downloads/pack.zip";
        publisher(&mut doc)["archives"][0]["url"] = url.into();
        let archive = &parse(&doc)?.archives[0];
        assert_eq!(archive.url, url);
        archive.validate()?;
        publisher(&mut doc)["page"] = "https://assets.example.org/downloads/".into();
        parse(&doc)?;
        Ok(())
    }

    #[test]
    fn unselected_sources_cannot_smuggle_urls_paths_or_unpinned_files() {
        let original = fixture();
        let rejects = |doc: &Value| {
            assert!(
                super::super::resolve(&serde_json::to_vec(doc).unwrap(), "classic", &[]).is_err()
            )
        };
        for bad in [
            "http://www.eqinterface.com/a.zip",
            "https://user@www.eqinterface.com/a.zip",
            "https://www.eqinterface.com/a.zip#secret",
            "https://www.eqinterface.com/a/../b.zip",
            "https://www.eqinterface.com/%2e%2e/a.zip",
            "https://localhost/test.zip",
            "https://files.local/test.zip",
            "https://files.internal/test.zip",
            "https://files.home.arpa/test.zip",
            "https://[::1]/test.zip",
            "https://127.0.0.1/test.zip",
            "file:///example.zip",
            "javascript:alert(1)",
        ] {
            for field in ["/page", "/archives/0/url"] {
                let mut doc = original.clone();
                *publisher(&mut doc).pointer_mut(field).unwrap() = bad.into();
                rejects(&doc);
            }
        }
        for (key, value) in [
            ("size", json!(0)),
            ("sha256", json!("A".repeat(64))),
            ("strip_prefix", json!("../file")),
            ("strip_prefix", json!("a\\b")),
            ("strip_prefix", json!("/root")),
            ("destination", json!("uifiles/other")),
            ("destination", json!("../uifiles/demo-rustle")),
            ("destination", json!("uifiles")),
        ] {
            let mut doc = original.clone();
            publisher(&mut doc)["archives"][0][key] = value;
            rejects(&doc);
        }
        let mut doc = original.clone();
        // Unknown archive instructions disable the whole source, even if
        // the user explicitly requests it. Other choices stay available.
        for (key, value) in [("redirect", json!(true)), ("command", json!("cmd"))] {
            let mut changed = original.clone();
            publisher(&mut changed)["archives"][0][key] = value;
            let bytes = serde_json::to_vec(&changed).unwrap();
            let parsed = super::super::Parsed::parse(&bytes).unwrap();
            assert!(parsed.check_publication().is_err());
            assert!(super::super::resolve(&bytes, "classic", &[]).is_ok());
            assert!(super::super::resolve(&bytes, "classic", &["skin-rustle".into()]).is_err());
        }
        let duplicate = publisher(&mut doc)["archives"][0].clone();
        publisher(&mut doc)["archives"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        rejects(&doc);
        let mut doc = original;
        let file = doc["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|file| file["component"] == "skin-rustle")
            .unwrap();
        file["path"] = "uifiles/demo-rustle/install.exe".into();
        rejects(&doc);
    }
}
