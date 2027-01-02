//! Read-only index of independently published repair layers. Authenticate
//! the **entire** JSON document before calling [parse]. The per-layer hashes
//! inside it cannot establish trust in the catalog itself. No torrent is
//! generated, modified, read from the network, or written here.
use super::{eligible, validate};
use crate::{Entry, manifest::validate_path, trust::sha256};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalDocument {
    schema: u32,
    layers: Vec<Published<Entry>>,
}

#[derive(Deserialize)]
struct SignedDocument {
    schema: u32,
    layers: Vec<serde_json::Value>,
    #[serde(flatten)]
    extensions: crate::manifest::v2::Extensions,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Published<T> {
    id: String,
    version: String,
    torrent: String,
    sha256: String,
    infohash: String,
    files: Vec<T>,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    layers: Vec<Layer>,
    files: Vec<Entry>,
}

#[derive(Clone, Debug)]
pub struct Layer {
    id: String,
    version: String,
    torrent: String,
    sha256: String,
    infohash: String,
    range: Range<usize>,
}

impl Layer {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    /// A single validated filename relative to the trusted release directory.
    pub fn torrent(&self) -> &str {
        &self.torrent
    }
    pub fn infohash(&self) -> &str {
        &self.infohash
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Verify the complete published metainfo. Hand these same bytes to
    /// the engine for format and piece validation, without reopening a path.
    pub fn verify(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_BYTES,
            "Invalid torrent size"
        );
        ensure!(
            sha256(bytes) == self.sha256,
            "Torrent SHA-256 mismatch for {}",
            self.id
        );
        Ok(())
    }
}

#[derive(Debug)]
pub struct Group<'a> {
    pub layer: &'a Layer,
    /// Exactly the requested files, in the producer's canonical order.
    pub files: Vec<Entry>,
}

impl Group<'_> {
    pub fn requests(&self) -> Vec<(&str, u64)> {
        self.files
            .iter()
            .map(|file| (file.path.as_str(), file.size))
            .collect()
    }
}

impl Catalog {
    pub fn available(&self) -> &[Entry] {
        &self.files
    }

    /// Group only approved [super::Plan::additions]. Never expand a partial
    /// request to an entire layer or quietly omit an unmatched entry.
    pub fn group(&self, additions: &[Entry]) -> Result<Vec<Group<'_>>> {
        let mut wanted = HashMap::new();
        for file in additions {
            ensure!(
                wanted.insert(file.path.as_str(), file).is_none(),
                "Duplicate repair request"
            );
        }
        let mut groups = Vec::new();
        for layer in &self.layers {
            let mut files = Vec::new();
            for published in &self.files[layer.range.clone()] {
                if let Some(request) = wanted.remove(published.path.as_str()) {
                    ensure!(
                        published.kind == request.kind
                            && published.size == request.size
                            && published.sha256 == request.sha256,
                        "Approved file does not match the published layer"
                    );
                    files.push(request.clone());
                }
            }
            if !files.is_empty() {
                groups.push(Group { layer, files });
            }
        }
        ensure!(wanted.is_empty(), "Approved file missing from the catalog");
        Ok(groups)
    }
}

fn token(value: &str, version: bool) -> bool {
    value.len() <= 64
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || b"-_".contains(&b)
                || (version && (b.is_ascii_uppercase() || b == b'.'))
        })
}

fn digest(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Parse a previously authenticated schema-1 catalog. A file may belong to
/// exactly one layer, including across case-insensitive installations.
pub fn parse(bytes: &[u8]) -> Result<Catalog> {
    ensure!(bytes.len() <= MAX_BYTES, "Oversized repair catalog");
    let doc: LocalDocument = serde_json::from_slice(bytes).context("Invalid repair catalog")?;
    ensure!(
        doc.schema == 1 && (1..=256).contains(&doc.layers.len()),
        "Unsupported catalog schema or layer count"
    );
    assemble(doc.layers)
}

/// Bind the signed catalog directly to the typed, validated manifest.
/// Layer membership cannot supply a file kind or alter a signed path.
pub fn published(manifest: &crate::manifest::Parsed, bytes: &[u8]) -> Result<Catalog> {
    read_published(manifest, bytes, false)
}

/// A publisher must understand the whole catalog, including future extensions.
pub fn for_publication(manifest: &crate::manifest::Parsed, bytes: &[u8]) -> Result<Catalog> {
    read_published(manifest, bytes, true)
}

fn read_published(
    manifest: &crate::manifest::Parsed,
    bytes: &[u8],
    strict: bool,
) -> Result<Catalog> {
    use crate::manifest::v2::{File, Unsupported};
    ensure!(bytes.len() <= MAX_BYTES, "Oversized repair catalog");
    serde_json::from_slice::<crate::manifest::v2::Unique>(bytes)?;
    let doc: SignedDocument = serde_json::from_slice(bytes).context(Unsupported)?;
    ensure!(
        doc.schema == 2 && doc.extensions.needs.is_empty(),
        Unsupported
    );
    ensure!(
        !strict || doc.extensions.extra.is_empty(),
        "Unknown catalog fields: {}",
        doc.extensions
            .extra
            .into_keys()
            .collect::<Vec<_>>()
            .join(", ")
    );
    ensure!((1..=256).contains(&doc.layers.len()), "Invalid layer count");
    manifest.check_download_owners()?;
    let entries = manifest.inventory();
    let mut layers = Vec::new();
    for mut raw in doc.layers {
        let mut unsupported = raw.as_object().context("Invalid layer")?.keys().any(|k| {
            !matches!(
                k.as_str(),
                "id" | "version" | "torrent" | "sha256" | "infohash" | "files"
            )
        });
        let members = raw["files"].take();
        let mut files = vec![];
        let mut unavailable = false;
        for member in members.as_array().context("Missing layer members")? {
            let id = member["component"].as_str().context("Missing file owner")?;
            ensure!(manifest.known_owner(id), "Unknown catalog component");
            ensure!(
                member["path"].as_str().is_some_and(|s| !s.is_empty()),
                "Missing file path"
            );
            if manifest.unavailable(id) {
                unavailable = true;
                continue;
            }
            let f = File::deserialize(member)?;
            unsupported |= !f.extra.is_empty();
            let e = entries
                .get(&(f.component.as_str(), f.path.as_str()))
                .context("Unknown catalog entry")?;
            ensure!(
                e.size == f.size && e.sha256 == f.sha256,
                "Catalog file differs from manifest"
            );
            files.push((*e).clone());
        }
        if unsupported {
            ensure!(
                !strict,
                "Unsupported catalog metadata on layer {}",
                raw["id"]
            );
            continue;
        }
        if unavailable {
            continue;
        }
        raw["files"] = serde_json::json!([]);
        let layer: Published<Entry> = serde_json::from_value(raw)?;
        layers.push(Published {
            id: layer.id,
            version: layer.version,
            torrent: layer.torrent,
            sha256: layer.sha256,
            infohash: layer.infohash,
            files,
        });
    }
    assemble(layers)
}

fn assemble(published: Vec<Published<Entry>>) -> Result<Catalog> {
    let mut layers = Vec::<Layer>::new();
    let mut files = Vec::new();
    let mut infohashes = HashSet::new();
    let mut hashes = HashSet::new();
    for item in published {
        ensure!(
            token(&item.id, false) && token(&item.version, true),
            "Invalid layer ID or version"
        );
        validate_path(&item.id)?;
        ensure!(
            layers.last().is_none_or(|prev| prev.id < item.id),
            "Unsorted or duplicate layer ID"
        );
        ensure!(
            item.torrent == format!("{}.torrent", item.id),
            "Invalid layer torrent filename"
        );
        ensure!(
            digest(&item.infohash, 40)
                && digest(&item.sha256, 64)
                && infohashes.insert(item.infohash.clone())
                && hashes.insert(item.sha256.clone()),
            "Invalid or duplicate torrent digest"
        );
        ensure!(
            item.files.len() <= 100_000
                && item
                    .files
                    .windows(2)
                    .all(|pair| pair[0].path < pair[1].path),
            "Oversized or unsorted layer"
        );
        let mut size = 0_u64;
        let start = files.len();
        for file in item.files {
            ensure!(
                !file.component.is_empty()
                    && file
                        .component
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && eligible(&file),
                "Unsupported layer asset"
            );
            size = size.checked_add(file.size).context("Layer size overflow")?;
            files.push(file);
        }
        ensure!(size > 0, "Empty torrent layer");
        layers.push(Layer {
            id: item.id,
            version: item.version,
            torrent: item.torrent,
            sha256: item.sha256,
            infohash: item.infohash,
            range: start..files.len(),
        });
    }
    // Also catches aliases of directories and file/directory collisions
    // across layers. Use exactly the same checks as direct preview callers.
    validate(&files, || Ok(()))?;
    Ok(Catalog { layers, files })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;
    use serde_json::{Value, json};

    fn asset(path: &str, kind: Kind) -> Entry {
        Entry {
            path: path.into(),
            kind,
            component: "demo".into(),
            sha256: "a".repeat(64),
            size: 3,
        }
    }

    fn fixture() -> Value {
        json!({"schema":1,"layers":[
            {"id":"base","version":"2","torrent":"base.torrent",
             "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
             "infohash":"1".repeat(40),"files":[asset("base.dat",Kind::Required),asset("core.dat",Kind::Required)]},
            {"id":"maps","version":"1","torrent":"maps.torrent",
             "sha256":"2".repeat(64),"infohash":"3".repeat(40),
             "files":[asset("maps/demo.txt",Kind::Map),asset("maps/packs/test/demo_1.txt",Kind::Map)]},
            {"id":"skins","version":"v1.0","torrent":"skins.torrent",
             "sha256":"4".repeat(64),"infohash":"5".repeat(40),
             "files":[asset("graphics/packs/high/demo.dds",Kind::Skin),asset("uifiles/demo/demo.xml",Kind::Skin)]}
        ]})
    }

    #[test]
    fn group_only_approved_subsets_in_published_order() -> Result<()> {
        let catalog = parse(&serde_json::to_vec(&fixture())?)?;
        let approved = [
            catalog.available()[3].clone(),
            catalog.available()[1].clone(),
        ];
        let groups = catalog.group(&approved)?;
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].layer.id(), "base");
        assert_eq!(groups[0].layer.torrent(), "base.torrent");
        assert_eq!(groups[0].requests(), [("core.dat", 3)]);
        assert_eq!(groups[1].layer.id(), "maps");
        assert_eq!(groups[1].requests(), [("maps/packs/test/demo_1.txt", 3)]);
        assert!(catalog.group(&[])?.is_empty());
        groups[0].layer.verify(b"abc")?;
        assert!(groups[0].layer.verify(b"abd").is_err());
        assert!(groups[1].layer.verify(b"abc").is_err());
        Ok(())
    }

    #[test]
    fn never_drop_or_substitute_invalid_requests() -> Result<()> {
        let catalog = parse(&serde_json::to_vec(&fixture())?)?;
        let valid = &catalog.available()[0];
        for change in [
            asset("unknown.dat", Kind::Required),
            asset("Core.dat", Kind::Required),
            asset("core.dat", Kind::Map),
            Entry {
                size: 4,
                ..catalog.available()[1].clone()
            },
            Entry {
                sha256: "b".repeat(64),
                ..catalog.available()[1].clone()
            },
            valid.clone(),
        ] {
            assert!(catalog.group(&[valid.clone(), change]).is_err());
        }
        Ok(())
    }

    #[test]
    fn malformed_catalog_or_overlapping_layers_are_rejected() {
        for (key, value) in [
            ("/schema", json!(2)),
            ("/layers/0/version", json!("")),
            ("/layers/1/id", json!("base")),
            ("/layers/1/torrent", json!("../maps.torrent")),
            ("/layers/0/infohash", json!("xyz")),
            ("/layers/0/sha256", json!("A".repeat(64))),
            ("/layers/1/files", json!([])),
            (
                "/layers/2/files/0",
                json!(asset("BASE.dat", Kind::Required)),
            ),
            (
                "/layers/2/files/0",
                json!(asset("base.dat/file.dat", Kind::Required)),
            ),
            ("/layers/0/files/0/path", json!("../a.dat")),
        ] {
            let mut doc = fixture();
            *doc.pointer_mut(key).unwrap() = value;
            assert!(parse(&serde_json::to_vec(&doc).unwrap()).is_err(), "{key}");
        }
        let mut unknown = fixture();
        unknown["layers"][0]["url"] = json!("unexpected");
        assert!(parse(&serde_json::to_vec(&unknown).unwrap()).is_err());
    }

    #[test]
    fn selected_data_only_in_published_pack_layouts() {
        for (path, kind) in [
            ("maps/notes.backup.txt", Kind::Map),
            ("maps/file.txt", Kind::Required),
            ("maps/packs/-a/file.txt", Kind::Map),
            ("graphics/packs/pack/payload.exe", Kind::Skin),
            ("graphics/pack/file.dds", Kind::Skin),
            ("uifiles/test/settings.xml", Kind::Skin),
            ("uifiles/other/credentials.xml", Kind::Skin),
            ("uifiles/custom.xml", Kind::Skin),
            ("uifiles/custom/payload.dll", Kind::Skin),
            ("Titanium.stock/data.s3d", Kind::Required),
            ("private/password.dat", Kind::Required),
            ("eqhost.txt", Kind::Required),
            ("eqhosts.txt", Kind::Required),
            ("login-servers.txt", Kind::Required),
            ("eqlog_example_blue.txt", Kind::Required),
            ("settings.txt", Kind::Required),
            ("logs/test_chr.txt", Kind::Required),
            ("abc/zone_chr.txt", Kind::Required),
            ("custom.xml", Kind::Required),
        ] {
            assert!(!eligible(&asset(path, kind)), "{path}");
        }
        for path in [
            "uifiles/rustle2/player_window.tga",
            "uifiles/rustle2.4k/player_window.tga",
            "uifiles/other/player_window.tga",
            "uifiles/other/player_window.xml",
        ] {
            assert!(eligible(&asset(path, Kind::Skin)));
        }
        for path in [
            "bazaar_EnvironmentEmitters.txt",
            "acrylia_chr.txt",
            "bazaar_assets.txt",
            "spells_us.txt",
            "new_game_data.txt",
            "user_assets.txt",
        ] {
            assert!(eligible(&asset(path, Kind::Required)));
        }
        assert!(eligible(&asset("Graphics/Packs/HD/demo.DDS", Kind::Skin)));
    }
}
