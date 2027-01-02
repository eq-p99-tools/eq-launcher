//! Read-only suggestions for an existing installation. Matches are never
//! permission to switch packs, replace files, or create backup receipts.
use super::{Entry, Kind, Manifest, Selection};
use crate::{Control, Fingerprint, State, repair::Root, scan};
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic::Ordering,
};

#[derive(Debug, Default)]
pub struct Detected {
    pub selected: BTreeSet<String>,
    /// Primary choice ID to Titanium paths, including missing or changed
    /// members. These are inspection expectations, not download locations.
    pub projected: BTreeMap<String, Vec<Entry>>,
    /// A named pack and its loose counterpart can both be present on MA.
    named_copies: BTreeSet<String>,
    pub ambiguous: bool,
}

impl Detected {
    /// A managed switch owns the loose files. A separate named installation
    /// should still be detected on MA if it passed its own threshold.
    pub fn discard_loose_graphics(&mut self) {
        for id in self.projected.keys() {
            if !self.named_copies.contains(id) {
                self.selected.remove(id);
            }
        }
        self.projected.clear();
    }

    /// Imported files are read-only projections of signed components. Never
    /// offer stock replacements for these paths or infer a missing cache.
    pub fn with_imports(
        &self,
        mut selection: Selection,
        enabled: &BTreeSet<String>,
        explicit: &BTreeSet<String>,
        inspect: bool,
    ) -> Selection {
        if self.projected.is_empty() {
            return selection;
        }
        // A base and multiple add-ons can own the same observed archive.
        // Keep it visible while any of those choices remains selected.
        let mut paths = BTreeMap::new();
        for (id, files) in &self.projected {
            for file in files {
                let row = paths
                    .entry(file.path.to_ascii_lowercase())
                    .or_insert((false, file));
                row.0 |= enabled.contains(id);
            }
        }
        selection.files.retain(|e| {
            if selection.server_component.as_ref() == Some(&e.component) {
                paths.remove(&e.path.to_ascii_lowercase());
                return true;
            }
            if paths.contains_key(&e.path.to_ascii_lowercase()) {
                return false;
            }
            !self.projected.contains_key(&e.component)
                || self.named_copies.contains(&e.component)
                || explicit.contains(&e.component)
        });
        selection
            .excluded
            .retain(|p| !paths.contains_key(&p.to_ascii_lowercase()));
        for (included, file) in paths.into_values() {
            if inspect && included {
                selection.files.push(file.clone());
            } else {
                selection.excluded.push(file.path.clone());
            }
        }
        selection.files.sort_by(|a, b| a.path.cmp(&b.path));
        selection.excluded.sort();
        selection
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    Direct,
    Maps,
    Graphics,
}

struct Candidate {
    id: String,
    location: Location,
    files: Vec<Entry>,
}

fn candidates(doc: &Manifest, profile: &str, ma: bool) -> Result<Vec<Candidate>> {
    let primary = doc.profile(profile)?;
    let graphics: BTreeSet<_> = doc
        .components
        .iter()
        .filter(|c| c.graphics)
        .map(|c| c.id.as_str())
        .collect();
    let mut groups = BTreeMap::<&str, Vec<Entry>>::new();
    for file in &doc.files {
        groups
            .entry(&file.component)
            .or_default()
            .push(file.clone());
    }
    let mut result = Vec::new();
    for id in &primary.optional {
        // The cache records a download, never consent to change a UI skin.
        if doc.cursors.contains(id) {
            continue;
        }
        if graphics.contains(id.as_str()) {
            // Both clients can point at a folder modified by a pre-launcher
            // texture pack. Only MA also checks independent named copies.
            if let Some(legacy) = doc.replacement(id)
                && graphics.contains(legacy.as_str())
                && doc
                    .profiles
                    .iter()
                    .any(|p| p.single_graphics() && p.optional.contains(&legacy))
                && let Some(files) = groups.remove(legacy.as_str())
            {
                result.push(Candidate {
                    id: id.clone(),
                    location: Location::Graphics,
                    files,
                });
            }
            if !ma {
                continue;
            }
        }
        let Some(mut files) = groups.remove(id.as_str()) else {
            continue;
        };
        let location = if !ma && files.iter().all(|f| f.kind == Kind::Map) {
            // Stock maps are implicit on Titanium. Only named packs get
            // projected, never the stock map leaves gated by zone selection.
            let prefix = format!("maps/packs/{id}/");
            if !files.iter().any(|f| f.path.starts_with(&prefix)) {
                continue;
            }
            for file in &mut files {
                let Some(name) = file.path.strip_prefix(&prefix) else {
                    anyhow::bail!("Mixed map destinations for {id}");
                };
                crate::packs::parse_filename(name)?;
                file.path = format!("maps/{name}");
            }
            Location::Maps
        } else {
            Location::Direct
        };
        result.push(Candidate {
            id: id.clone(),
            location,
            files,
        });
    }
    Ok(result)
}

// Round 90% up to the next whole file. A three-file component needs all three.
fn allowed_misses(files: &[Entry]) -> usize {
    files.len() / 10
}

// Reject missing packs before hashing. For example, a partial Highres
// directory can contain several GiB and still fall far short of 90%.
fn plausible(root: &Root, files: &[Entry], control: &Control<'_>) -> Result<bool> {
    plausible_with(root, files, control, &[])
}

fn plausible_with(
    root: &Root,
    files: &[Entry],
    control: &Control<'_>,
    recipes: &[super::Composition],
) -> Result<bool> {
    let mut misses = 0;
    for file in files {
        ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
        if !matches!(root.size(file, false), Ok(Some(n)) if n == file.size ||
           recipes.iter().any(|r|r.archive==file.path && r.base_sha256==file.sha256 && (r.size==n || r.imports.iter().any(|i|i.size==n))))
        {
            misses += 1;
            if misses > allowed_misses(files) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn key(path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        path.to_ascii_lowercase()
    } else {
        path.to_owned()
    }
}

// Scan each destination once. For an overlapping path a mismatch against
// one choice supplies the actual digest to compare with all the others.
fn observe<'a>(
    root: &Path,
    doc: &Manifest,
    files: impl Iterator<Item = &'a Entry>,
    control: &Control<'_>,
) -> Result<BTreeMap<String, Fingerprint>> {
    let mut expected = BTreeMap::new();
    for file in files {
        if !scan::local_setting(&file.path) {
            expected.entry(key(&file.path)).or_insert(file);
        }
    }
    if expected.is_empty() {
        return Ok(BTreeMap::new());
    }
    let query = Selection {
        server_component: None,
        generation: doc.generation.clone(),
        revision: doc.revision.clone(),
        files: expected.values().copied().cloned().collect(),
        excluded: vec![],
    };
    // Use the raw inspection path so a local receipt cannot substitute its
    // own hashes for the signed ones identifying a component.
    let report = scan::inspect_staged(root, &query, control)?;
    let mut observed = BTreeMap::new();
    for finding in report.findings {
        if finding.state == State::Verified {
            let name = key(&finding.path);
            let file = expected[&name];
            observed.insert(
                name,
                Fingerprint {
                    size: file.size,
                    sha256: file.sha256.clone(),
                },
            );
        } else if let Some(actual) = finding.actual {
            observed.insert(key(&finding.path), actual);
        }
    }
    Ok(observed)
}

fn detected(files: &[Entry], matches: impl Fn(&Entry) -> bool) -> bool {
    !files.is_empty()
        && files.iter().filter(|e| matches(e)).count() >= files.len() - allowed_misses(files)
}

// Standalone previews lack a reviewed selection. Use the same threshold
// and whole-layer comparison as the Files & packs scan.
fn matches_layer(
    root: &Root,
    doc: &Manifest,
    files: &[Entry],
    control: &Control<'_>,
) -> Result<bool> {
    if !plausible(root, files, control)? {
        return Ok(false);
    }
    let observed = observe(&root.path, doc, files.iter(), control)?;
    Ok(detected(files, |f| {
        observed
            .get(&key(&f.path))
            .is_some_and(|a| a.size == f.size && a.sha256 == f.sha256)
    }))
}

pub(crate) fn installed_server(
    root: &Root,
    json: &[u8],
    control: &Control<'_>,
) -> Result<Option<String>> {
    let doc = Manifest::parse(json)?;
    let mut found = None;
    for id in doc
        .profiles
        .iter()
        .filter_map(|p| {
            p.components
                .iter()
                .find(|id| doc.server_layer(id))
                .map(String::as_str)
        })
        .collect::<BTreeSet<_>>()
    {
        let files: Vec<_> = doc
            .files
            .iter()
            .filter(|e| e.component == id)
            .cloned()
            .collect();
        if matches_layer(root, &doc, &files, control)? {
            ensure!(found.is_none(), "Multiple installed server layers");
            found = Some(id.to_owned());
        }
    }
    Ok(found)
}

/// Read the receipt after a switch, even when the folder is shared with MA.
/// It can name a signed projection for inspection and prevent stock repairs.
/// It cannot supply paths, hashes or permission to install replacements.
pub(crate) fn managed_graphics(
    root: &Path,
    json: &[u8],
    selected: &Selection,
) -> Result<BTreeMap<String, Entry>> {
    let Ok(pack) = crate::repair::graphics::active_pack(root) else {
        return Ok(BTreeMap::new());
    };
    let overlays = crate::repair::graphics::active_overlays(root).unwrap_or_default();
    if pack.is_none() && overlays.is_empty() {
        return Ok(BTreeMap::new());
    }
    let doc = Manifest::parse(json)?;
    let mut active = if let Some(id) = pack {
        managed_base(&doc, selected, &id)?
    } else {
        BTreeMap::new()
    };
    if !overlays.is_empty()
        && doc.generation == selected.generation
        && doc.revision == selected.revision
    {
        for stock in selected
            .files
            .iter()
            .filter(|f| f.kind == Kind::Required && !doc.server_layer(&f.component))
        {
            let base = active.get(&stock.path).unwrap_or(stock);
            let mut ids: BTreeSet<_> = BTreeSet::new();
            for r in doc.compositions.iter().filter(|r| r.archive == stock.path) {
                ids.extend(r.overlays.iter().filter(|id| overlays.contains(id)));
            }
            if let Some(r) = doc.compositions.iter().find(|r| {
                r.archive == stock.path
                    && r.base_sha256 == base.sha256
                    && r.overlays.iter().eq(ids.iter().copied())
            }) {
                active.insert(stock.path.clone(), r.entry());
            }
        }
    }
    Ok(active)
}

fn managed_base(doc: &Manifest, selected: &Selection, id: &str) -> Result<BTreeMap<String, Entry>> {
    let Some(legacy) = doc.replacement(id) else {
        return Ok(BTreeMap::new());
    };
    let Some(graphics) = doc.components.iter().find(|c| c.graphics && c.id == legacy) else {
        return Ok(BTreeMap::new());
    };
    if doc.generation != selected.generation
        || doc.revision != selected.revision
        || !doc
            .profiles
            .iter()
            .any(|p| p.single_graphics() && p.optional.contains(&legacy))
    {
        return Ok(BTreeMap::new());
    }
    // Preserve selection scope, imported projections and P99's ownership.
    // A named cache file is always inspected and repaired independently.
    let mut stock: BTreeSet<_> = selected
        .files
        .iter()
        .filter(|e| {
            e.kind == Kind::Required
                && matches!(
                    doc.layout.roles.get(&e.component),
                    Some(super::sections::EntryType::Content)
                )
                && !e.path.contains('/')
                && e.path.ends_with(".s3d")
        })
        .map(|e| e.path.as_str())
        .collect();
    // Some originals belong only to the Titanium graphics inventory.
    // A managed switch installed those too. Include their projection for
    // inspection without pulling deselected zone files into the scan.
    let primary: BTreeSet<_> = doc
        .profiles
        .iter()
        .filter(|p| p.executable == "native")
        .flat_map(|p| p.components.iter().chain(&p.optional))
        .collect();
    let excluded: BTreeSet<_> = selected.excluded.iter().map(String::as_str).collect();
    stock.extend(
        doc.files
            .iter()
            .filter(|f| {
                f.kind == Kind::Required
                    && !f.path.contains('/')
                    && f.path.ends_with(".s3d")
                    && excluded.contains(f.path.as_str())
                    && graphics.overrides.contains(&f.component)
                    && !primary.contains(&f.component)
                    && !doc.server_layer(&f.component)
            })
            .map(|e| e.path.as_str()),
    );
    Ok(doc
        .files
        .iter()
        .filter(|e| {
            e.component == legacy && e.kind == Kind::Required && stock.contains(e.path.as_str())
        })
        .map(|e| (e.path.clone(), e.clone()))
        .collect())
}

/// Drop only loose destinations from stock proposals. Never copy entries
/// from the display projection into a writable selection.
pub(crate) fn protect_managed_graphics<'a>(
    root: &Path,
    json: &[u8],
    selected: &'a Selection,
) -> Result<std::borrow::Cow<'a, Selection>> {
    let active = managed_graphics(root, json, selected)?;
    if active.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(selected));
    }
    let mut filtered = selected.clone();
    filtered.files.retain(|e| {
        if active.contains_key(&e.path) {
            filtered.excluded.push(e.path.clone());
            false
        } else {
            true
        }
    });
    Ok(std::borrow::Cow::Owned(filtered))
}

/// Identify optional components using their own paths, sizes and SHA-256
/// hashes only. Call on a worker with a verified catalog and an idle tree.
pub fn packs(
    root: &Path,
    json: &[u8],
    profile: &str,
    ma: bool,
    control: &Control<'_>,
) -> Result<Detected> {
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    let doc = Manifest::parse(json)?;
    let root = Root::open(root)?;
    let unmanaged = matches!(crate::repair::graphics::active_pack(&root.path), Ok(None))
        && matches!(crate::repair::graphics::active_overlays(&root.path), Ok(ids) if ids.is_empty())
        && matches!(crate::repair::graphics::pending(&root.path), Ok(p) if p.is_empty());
    let mut result = Detected::default();
    let mut options = Vec::new();
    // Remove shadowed destinations before both the cheap size check and
    // the final match count. Named pack folders keep their full scope.
    let mut server_paths = BTreeSet::new();
    let candidates = candidates(&doc, profile, ma)?;
    for server in candidates.iter().filter(|o| doc.server_layer(&o.id)) {
        if matches_layer(&root, &doc, &server.files, control)? {
            server_paths.extend(server.files.iter().map(|e| key(&e.path)));
            result.selected.insert(server.id.clone());
        }
    }
    for mut option in candidates {
        if doc.server_layer(&option.id) {
            continue;
        }
        option
            .files
            .retain(|e| !server_paths.contains(&key(&e.path)));
        if option.location == Location::Graphics && !unmanaged {
            continue;
        }
        let recipes = if option.location == Location::Graphics {
            doc.compositions.as_slice()
        } else {
            &[]
        };
        if plausible_with(&root, &option.files, control, recipes)? {
            options.push(option);
        }
    }
    // A recognized imported build is evidence only for these exact archive
    // bytes. It never grants permission to write or creates a stock backup.
    let mut imports = Vec::new();
    for recipe in &doc.compositions {
        if !unmanaged || server_paths.contains(&key(&recipe.archive)) {
            continue;
        }
        for mut entry in
            std::iter::once(recipe.entry()).chain(recipe.imports.iter().map(|fp| Entry {
                size: fp.size,
                sha256: fp.sha256.clone(),
                ..recipe.entry()
            }))
        {
            entry.component = recipe.overlays[0].clone();
            if plausible(&root, std::slice::from_ref(&entry), control)? {
                imports.push((recipe, entry));
            }
        }
    }
    let files = options
        .iter()
        .flat_map(|o| &o.files)
        .chain(imports.iter().map(|(_, e)| e));
    let observed = observe(&root.path, &doc, files, control)?;
    root.check()?;
    let matches = |f: &Entry| {
        observed
            .get(&key(&f.path))
            .is_some_and(|a| a.size == f.size && a.sha256 == f.sha256)
    };
    for option in options.iter().filter(|o| o.location == Location::Direct) {
        if detected(&option.files, matches) {
            result.selected.insert(option.id.clone());
        }
    }
    let mut embedded = BTreeMap::<&String, Vec<Entry>>::new();
    for (recipe, entry) in imports.iter().filter(|(_, f)| matches(f)) {
        for id in &recipe.overlays {
            if doc.profile(profile)?.optional.contains(id) {
                embedded.entry(id).or_default().push(entry.clone());
            }
        }
        for option in options
            .iter_mut()
            .filter(|o| o.location == Location::Graphics)
        {
            for f in &mut option.files {
                if f.path == recipe.archive && f.sha256 == recipe.base_sha256 {
                    *f = entry.clone();
                }
            }
        }
    }
    for (id, files) in embedded {
        let expected = doc
            .files
            .iter()
            .filter(|e| &e.component == id)
            .map(|e| super::overlays::member(e).map(|(path, _)| path))
            .collect::<Result<BTreeSet<_>>>()?;
        if expected
            .iter()
            .all(|path| server_paths.contains(&key(path)) || files.iter().any(|e| e.path == *path))
        {
            if !result.selected.insert(id.clone()) {
                result.named_copies.insert(id.clone());
            }
            result.projected.insert(id.clone(), files);
        }
    }
    for location in [Location::Maps, Location::Graphics] {
        let mut hits = options
            .iter()
            .filter(|o| o.location == location && detected(&o.files, matches));
        let Some(pack) = hits.next() else { continue };
        if hits.next().is_some() {
            result.ambiguous = true;
            continue;
        }
        if !result.selected.insert(pack.id.clone()) {
            result.named_copies.insert(pack.id.clone());
        }
        result.projected.insert(pack.id.clone(), pack.files.clone());
    }
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::sha256;
    use serde_json::json;
    use std::{fs, sync::atomic::AtomicBool};

    fn file(id: &str, path: &str, _kind: Kind, bytes: &[u8]) -> serde_json::Value {
        json!({"component":id,"path":path,"size":bytes.len(),"sha256":sha256(bytes)})
    }

    #[test]
    fn only_visible_loose_files_count_after_server_detection() -> Result<()> {
        let mut doc: serde_json::Value = serde_json::from_slice(&fixture()?)?;
        let root = tempfile::tempdir()?;
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        doc["components"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"p99-v91","type":"server_layer","server":"p99","version":91}));
        doc["profiles"][0]["optional"]
            .as_array_mut()
            .unwrap()
            .push(json!("p99-v91"));
        let entries = doc["files"].as_array_mut().unwrap();
        for i in 0..10 {
            let path = format!("asset{i}.s3d");
            entries.push(json!(file("kunark", &path, Kind::Required, b"stock")));
            entries.push(json!(file("p99-v91", &path, Kind::Required, b"patch")));
            entries.push(json!(file(
                "hd",
                &format!("graphics/packs/hd/{path}"),
                Kind::Skin,
                b"hd"
            )));
            if i < 9 {
                fs::write(root.path().join(path), b"patch")?;
            }
        }
        let bytes = serde_json::to_vec(&doc)?;
        fs::write(root.path().join("zone.s3d"), b"hd")?;
        for ma in [true, false] {
            let found = packs(root.path(), &bytes, "primary", ma, &control)?;
            assert!(found.selected.contains("p99-v91"));
            assert_eq!(found.projected["hd"].len(), 1);
            assert_eq!(found.projected["hd"][0].path, "zone.s3d");
        }
        fs::remove_file(root.path().join("asset0.s3d"))?;
        let found = packs(root.path(), &bytes, "primary", false, &control)?;
        assert!(!found.selected.contains("p99-v91"));
        assert!(!found.selected.contains("hd"));
        Ok(())
    }

    fn fixture() -> Result<Vec<u8>> {
        let mut files = vec![
            file("classic", "classic.s3d", Kind::Required, b"base"),
            file("luclin", "moon.s3d", Kind::Required, b"moon"),
            file("kunark", "zone.s3d", Kind::Required, b"zone"),
            file("atlas", "maps/packs/atlas/zone.txt", Kind::Map, b"maps"),
            file("other", "maps/packs/other/zone.txt", Kind::Map, b"diff"),
            file("originals", "maps/zone.txt", Kind::Map, b"orig"),
            file("hd", "graphics/packs/hd/zone.s3d", Kind::Skin, b"hd"),
            file("legacy-hd", "zone.s3d", Kind::Required, b"hd"),
            file(
                "sharp",
                "graphics/packs/sharp/classic.s3d",
                Kind::Skin,
                b"sharp",
            ),
            file("legacy-sharp", "classic.s3d", Kind::Required, b"sharp"),
        ];
        for name in ["one.s3d", "two.s3d", "three.s3d"] {
            files.push(file("extra", name, Kind::Required, b"set"));
        }
        for i in 0..20 {
            files.push(file(
                "base",
                &format!("base{i}.dds"),
                Kind::Required,
                b"base",
            ));
            files.push(file(
                "dependency",
                &format!("dep{i}.dds"),
                Kind::Required,
                b"dep",
            ));
            files.push(file(
                "ui",
                &format!("uifiles/ui/{i}.xml"),
                Kind::Skin,
                b"ui",
            ));
        }
        Ok(serde_json::to_vec(&json!({
            "schema":2, "revision":"test", "generation":"titanium",
            "profiles":[
                {"id":"primary", "server":"eqemu", "executable":"native", "components":["classic","base"],
                 "optional":["kunark","luclin","atlas","other","originals","hd","sharp","ui","extra"]},
                {"id":"original", "server":"eqemu", "executable":"original",
                 "components":["classic","kunark"], "optional":["legacy-hd","legacy-sharp"]}
            ],
            "components":[
                {"id":"classic","type":"content"},{"id":"kunark","type":"content"},{"id":"luclin","type":"content"},{"id":"ui","type":"ui_skin","requires":["dependency"]},{"id":"atlas","type":"map_pack"},
                {"id":"other","type":"map_pack"},{"id":"originals","type":"map_pack","stock":true},{"id":"base","type":"content"},{"id":"extra","type":"content"},{"id":"dependency","type":"content"},
                {"id":"hd","type":"graphics_pack"},{"id":"sharp","type":"graphics_pack"},
                {"id":"legacy-hd","type":"graphics_replacement","for":"hd","requires":["kunark"],"overrides":["kunark"]},
                {"id":"legacy-sharp","type":"graphics_replacement","for":"sharp","requires":["classic"],"overrides":["classic"]}
            ],
            "files":files
        }))?)
    }

    fn read(root: &Path, ma: bool) -> Result<Detected> {
        packs(
            root,
            &fixture()?,
            "primary",
            ma,
            &Control {
                cancel: &AtomicBool::new(false),
                progress: &|_, _| {},
            },
        )
    }

    #[test]
    fn managed_pack_includes_graphics_only_stock_without_authorizing_repairs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut doc: serde_json::Value = serde_json::from_slice(&fixture()?)?;
        let optional = doc["profiles"][0]["optional"].as_array_mut().unwrap();
        optional.retain(|id| id != "kunark");
        optional.push(json!("p99-v91"));
        doc["components"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"p99-v91","type":"server_layer","server":"p99","version":91}));
        doc["files"].as_array_mut().unwrap().push(json!(file(
            "p99-v91",
            "zone.s3d",
            Kind::Required,
            b"patch"
        )));
        let json = serde_json::to_vec(&doc)?;
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        fs::create_dir(root.join(".eq-launcher-graphics"))?;
        fs::write(
            root.join(".eq-launcher-graphics/last-pack.json"),
            br#"{"version":1,"pack":"hd"}"#,
        )?;
        let loose = root.join("zone.s3d");
        let inspect = |extras: &[String]| -> Result<State> {
            let selected = crate::manifest::resolve(&json, "primary", extras)?;
            assert_eq!(
                protect_managed_graphics(root, &json, &selected)?.as_ref(),
                &selected
            );
            let (report, _) =
                scan::inspect_for_review_with_packs(root, selected, Some(&json), &control)?;
            Ok(report
                .findings
                .iter()
                .find(|f| f.path == "zone.s3d")
                .unwrap()
                .state)
        };
        fs::write(&loose, b"hd")?;
        assert_eq!(inspect(&[])?, State::Verified);
        fs::write(&loose, b"xx")?;
        assert_eq!(inspect(&[])?, State::HashMismatch);
        fs::write(&loose, b"patch")?;
        assert_eq!(inspect(&["p99-v91".into()])?, State::Verified);
        Ok(())
    }

    #[test]
    fn active_titanium_graphics_are_checked_in_place_and_never_repaired_as_stock() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let json = fixture()?;
        let selected = crate::manifest::resolve(&json, "primary", &["sharp".into()])?;
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let inspect = || -> Result<State> {
            let (report, _) =
                scan::inspect_for_review_with_packs(root, selected.clone(), Some(&json), &control)?;
            Ok(report
                .findings
                .iter()
                .find(|f| f.path == "classic.s3d")
                .unwrap()
                .state)
        };
        let loose = root.join("classic.s3d");
        let receipt = root.join(".eq-launcher-graphics/last-pack.json");
        fs::create_dir(root.join(".eq-launcher-graphics"))?;
        fs::write(&loose, b"sharp")?;
        // Selecting a cached pack is not the same as applying it.
        assert_eq!(inspect()?, State::SizeMismatch);
        fs::write(&receipt, br#"{"version":1,"pack":"sharp"}"#)?;
        assert_eq!(inspect()?, State::Verified);
        fs::write(&loose, b"edits")?;
        assert_eq!(inspect()?, State::HashMismatch);
        fs::remove_file(&loose)?;
        assert_eq!(inspect()?, State::Missing);
        let protected = protect_managed_graphics(root, &json, &selected)?;
        assert!(protected.files.iter().all(|e| e.path != "classic.s3d"));
        assert!(
            protected
                .files
                .iter()
                .any(|e| e.path == "graphics/packs/sharp/classic.s3d")
        );
        assert_eq!(selected.files.len(), protected.files.len() + 1);

        // Authoritative server files and imported projections take precedence.
        for component in ["p99-v62", "legacy-other"] {
            let mut prior = selected.clone();
            prior
                .files
                .iter_mut()
                .find(|e| e.path == "classic.s3d")
                .unwrap()
                .component = component.into();
            assert!(managed_graphics(root, &json, &prior)?.is_empty());
        }
        fs::write(&receipt, br#"{"version":1,"pack":null}"#)?;
        fs::write(&loose, b"base")?;
        assert_eq!(inspect()?, State::Verified);
        assert_eq!(
            protect_managed_graphics(root, &json, &selected)?.as_ref(),
            &selected
        );
        Ok(())
    }

    #[test]
    fn threshold_counts_only_the_components_own_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir_all(root.join("uifiles/ui"))?;
        for i in 0..18 {
            fs::write(root.join(format!("uifiles/ui/{i}.xml")), b"ui")?;
        }
        fs::write(root.join("one.s3d"), b"set")?;
        fs::write(root.join("two.s3d"), b"set")?;
        fs::write(root.join("three.s3d"), b"bad")?;
        fs::write(root.join("moon.s3d"), b"moon")?;
        // 18/20 qualifies without dependencies. 2/3 does not.
        let found = read(root, false)?;
        assert_eq!(
            found.selected,
            BTreeSet::from(["ui".into(), "luclin".into()])
        );
        assert!(!root.join("uifiles/ui/19.xml").exists());

        // Neither a complete baseline nor matching dependencies can raise
        // an independent component above the threshold.
        for i in 0..20 {
            fs::write(root.join(format!("base{i}.dds")), b"base")?;
            fs::write(root.join(format!("dep{i}.dds")), b"dep")?;
        }
        fs::write(root.join("classic.s3d"), b"base")?;
        fs::write(root.join("uifiles/ui/0.xml"), b"no")?;
        assert_eq!(
            read(root, true)?.selected,
            BTreeSet::from(["luclin".into()])
        );
        fs::write(root.join("three.s3d"), b"set")?;
        assert_eq!(
            read(root, true)?.selected,
            BTreeSet::from(["extra".into(), "luclin".into()])
        );
        Ok(())
    }

    #[test]
    fn both_clients_recognize_imports_and_ma_also_checks_named_directories() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir_all(root.join("maps/packs/atlas"))?;
        fs::create_dir_all(root.join("graphics/packs/sharp"))?;
        fs::write(root.join("maps/packs/atlas/zone.txt"), b"maps")?;
        fs::write(root.join("graphics/packs/sharp/classic.s3d"), b"sharp")?;
        fs::write(root.join("maps/zone.txt"), b"diff")?;
        fs::write(root.join("zone.s3d"), b"hd")?;
        let found = read(root, false)?;
        assert!(!found.ambiguous);
        assert_eq!(
            found.selected,
            BTreeSet::from(["other".into(), "hd".into()])
        );
        assert_eq!(found.projected["other"][0].path, "maps/zone.txt");
        assert_eq!(found.projected["hd"][0].path, "zone.s3d");
        let native = read(root, true)?;
        assert_eq!(native.projected["hd"][0].path, "zone.s3d");
        assert_eq!(
            native.selected,
            BTreeSet::from(["atlas".into(), "sharp".into(), "hd".into()])
        );
        fs::write(root.join("classic.s3d"), b"sharp")?;
        let mixed = read(root, false)?;
        assert!(mixed.ambiguous);
        assert_eq!(mixed.selected, BTreeSet::from(["other".into()]));
        assert_eq!(mixed.projected.len(), 1);
        let native = read(root, true)?;
        assert!(native.ambiguous && native.projected.is_empty());
        assert_eq!(
            native.selected,
            BTreeSet::from(["atlas".into(), "sharp".into()])
        );
        fs::write(root.join("maps/zone.txt"), b"orig")?;
        assert!(read(root, true)?.selected.contains("originals"));
        assert_eq!(fs::read(root.join("zone.s3d"))?, b"hd");
        Ok(())
    }

    #[test]
    fn ma_verifies_loose_and_named_copies_separately_and_respects_p99() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let loose = "classic.s3d";
        let named = "graphics/packs/sharp/classic.s3d";
        fs::write(root.join(loose), b"sharp")?;
        let json = fixture()?;
        let mut stock = super::super::resolve(&json, "primary", &["sharp".into()])?;
        let enabled = BTreeSet::from(["sharp".into()]);
        let imports = read(root, true)?;
        assert_eq!(imports.selected, enabled);
        let inspect = |detected: &Detected, stock: &Selection, scan| {
            detected.with_imports(stock.clone(), &enabled, &BTreeSet::new(), scan)
        };
        let scanned = inspect(&imports, &stock, true);
        assert!(
            scanned
                .files
                .iter()
                .any(|e| e.path == loose && e.component == "legacy-sharp")
        );
        assert!(scanned.files.iter().all(|e| e.path != named));
        let repair = inspect(&imports, &stock, false);
        assert!(
            repair
                .files
                .iter()
                .all(|e| e.path != named && e.path != loose)
        );
        fs::create_dir_all(root.join("graphics/packs/sharp"))?;
        fs::write(root.join(named), b"sharp")?;
        let both = read(root, true)?;
        let scanned = inspect(&both, &stock, true);
        assert!(
            scanned
                .files
                .iter()
                .any(|e| e.path == loose && e.component == "legacy-sharp")
        );
        assert!(scanned.files.iter().any(|e| e.path == named));
        let repair = inspect(&both, &stock, false);
        assert!(repair.files.iter().any(|e| e.path == named));
        assert!(repair.files.iter().all(|e| e.path != loose));

        stock
            .files
            .iter_mut()
            .find(|f| f.path == loose)
            .unwrap()
            .component = "p99-v62".into();
        assert!(
            inspect(&both, &stock, false)
                .files
                .iter()
                .all(|e| e.path != loose)
        );
        stock.server_component = Some("p99-v62".into());
        for scan in [false, true] {
            let selected = inspect(&both, &stock, scan);
            assert_eq!(selected.files.iter().filter(|e| e.path == loose).count(), 1);
            assert!(
                selected
                    .files
                    .iter()
                    .any(|e| e.path == loose && e.component == "p99-v62")
            );
        }
        fs::create_dir(root.join(".eq-launcher-graphics"))?;
        fs::write(
            root.join(".eq-launcher-graphics/last-pack.json"),
            br#"{"version":1,"pack":"sharp"}"#,
        )?;
        let managed = read(root, true)?;
        assert!(managed.projected.is_empty() && managed.selected.contains("sharp"));
        fs::remove_file(root.join(named))?;
        assert!(!read(root, true)?.selected.contains("sharp"));
        Ok(())
    }

    #[test]
    fn cancelling_stops_detection() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("moon.s3d"), b"moon")?;
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|_, _| cancel.store(true, Ordering::Relaxed),
        };
        assert!(packs(dir.path(), &fixture()?, "primary", true, &control).is_err());
        assert!(cancel.load(Ordering::Relaxed));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_files_cannot_identify_a_pack() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("outside"), b"moon")?;
        std::os::unix::fs::symlink(root.join("outside"), root.join("moon.s3d"))?;
        assert!(!read(root, false)?.selected.contains("luclin"));
        Ok(())
    }
}
