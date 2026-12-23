//! Publisher references are data only. Schema validation neither authenticates
//! a manifest nor authorizes opening a URL or extracting archive members.
use super::{Manifest, validate_path};
use crate::{Entry, repair::torrent};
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

const PAGES: &[&str] = &[
    "www.eqmaps.info",
    "www.eqinterface.com",
    "www.redguides.com",
    "www.project1999.com",
    "wiki.project1999.com",
    "github.com",
    "drive.google.com",
];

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

fn https(raw: &str) -> Result<Url> {
    ensure!(
        raw.len() <= 2048
            && raw.bytes().all(|b| b.is_ascii_graphic())
            && !raw.contains(['\\', '@', '#', '%']),
        "Unsafe publisher URL"
    );
    let url = Url::parse(raw)?;
    ensure!(
        url.scheme() == "https"
            && url.port().is_none()
            && url.domain().is_some_and(domain)
            && url.as_str() == raw
            && !url.path().contains("//"),
        "Expected canonical public HTTPS URL"
    );
    Ok(url)
}

fn page(raw: &str, domains: &[String]) -> Result<()> {
    let url = https(raw)?;
    let host = url.domain().unwrap();
    ensure!(
        PAGES.contains(&host) || domains.iter().any(|extra| extra == host),
        "Unlisted publisher page domain"
    );
    if let Some(query) = url.query() {
        let key = match (host, url.path()) {
            ("www.eqinterface.com", "/downloads/fileinfo.php") => "id=",
            ("www.project1999.com", "/forums/showthread.php") => "t=",
            _ => anyhow::bail!("Unexpected publisher page query"),
        };
        ensure!(
            query
                .strip_prefix(key)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit())),
            "Expected numeric publisher page ID"
        );
    }
    if let Some((_, ext)) = url
        .path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .rsplit_once('.')
    {
        ensure!(
            matches!(ext, "html" | "htm" | "php" | "aspx" | "wiki")
                || (host == "www.redguides.com"
                    && !ext.is_empty()
                    && ext.bytes().all(|b| b.is_ascii_digit())),
            "Expected a publisher landing page"
        );
    }
    Ok(())
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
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

fn drive_download(query: &str) -> bool {
    let Some((id, rest)) = query
        .strip_prefix("id=")
        .and_then(|q| q.split_once("&export=download&confirm=t"))
    else {
        return false;
    };
    let token = |v: &str| {
        v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    };
    // Some older public shares require the publisher's resource key.
    token(id)
        && match rest.strip_prefix("&resourcekey=") {
            Some(key) => {
                matches!(id.len(), 28 | 33)
                    && key.starts_with("0-")
                    && key.len() == 24
                    && token(key)
            }
            None => rest.is_empty() && id.len() == 33,
        }
}

pub fn validate_graphics_url(raw: &str) -> Result<()> {
    let url = https(raw)?;
    ensure!(
        url.domain() == Some("drive.usercontent.google.com")
            && url.path() == "/download"
            && url.query().is_some_and(drive_download),
        "Expected a direct public Drive file"
    );
    Ok(())
}

fn archive(a: &Archive) -> Result<()> {
    let url = https(&a.url)?;
    let path = url.path();
    // The signed manifest chooses the host. Only the extensionless endpoints
    // need special syntax, including the public Drive query format.
    let direct = match (url.domain().unwrap(), url.query()) {
        (_, None) if path.to_ascii_lowercase().ends_with(".zip") => true,
        ("drive.usercontent.google.com", Some(query)) if path == "/download" => {
            drive_download(query)
        }
        ("codeload.github.com", None) => {
            let parts = path.split('/').collect::<Vec<_>>();
            matches!(parts.as_slice(), ["", owner, repo, "zip", commit]
            if hex(commit,40) && [owner, repo].iter().all(|part| {
                !part.starts_with('.') && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }))
        }
        _ => false,
    };
    ensure!(direct, "Expected a direct HTTPS ZIP source");
    ensure!(
        hex(&a.sha256, 64) && (1..=8u64 << 30).contains(&a.size),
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
    let mut seen = BTreeSet::new();
    ensure!(
        doc.publisher_domains.len() <= 64
            && doc
                .publisher_domains
                .iter()
                .all(|host| domain(host) && seen.insert(host)),
        "Invalid or duplicate publisher domain"
    );
    let mut sources = BTreeMap::new();
    for component in &doc.components {
        let Some(publisher) = &component.publisher else {
            continue;
        };
        page(&publisher.page, &doc.publisher_domains)?;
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
                validate_graphics_url(url)?;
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
            json!({(path):"https://drive.google.com/other"}),
        ] {
            doc["components"][idx]["publisher"]["files"] = bad;
            assert!(parse(&doc).is_err());
        }
        Ok(())
    }

    #[test]
    fn keyed_drive_download_allows_only_a_single_public_key() {
        let url = "id=0123456789012345678901234567&export=download&confirm=t&resourcekey=0-abcdefghijklmnopqrstuv";
        assert!(drive_download(url));
        assert!(!drive_download(url.split("&resourcekey=").next().unwrap()));
        assert!(!drive_download(&url.replace("0-abc", "0-a&c")));
        assert!(!drive_download(&format!(
            "{url}&resourcekey=0-abcdefghijklmnopqrstuv"
        )));
        assert!(!drive_download(&format!("{url}&other=data")));
    }

    #[test]
    fn rustle_sources_use_only_canonical_drive_downloads() -> Result<()> {
        for prefix in ["rustle2", "rustle2.4k"] {
            let mut doc = fixture();
            let record = publisher(&mut doc);
            record["archives"][0]["url"] = json!(
                "https://drive.usercontent.google.com/download?id=123456789012345678901234567890123&export=download&confirm=t"
            );
            record["archives"][0]["strip_prefix"] = json!(prefix);
            record["archives"][0]["destination"] = json!(format!("uifiles/{prefix}"));
            let publisher: Publisher = serde_json::from_value(record.clone())?;
            page(&publisher.page, &[])?;
            assert_eq!(publisher.archives.len(), 1);
            let a = &publisher.archives[0];
            archive(a)?;
            assert_eq!(a.strip_prefix, prefix);
            assert_eq!(a.destination, format!("uifiles/{prefix}"));
            assert!(page(&a.url, &[]).is_err());
            let mut invalid = a.clone();
            for url in [
                a.url
                    .replace("drive.usercontent.google.com", "drive.google.com"),
                a.url.replace(".com/", ".com.example.org/"),
                a.url.replace("/download?", "/download/?"),
                a.url.replace("id=", "id=x"),
                a.url.replace("id=1", "id=/"),
                a.url.replace("id=1", "id=%31"),
                a.url
                    .replace("&export=download&confirm=t", "&confirm=t&export=download"),
                a.url.replace("&confirm=t", ""),
                a.url.replace("confirm=t", "confirm=other"),
                format!("{}&id=1", a.url),
                format!("{}&token=secret", a.url),
            ] {
                invalid.url = url;
                assert!(archive(&invalid).is_err(), "Accepted {}", invalid.url);
            }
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
        assert!(parse(&doc).is_err());
        doc["publisher_domains"] = json!(["publisher.example.org"]);
        assert_eq!(parse(&doc)?.page, "https://publisher.example.org/skins");
        Ok(())
    }

    #[test]
    fn maps_and_graphics_need_explicit_pack_directories() -> Result<()> {
        let mut doc = fixture();
        let mut source = publisher(&mut doc).clone();
        source["page"] = "https://www.redguides.com/community/resources/example.123/".into();
        source["archives"][0]["url"] = "https://www.eqmaps.info/example.zip".into();
        source["archives"][0]["destination"] = "maps/packs/demo".into();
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
            .unwrap()["path"] = "maps/packs/demo/zones.txt".into();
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
        assert!(parse(&doc).is_err());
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
            "https://www.eqinterface.com:8443/a.zip",
            "https://www.eqinterface.com/a.zip#secret",
            "https://www.eqinterface.com/a.zip?token=abc",
            "https://www.eqinterface.com/a/../b.zip",
            "https://www.eqinterface.com/%2e%2e/a.zip",
            "https://www.eqinterface.com/update.exe",
            "https://localhost/test.zip",
            "https://files.local/test.zip",
            "https://files.internal/test.zip",
            "https://files.home.arpa/test.zip",
            "https://[::1]/test.zip",
            "https://127.0.0.1/test.zip",
            "file:///example.zip",
            "javascript:alert(1)",
            "https://codeload.github.com/org/repo/zip/main",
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
            ("redirect", json!(true)),
            ("command", json!("cmd")),
        ] {
            let mut doc = original.clone();
            publisher(&mut doc)["archives"][0][key] = value;
            rejects(&doc);
        }
        for host in [
            "*.example.org",
            "localhost",
            "dev.local",
            "10.0.0.2",
            "[::1]",
            "user@site.org",
        ] {
            let mut doc = original.clone();
            doc["publisher_domains"] = json!([host]);
            rejects(&doc);
        }
        let mut doc = original.clone();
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
