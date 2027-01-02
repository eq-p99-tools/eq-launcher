//! Resolve a profile and optional components into a validated file list.
//! The signed manifest and catalog use schema 2.
use std::collections::{BTreeMap, BTreeSet};

use crate::{Entry, Kind, Selection, trust::valid_pin};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;

pub mod sections;

pub mod v2;
use sections::choices_for;
mod cursors;
pub use cursors::{cursor_sources, is_cursor};
pub mod detect;
pub(crate) mod overlays;
use overlays::Composition;
pub use overlays::overlay_files;
#[cfg(test)]
mod graphics_choice_tests;
mod p99;
#[cfg(test)]
mod p99_precedence_tests;
mod publisher;
pub use p99::{P99Release, p99_release};
pub(crate) use publisher::validate_publisher_url;
pub use publisher::{Archive, Publisher};

struct Manifest {
    layout: v2::Layout,
    revision: String,
    generation: String,
    profiles: Vec<Profile>,
    components: Vec<Component>,
    p99: Option<P99Release>,
    compositions: Vec<Composition>,
    inactive_paths: BTreeSet<String>,
    files: Vec<Entry>,
    cursors: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Profile {
    #[serde(flatten)]
    extensions: v2::Extensions,
    id: String,
    label: Option<String>,
    server: String,
    executable: String,
    components: Vec<String>,
    #[serde(default)]
    optional: Vec<String>,
}

impl Profile {
    fn single_graphics(&self) -> bool {
        self.executable == "original"
    }
}

#[derive(Deserialize)]
struct Component {
    #[serde(flatten)]
    extensions: v2::Extensions,
    #[serde(rename = "type")]
    role: v2::Role,
    #[serde(default)]
    when: Vec<v2::Rule>,
    #[serde(default = "v2::enabled")]
    enabled: bool,
    #[serde(default)]
    stock: bool,
    #[serde(rename = "for")]
    replaces: Option<String>,
    package: Option<v2::Package>,
    server: Option<String>,
    version: Option<u32>,
    #[serde(default)]
    ui_files: BTreeSet<String>,
    id: String,
    label: Option<String>,
    publisher: Option<Publisher>,
    order: Option<u32>,
    #[serde(default)]
    default: bool,
    /// A map-only leaf applies when the zone component was independently selected.
    map_for: Option<String>,
    #[serde(skip)]
    graphics: bool,
    #[serde(skip)]
    overlay: bool,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    overrides: Vec<String>,
}

impl Component {
    fn name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.id)
    }
}

/// Include required components and dependent maps as well as optional choices.
pub fn component_labels(json: &[u8]) -> Result<BTreeMap<String, String>> {
    Ok(Manifest::parse(json)?
        .components
        .into_iter()
        .map(|item| {
            let label = item.name().to_owned();
            (item.id, label)
        })
        .collect())
}

pub struct Choice {
    pub entry_type: sections::EntryType,
    pub section: sections::SectionId,
    pub id: String,
    pub label: String,
    /// Display order only. Ties and unranked options retain profile order.
    pub order: Option<u32>,
    /// Initial checkbox state. Never a dependency or an override priority.
    pub default: bool,
    pub publisher: Option<Publisher>,
    /// Inventory attributes retained for existing file and activation callers.
    pub kind: Kind,
    pub graphics: bool,
    pub overlay: bool,
    pub cursor: bool,
    /// Direct prerequisites that always apply when this option is checked.
    pub requires: Vec<String>,
}

/// Read several views of one validated inventory without re-parsing its files.
/// The caller must still authenticate the source before using any download URL.
pub struct Parsed(Manifest);

impl Parsed {
    pub(crate) fn into_files(self) -> Vec<Entry> {
        self.0.files
    }

    pub fn parse(json: &[u8]) -> Result<Self> {
        Manifest::parse(json).map(Self)
    }

    pub fn profiles(&self) -> Vec<String> {
        self.0.profiles.iter().map(|p| p.id.clone()).collect()
    }

    pub fn choices(&self, profile: &str) -> Result<Vec<Choice>> {
        choices_for(&self.0, profile)
    }

    pub fn single_graphics(&self, profile: &str) -> Result<bool> {
        Ok(self.0.profile(profile)?.single_graphics())
    }

    pub fn resolve(&self, profile: &str, extras: &[String]) -> Result<Selection> {
        resolve_for(&self.0, profile, extras)
    }

    pub fn into_p99_release(self) -> Option<P99Release> {
        self.0.p99.filter(|release| release.enabled)
    }
}

/// A mixed component stays in the general content list. Installing a skin
/// does not select it as the active UI.
pub fn choices(json: &[u8], profile: &str) -> Result<Vec<Choice>> {
    Parsed::parse(json)?.choices(profile)
}

/// Validate the data-channel defaults and the entire public seed scope,
/// including optional components not selected for this scan. A manifest may
/// contain additional local-only entries. A swarm cannot include any such extras.
#[doc(hidden)]
pub fn release_revision(json: &[u8], catalog: &[Entry]) -> Result<String> {
    let doc = Manifest::parse(json)?;
    ensure!(doc.profiles.len() <= 32, "Too many release profiles");
    for profile in &doc.profiles {
        resolve_for(&doc, &profile.id, &[])?;
    }
    let known: BTreeMap<_, _> = doc
        .files
        .iter()
        .map(|file| ((&file.path, &file.component), file))
        .collect();
    for file in catalog {
        ensure!(
            known.get(&(&file.path, &file.component)) == Some(&file),
            "Published layer contains a file absent or different in the manifest"
        );
    }
    Ok(doc.revision)
}

/// Return profile IDs in declaration order after validating the manifest.
pub fn profiles(json: &[u8]) -> Result<Vec<String>> {
    Ok(Manifest::parse(json)?
        .profiles
        .into_iter()
        .map(|p| p.id)
        .collect())
}

pub fn profile_labels(json: &[u8]) -> Result<BTreeMap<String, String>> {
    Ok(Manifest::parse(json)?
        .profiles
        .into_iter()
        .filter_map(|p| p.label.map(|label| (p.id, label)))
        .collect())
}

/// Return selectable extras in declaration order for this profile.
pub fn options(json: &[u8], profile: &str) -> Result<Vec<String>> {
    Ok(Manifest::parse(json)?.profile(profile)?.optional.clone())
}

/// The original client installs a single graphics replacement in place.
pub fn single_graphics(json: &[u8], profile: &str) -> Result<bool> {
    Parsed::parse(json)?.single_graphics(profile)
}

pub(crate) fn replacement_id(bytes: &[u8], id: &str) -> Result<String> {
    Manifest::parse(bytes)?
        .replacement(id)
        .context("No matching graphics replacement")
}

pub(crate) fn graphics_profile(json: &[u8], server: Option<&str>) -> Result<String> {
    let doc = Manifest::parse(json)?;
    let mut profiles = doc.profiles.into_iter().filter(|p| {
        p.single_graphics()
            && p.components
                .iter()
                .find(|id| {
                    matches!(
                        doc.layout.roles.get(*id),
                        Some(sections::EntryType::ServerLayer)
                    )
                })
                .map(String::as_str)
                == server
            && doc
                .components
                .iter()
                .any(|c| c.graphics && p.optional.contains(&c.id))
    });
    let profile = profiles
        .next()
        .context("Missing Titanium graphics profile for this selection")?;
    ensure!(profiles.next().is_none(), "Ambiguous graphics profile");
    Ok(profile.id)
}

/// A switch uses the native pack ID for cache entries and the switch journal.
/// Profile choices and installation inventories retain the component IDs.
#[derive(Clone, Debug)]
pub struct TextureChange {
    pub original: Entry,
    pub desired: Entry,
    pub variants: Vec<Entry>,
}

/// Include stock destinations left behind by a previous, possibly disjoint,
/// pack. Never infer an original from the contents of the installation.
pub fn texture_changes(
    json: &[u8],
    profile: &str,
    extras: &[String],
) -> Result<Vec<TextureChange>> {
    let doc = Manifest::parse(json)?;
    let preset = doc.profile(profile)?;
    let selected = resolve(json, profile, extras)?;
    if !preset.single_graphics() {
        return Ok(Vec::new());
    }
    let graphics: BTreeMap<_, _> = doc
        .components
        .iter()
        .filter(|c| c.graphics)
        .map(|c| (&c.id, c))
        .collect();
    let baseline: Vec<_> = extras
        .iter()
        .filter(|id| !graphics.contains_key(*id))
        .cloned()
        .collect();
    let stock = resolve(json, profile, &baseline)?;
    ensure!(
        stock
            .files
            .iter()
            .all(|f| !graphics.contains_key(&f.component)),
        "The stock selection cannot depend on a graphics replacement"
    );
    let mut variants = BTreeMap::new();
    let mut pack_ids = BTreeSet::new();
    for id in &preset.optional {
        if graphics.contains_key(id) {
            let pack = native_id(&doc.layout, id).unwrap_or(id);
            crate::packs::validate_pack_id(pack)?;
            ensure!(
                pack_ids.insert(pack.to_ascii_lowercase()),
                "Ambiguous graphics folder {pack}"
            );
        }
    }
    for f in &doc.files {
        if let Some(component) = graphics.get(&f.component)
            && preset.optional.contains(&f.component)
        {
            validate_texture(f, component, preset)?;
            variants.entry(&f.path).or_insert_with(Vec::new).push(f);
        }
    }
    let mut desired: BTreeMap<_, _> = selected.files.iter().map(|f| (&f.path, f)).collect();
    let mut changes = Vec::new();
    let server = {
        preset
            .components
            .iter()
            .filter(|_| preset.server == "p99")
            .chain(extras)
            .find(|id| doc.server_layer(id))
            .map(String::as_str)
    };
    for original in stock.files {
        // Switching and reverting both leave authoritative server files alone,
        // even when a pack explicitly lists the patch among its overrides.
        if Some(original.component.as_str()) == server {
            continue;
        }
        let Some(available) = variants.get(&original.path) else {
            continue;
        };
        let alternatives: Vec<_> = available
            .iter()
            .copied()
            .filter(|entry| {
                graphics[&entry.component]
                    .overrides
                    .contains(&original.component)
            })
            .cloned()
            .collect();
        if alternatives.is_empty() {
            continue;
        }
        let next = desired
            .remove(&original.path)
            .context("Missing graphics destination")?;
        ensure!(
            original.kind == Kind::Required && (*next == original || alternatives.contains(next)),
            "No verified graphics replacement for {}",
            original.path
        );
        // Resolve the declared link while the manifest is still available.
        // Stock files must never be assigned to a replacement pack.
        let mapped = |mut e: Entry| -> Result<Entry> {
            if e != original {
                e.component = native_id(&doc.layout, &e.component)
                    .context("Missing graphics replacement source")?
                    .to_owned();
            }
            Ok(e)
        };
        changes.push(TextureChange {
            desired: mapped(next.clone())?,
            variants: alternatives
                .into_iter()
                .map(mapped)
                .collect::<Result<_>>()?,
            original,
        });
    }
    ensure!(
        !desired
            .values()
            .any(|f| graphics.contains_key(&f.component)),
        "Select the original assets first before applying this graphics pack"
    );
    Ok(changes)
}

/// Resolve required dependencies and selected extras, independent of input order.
/// A deselected path remains listed as excluded. No deletion is implied.
pub fn resolve(json: &[u8], profile: &str, extras: &[String]) -> Result<Selection> {
    Parsed::parse(json)?.resolve(profile, extras)
}

fn resolve_for(manifest: &Manifest, profile: &str, extras: &[String]) -> Result<Selection> {
    let preset = manifest.profile(profile)?;
    for extra in extras {
        ensure!(
            preset.optional.contains(extra),
            "component {extra:?} is unavailable for profile {profile:?}"
        );
    }
    let index = manifest
        .components
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect::<BTreeMap<_, _>>();
    let mut pending: Vec<_> = preset
        .components
        .iter()
        .chain(extras)
        .map(String::as_str)
        .collect();
    let mut selected = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if selected.insert(id) {
            pending.extend(index[id].requires.iter().map(String::as_str));
        }
    }
    ensure!(
        selected
            .iter()
            .filter(|&&id| manifest.cursors.contains(id))
            .count()
            <= 1,
        "Choose one cursor at a time"
    );
    let server = {
        preset
            .components
            .iter()
            .filter(|_| preset.server == "p99")
            .chain(extras)
            .find(|id| manifest.server_layer(id))
            .map(String::as_str)
    };
    if let Some(id) = server {
        ensure!(
            !index[id].graphics && index[id].map_for.is_none(),
            "P99 server files cannot be a graphics pack or conditional map layer"
        );
        ensure!(
            selected
                .iter()
                .all(|&other| other == id || !manifest.server_layer(other)),
            "A P99 profile cannot select multiple server file versions"
        );
    }
    // Evaluate after the dependency closure so order never matters. Map
    // leaves cannot select more content, including the zones they depict.
    for component in &manifest.components {
        if let Some(zone) = &component.map_for
            && !selected.contains(zone.as_str())
        {
            selected.remove(component.id.as_str());
        }
    }

    let mut paths = BTreeMap::new();
    for file in &manifest.files {
        let owners = paths.entry(&file.path).or_insert_with(Vec::new);
        if selected.contains(file.component.as_str()) {
            owners.push(file);
        }
    }
    let mut files = Vec::new();
    let mut excluded = Vec::new();
    for (path, mut owners) in paths {
        if owners.is_empty() {
            excluded.push(path.clone());
            continue;
        }
        for file in &owners {
            let component = index[file.component.as_str()];
            let named = path.to_ascii_lowercase().starts_with("graphics/packs/");
            if named || component.graphics {
                ensure!(component.graphics, "Unmarked graphics pack file {path}");
                validate_texture(file, component, preset)?;
                if preset.single_graphics() {
                    ensure!(
                        owners.iter().any(|base| {
                            component.overrides.contains(&base.component)
                                && !index[base.component.as_str()].graphics
                        }),
                        "Graphics replacement has no original asset at {path}"
                    );
                }
            }
        }
        // Validate every contributor before resolving precedence. A server
        // file stays authoritative even over a declared override of the patch.
        if let Some(winner) = owners.iter().find(|e| Some(e.component.as_str()) == server) {
            files.push((*winner).clone());
            continue;
        }
        // Only an explicit override can displace a selected owner. A fork
        // produces competing winners, so never pick whichever was listed last.
        owners.sort_by_key(|owner| &owner.component);
        let conflict = |a: &Entry, b: &Entry| {
            anyhow::anyhow!(
                "{} and {} both supply different versions of {path}. Select only one.",
                index[a.component.as_str()].name(),
                index[b.component.as_str()].name()
            )
        };
        // A dependency can supply a default layer. Two packs explicitly
        // requested by the user must agree even when one overrides the other.
        if owners[0].kind != Kind::Required
            || owners.iter().any(|f| index[f.component.as_str()].graphics)
        {
            let mut explicit = owners
                .iter()
                .filter(|entry| extras.contains(&entry.component));
            if let Some(first) = explicit.next() {
                for other in explicit {
                    if first.sha256 != other.sha256 || first.size != other.size {
                        return Err(conflict(first, other));
                    }
                }
            }
        }
        let mut winners = owners.iter().filter(|owner| {
            !owners.iter().any(|other| {
                index[other.component.as_str()]
                    .overrides
                    .contains(&owner.component)
            })
        });
        let winner = winners.next().context("no winning layer")?;
        for other in winners {
            if winner.sha256 != other.sha256 || winner.size != other.size {
                return Err(conflict(winner, other));
            }
        }
        files.push((*winner).clone());
    }
    // Keep the more specific path conflict above when two packs compete.
    // Count the full dependency closure, even for packs with disjoint files.
    if preset.single_graphics() {
        let mut graphics = selected
            .into_iter()
            .map(|id| index[id])
            .filter(|component| component.graphics);
        if let (Some(first), Some(second)) = (graphics.next(), graphics.next()) {
            anyhow::bail!(
                "The original client supports one graphics pack. Select either {} or {}.",
                first.name(),
                second.name()
            );
        }
    }
    ensure!(
        files.iter().any(|e| e.kind == Kind::Required),
        "profile {profile} contains no required files"
    );
    if !manifest.inactive_paths.is_empty() {
        excluded.extend(manifest.inactive_paths.iter().cloned());
        excluded.sort();
    }
    let native = preset.executable == "native";
    let selection = Selection {
        server_component: files
            .iter()
            .find(|e| manifest.server_layer(&e.component))
            .map(|e| e.component.clone()),
        revision: manifest.revision.clone(),
        generation: manifest.generation.clone(),
        files,
        excluded,
    };
    if selection
        .files
        .iter()
        .any(|f| f.path.to_ascii_lowercase().starts_with("maps/packs/"))
    {
        ensure!(native, "Named pack folders require the native client");
        ensure!(
            selection
                .files
                .iter()
                .all(|f| !f.path.to_ascii_lowercase().starts_with("maps/packs/")
                    || f.kind == Kind::Map),
            "Named pack folders may only contain maps"
        );
        crate::packs::inventory(&selection)?;
    }
    Ok(selection)
}

fn native_id<'a>(layout: &'a v2::Layout, id: &str) -> Option<&'a str> {
    match layout.roles.get(id)? {
        sections::EntryType::GraphicsPack { native_pack } => native_pack.as_deref(),
        _ => None,
    }
}

// A pair of declared graphics components shares a single set of bytes.
// Never strip an arbitrary prefix or invent an original from local files.
fn project_archives(
    layout: &v2::Layout,
    components: &[Component],
    files: &mut Vec<Entry>,
) -> Result<()> {
    let graphics: BTreeMap<_, _> = components
        .iter()
        .filter(|c| c.graphics)
        .map(|c| (c.id.as_str(), c))
        .collect();
    let mirrors: BTreeMap<_, _> = graphics
        .values()
        .filter_map(|c| {
            let id = native_id(layout, &c.id)?;
            graphics.contains_key(id).then_some((id, *c))
        })
        .collect();
    if mirrors.is_empty() {
        return Ok(());
    }
    let roots: BTreeMap<_, _> = files
        .iter()
        .filter(|e| e.kind == Kind::Required && !e.path.contains('/') && e.path.ends_with(".s3d"))
        .map(|e| ((e.path.as_str(), e.component.as_str()), e))
        .collect();
    let mut projected = Vec::new();
    for entry in files.iter() {
        let Some(mirror) = mirrors.get(entry.component.as_str()) else {
            continue;
        };
        let Some((id, path)) = entry
            .path
            .strip_prefix("graphics/packs/")
            .and_then(|p| p.split_once('/'))
        else {
            continue;
        };
        if id != entry.component
            || entry.kind != Kind::Skin
            || !mirror.overrides.iter().any(|owner| {
                !graphics.contains_key(owner.as_str())
                    && !matches!(
                        layout.roles.get(owner),
                        Some(sections::EntryType::ServerLayer)
                    )
                    && roots.contains_key(&(path, owner.as_str()))
            })
        {
            continue;
        }
        let file = Entry {
            path: path.into(),
            kind: Kind::Required,
            component: mirror.id.clone(),
            ..entry.clone()
        };
        if let Some(explicit) = roots.get(&(path, mirror.id.as_str())) {
            ensure!(
                **explicit == file,
                "Conflicting graphics copies of {path} in {id}"
            );
        } else {
            projected.push(file);
        }
    }
    files.extend(projected);
    Ok(())
}

fn validate_texture(file: &Entry, component: &Component, profile: &Profile) -> Result<()> {
    crate::packs::validate_pack_id(&component.id)?;
    let relative = if profile.executable == "native" {
        ensure!(
            file.kind == Kind::Skin,
            "Native graphics pack entries must be skin assets"
        );
        file.path
            .strip_prefix(&format!("graphics/packs/{}/", component.id))
            .context("Native graphics assets must stay under their own pack ID")?
    } else {
        ensure!(
            file.kind == Kind::Required && !component.overrides.is_empty(),
            "Original-client graphics replacements must declare the original component"
        );
        file.path.as_str()
    };
    let lower = relative.to_ascii_lowercase();
    ensure!(
        !lower.starts_with("graphics/")
            && !lower.starts_with("maps/")
            && !lower.starts_with("uifiles/"),
        "Graphics packs cannot replace maps, UI skins or other packs"
    );
    ensure!(
        matches!(
            lower.rsplit_once('.'),
            Some((_, "bmp" | "dds" | "png" | "s3d"))
        ),
        "Expected a texture or S3D archive, got {relative}"
    );
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Manifest {
    fn server_layer(&self, id: &str) -> bool {
        matches!(
            self.layout.roles.get(id),
            Some(sections::EntryType::ServerLayer)
        )
    }
    fn replacement(&self, id: &str) -> Option<String> {
        self.components
            .iter()
            .find(|c| c.replaces.as_deref() == Some(id))
            .map(|c| c.id.clone())
    }

    fn profile(&self, id: &str) -> Result<&Profile> {
        self.profiles
            .iter()
            .find(|p| p.id == id)
            .with_context(|| format!("unknown profile {id:?}"))
    }

    fn parse(json: &[u8]) -> Result<Self> {
        let mut doc = v2::parse(json)?;
        ensure!(valid_id(&doc.revision), "invalid revision");
        ensure!(
            matches!(doc.generation.as_str(), "titanium" | "takp" | "rof2"),
            "unsupported installation generation"
        );
        let mut ids = BTreeSet::new();
        for component in &doc.components {
            if let Some(label) = &component.label {
                ensure!(
                    !label.trim().is_empty()
                        && label.len() <= 100
                        && !label.chars().any(char::is_control),
                    "invalid component label"
                );
            }
            ensure!(
                valid_id(&component.id) && ids.insert(&component.id),
                "invalid or duplicate component {:?}",
                component.id
            );
        }

        ensure!(!doc.profiles.is_empty(), "no profiles");
        let mut names = BTreeSet::new();
        for p in &doc.profiles {
            ensure!(
                p.label.as_ref().is_none_or(|s| !s.trim().is_empty()
                    && s.len() <= 64
                    && !s.chars().any(char::is_control)),
                "Invalid profile label"
            );
            ensure!(
                valid_id(&p.id) && names.insert(&p.id),
                "invalid or duplicate profile {:?}",
                p.id
            );
            ensure!(!p.components.is_empty(), "empty profile {}", p.id);
        }
        // A signed pack folder can also supply Titanium replacements, but
        // only for exact root destinations with a declared stock owner.
        project_archives(&doc.layout, &doc.components, &mut doc.files)?;
        doc.validate_files(&ids)?;
        doc.cursors = cursors::validate(&doc)?;
        doc.validate_map_layers()?;
        overlays::validate(&doc)?;
        publisher::validate(&doc)?;
        if let Some(release) = &doc.p99 {
            release.validate()?;
        }
        Ok(doc)
    }

    fn validate_map_layers(&self) -> Result<()> {
        if self.components.iter().all(|c| c.map_for.is_none()) {
            return Ok(());
        }
        let mut maps = BTreeSet::new();
        let mut content = BTreeSet::new();
        let mut other = BTreeSet::new();
        for file in &self.files {
            if file.kind == Kind::Map {
                maps.insert(&file.component);
            } else {
                other.insert(&file.component);
                if file.kind == Kind::Required {
                    content.insert(&file.component);
                }
            }
        }
        for c in &self.components {
            if c.graphics {
                content.remove(&c.id);
            }
        }
        for c in &self.components {
            if let Some(zone) = &c.map_for {
                ensure!(
                    !c.graphics
                        && c.requires.is_empty()
                        && maps.contains(&c.id)
                        && !other.contains(&c.id)
                        && content.contains(zone),
                    "invalid map_for condition on {} for {zone}",
                    c.id
                );
            }
        }
        Ok(())
    }

    // Process leaves before dependants. Neither graph checking nor resolution
    // depends on the call stack, even for deeply nested expansion dependencies.
    fn validate_graph(components: &[Component], ids: &BTreeSet<&String>) -> Result<()> {
        let mut remaining = BTreeMap::new();
        let mut dependants: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut ready = Vec::new();
        for component in components {
            let mut seen = BTreeSet::new();
            for required in &component.requires {
                ensure!(
                    ids.contains(required) && seen.insert(required),
                    "unknown or duplicate dependency {required}"
                );
                dependants.entry(required).or_default().push(&component.id);
            }
            ensure!(
                component.overrides.iter().all(|id| seen.contains(id)),
                "overrides must be direct dependencies of {}",
                component.id
            );
            if seen.is_empty() {
                ready.push(&component.id);
            } else {
                remaining.insert(&component.id, seen.len());
            }
        }
        let mut processed = 0;
        while let Some(id) = ready.pop() {
            processed += 1;
            for child in dependants.remove(id).unwrap_or_default() {
                let count = remaining
                    .get_mut(child)
                    .context("invalid dependency count")?;
                *count -= 1;
                if *count == 0 {
                    ready.push(child);
                }
            }
        }
        ensure!(processed == ids.len(), "cycle in component dependencies");
        Ok(())
    }

    fn validate_files(&self, ids: &BTreeSet<&String>) -> Result<()> {
        let mut owners = BTreeSet::new();
        let mut paths = BTreeMap::new();
        ensure!(!self.files.is_empty(), "empty inventory");
        for file in &self.files {
            validate_path(&file.path)?;
            ensure!(
                ids.contains(&file.component),
                "unknown owner {}",
                file.component
            );
            ensure!(valid_pin(&file.sha256), "invalid SHA-256 for {}", file.path);
            ensure!(
                owners.insert((&file.path, &file.component)),
                "duplicate file {} in {}",
                file.path,
                file.component
            );
            // Record directories too, catching both "maps" vs "maps/x" and
            // conflicting spellings such as "MAPS/a" and "maps/b".
            for (end, _) in file.path.match_indices('/') {
                let dir = &file.path[..end];
                let entry = paths.entry(dir.to_ascii_lowercase()).or_insert((dir, None));
                ensure!(*entry == (dir, None), "path collision at {dir}");
            }
            let key = (file.path.as_str(), Some(&file.kind));
            let entry = paths.entry(file.path.to_ascii_lowercase()).or_insert(key);
            ensure!(
                *entry == key,
                "path or ownership kind collision at {}",
                file.path
            );
        }
        Ok(())
    }
}

/// Validate a portable manifest path lexically. Callers must still check the
/// actual filesystem for links and reparse points when reading or writing.
pub fn validate_path(path: &str) -> Result<()> {
    for part in path.split('/') {
        let name = part.to_ascii_lowercase();
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ');
        let device = matches!(stem, "con" | "aux" | "nul" | "prn" | "conin$" | "conout$")
            || ["com", "lpt"].iter().any(|prefix| {
                stem.strip_prefix(prefix)
                    .is_some_and(|s| s.len() == 1 && s.as_bytes()[0].is_ascii_digit())
            });
        // Forbid short-name aliases, NTFS streams, device paths and Win32
        // normalization. ASCII makes case folding deterministic on all hosts.
        anyhow::ensure!(
            !part.is_empty()
                && part.len() <= 255
                && !part.ends_with([' ', '.'])
                && !name.starts_with(".eq-launcher-")
                && name != ".git"
                && !device
                && part
                    .bytes()
                    .all(|b| { (b' '..=b'~').contains(&b) && !b"<>:\"\\|?*~".contains(&b) }),
            "invalid manifest path {path:?}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn portable_names() {
        for path in [
            "bazaar.eqg",
            "maps/Arena 2.txt",
            "uifiles/default/123_ui.xml",
        ] {
            validate_path(path).unwrap();
        }
    }

    #[test]
    fn unsafe_names() {
        for path in [
            "",
            "/",
            "/etc/passwd",
            "a//b",
            "a/",
            "./b",
            "../x",
            "a/../x",
            "C:/x",
            "C:x",
            r"maps\x",
            r"\\host\share",
            "x:stream",
            "x.",
            "x /b",
            "maps/.git/a",
            "AUX",
            "con.txt",
            "Nul .txt",
            "PrN.bin",
            "a/com1.txt",
            "LPT9",
            "COM²",
            "conin$",
            "CONOUT$.ini",
            "FOOBA~1.TXT",
            ".eq-LAUNCHER-stage/x",
            "ab\0c",
            "a\nb",
            "a*b",
            "a?b",
            "a|b",
            "é",
        ] {
            assert!(validate_path(path).is_err(), "accepted {path:?}");
        }
        assert!(validate_path(&"a".repeat(256)).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const DEMO: &[u8] = include_bytes!("../../../fixtures/demo.json");

    fn demo() -> Value {
        serde_json::from_slice(DEMO).unwrap()
    }

    fn check(doc: &Value, extras: &[&str]) -> Result<Selection> {
        let extras = extras.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        resolve(&serde_json::to_vec(doc)?, "classic", &extras)
    }

    #[test]
    fn parsed_catalog_preserves_profile_validation_and_release_visibility() -> Result<()> {
        let mut doc = demo();
        for enabled in [false, true] {
            let layer = json!({"id":"p99-v62","type":"server_layer","server":"p99","version":62});
            doc["components"].as_array_mut().unwrap().push(layer);
            doc["components"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap()["package"] = json!({
                "enabled": enabled, "size": 123, "sha256": "a".repeat(64),
                "url": "https://www.project1999.com/files/P99FilesV62.zip", "disable": []
            });
            let bytes = serde_json::to_vec(&doc)?;
            let parsed = Parsed::parse(&bytes)?;
            assert_eq!(parsed.profiles(), profiles(&bytes)?);
            assert_eq!(
                parsed.resolve("classic", &[])?,
                resolve(DEMO, "classic", &[])?
            );
            assert!(parsed.resolve("classic", &["unknown".into()]).is_err());
            assert_eq!(parsed.into_p99_release(), p99_release(&bytes)?);
            doc["components"].as_array_mut().unwrap().pop();
        }
        Ok(())
    }

    #[test]
    fn stock_maps_follow_independently_selected_zones() {
        let mut doc = demo();
        for component in doc["components"].as_array_mut().unwrap() {
            match component["id"].as_str() {
                Some("maps") => component["requires"] = json!(["maps-labels"]),
                Some("maps-labels") => component["map_for"] = json!("luclin"),
                _ => (),
            }
        }
        for (extras, expected) in [
            (vec!["maps"], 1),
            (vec!["luclin"], 0),
            (vec!["maps", "luclin"], 2),
            (vec!["luclin", "maps"], 2),
        ] {
            let selection = check(&doc, &extras).unwrap();
            assert_eq!(
                selection
                    .files
                    .iter()
                    .filter(|f| f.kind == Kind::Map)
                    .count(),
                expected
            );
            assert_eq!(
                selection.files.iter().any(|f| f.component == "luclin"),
                extras.contains(&"luclin")
            );
            assert_eq!(
                selection.excluded.contains(&"maps/demo_1.txt".to_owned()),
                expected != 2
            );
        }
        doc["profiles"][0]["components"] = json!(["classic", "luclin"]);
        doc["profiles"][0]["optional"] = json!(["maps"]);
        assert!(
            check(&doc, &["maps"])
                .unwrap()
                .files
                .iter()
                .any(|f| f.component == "maps-labels")
        );
    }

    #[test]
    fn map_conditions_cannot_hide_required_files_or_pull_in_an_expansion() {
        for (owner, zone, requires) in [
            ("classic", "luclin", vec![]),
            ("maps", "missing", vec![]),
            ("maps", "maps-labels", vec![]),
            ("maps", "luclin", vec!["luclin"]),
        ] {
            let mut doc = demo();
            let c = doc["components"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|c| c["id"] == owner)
                .unwrap();
            c["map_for"] = json!(zone);
            c["requires"] = json!(requires);
            assert!(
                check(&doc, &[])
                    .unwrap_err()
                    .to_string()
                    .contains("map_for")
            );
        }
    }

    #[test]
    fn overlapping_pack_layers_are_native_only() {
        let mut doc = demo();
        for idx in [4, 5] {
            doc["components"][idx]["stock"] = false.into();
        }
        doc["files"][4]["path"] = json!("maps/packs/maps/demo_4.txt");
        doc["files"][5]["path"] = json!("maps/packs/maps-labels/demo_4.txt");
        let selected = check(&doc, &["maps", "maps-labels"]).unwrap();
        assert_eq!(
            crate::packs::inventory(&selected)
                .unwrap()
                .layers("demo")
                .len(),
            2
        );
        doc["profiles"][0]["executable"] = json!("original");
        assert!(check(&doc, &["maps"]).is_err());
        assert!(check(&doc, &[]).is_ok());
    }

    #[test]
    fn graphics_layers_are_confined_to_texture_paths() {
        let mut doc = demo();
        let id = "skin-duxaui";
        let e = doc["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["component"] == id)
            .unwrap();
        e["path"] = json!("graphics/packs/skin-duxaui/example.s3d/stone.bmp");
        assert!(check(&doc, &[id]).is_err());
        let c = doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == id)
            .unwrap();
        c["type"] = json!("graphics_pack");
        doc["sections"][2]["entries"]
            .as_array_mut()
            .unwrap()
            .retain(|item| item != id);
        doc["sections"][3]["entries"]
            .as_array_mut()
            .unwrap()
            .push(json!(id));
        assert!(check(&doc, &[id]).is_ok());
        let entry = doc["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["component"] == id)
            .unwrap();
        entry["path"] = json!("graphics/packs/skin-duxaui/zone.s3d");
        assert!(check(&doc, &[id]).is_ok());
        for path in [
            "graphics/packs/skin-duxaui/map.wld",
            "graphics/packs/skin-duxaui/uifiles/default/skin.dds",
            "graphics/packs/skin-duxaui/eqgame.exe",
            "graphics/packs/other-pack/stone.bmp",
            "stone.bmp",
        ] {
            let e = doc["files"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|f| f["component"] == id)
                .unwrap();
            e["path"] = json!(path);
            assert!(check(&doc, &[id]).is_err(), "{path} should be refused");
        }
    }

    #[test]
    fn classic_only_and_luclin() {
        assert_eq!(profiles(DEMO).unwrap(), ["classic", "classic-original"]);
        assert_eq!(
            options(DEMO, "classic").unwrap(),
            [
                "luclin",
                "maps",
                "maps-labels",
                "skin-duxaui",
                "skin-rustle",
                "skin-rustle-4k",
                "eq-classic-hd",
                "highres-4x-hd"
            ]
        );
        assert_eq!(choices(DEMO, "classic").unwrap()[0].requires, ["shared"]);
        let classic = check(&demo(), &[]).unwrap();
        assert_eq!(classic.generation, "titanium");
        assert_eq!(classic.revision, "demo-4");
        assert_eq!(
            classic
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            ["classic.dat", "core.dat"]
        );
        assert_eq!(
            classic.excluded,
            [
                "demo.dds",
                "graphics/packs/eq-classic-hd/demo.dds",
                "graphics/packs/highres-4x-hd/demo.dds",
                "luclin.dat",
                "maps/demo.txt",
                "maps/demo_1.txt",
                "shared.dat",
                "uifiles/demo-duxaui/demo.xml",
                "uifiles/demo-rustle-4k/demo.xml",
                "uifiles/demo-rustle/demo.xml"
            ]
        );
        let expanded = check(&demo(), &["luclin"]).unwrap();
        assert_eq!(
            expanded
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            ["classic.dat", "core.dat", "luclin.dat", "shared.dat"]
        );
        assert_eq!(
            expanded.excluded,
            [
                "demo.dds",
                "graphics/packs/eq-classic-hd/demo.dds",
                "graphics/packs/highres-4x-hd/demo.dds",
                "maps/demo.txt",
                "maps/demo_1.txt",
                "uifiles/demo-duxaui/demo.xml",
                "uifiles/demo-rustle-4k/demo.xml",
                "uifiles/demo-rustle/demo.xml"
            ]
        );
    }

    #[test]
    fn map_packs_and_skins_can_be_selected_independently() {
        for (id, path, kind) in [
            ("maps", "maps/demo.txt", Kind::Map),
            ("maps-labels", "maps/demo_1.txt", Kind::Map),
            ("skin-duxaui", "uifiles/demo-duxaui/demo.xml", Kind::Skin),
            ("skin-rustle", "uifiles/demo-rustle/demo.xml", Kind::Skin),
            (
                "skin-rustle-4k",
                "uifiles/demo-rustle-4k/demo.xml",
                Kind::Skin,
            ),
        ] {
            let selected = check(&demo(), &[id]).unwrap();
            assert_eq!(selected.files.len(), 3);
            assert_eq!(selected.files[2].component, id);
            assert_eq!(selected.files[2].path, path);
            assert_eq!(selected.files[2].kind, kind);
        }
        let pair = check(&demo(), &["maps-labels", "skin-rustle-4k"]).unwrap();
        assert_eq!(pair.files.len(), 4);
        assert_eq!(
            pair.excluded,
            [
                "demo.dds",
                "graphics/packs/eq-classic-hd/demo.dds",
                "graphics/packs/highres-4x-hd/demo.dds",
                "luclin.dat",
                "maps/demo.txt",
                "shared.dat",
                "uifiles/demo-duxaui/demo.xml",
                "uifiles/demo-rustle/demo.xml"
            ]
        );
    }

    #[test]
    fn demo_contents_with_all_optional_layers() {
        let mut extras = vec![
            "luclin",
            "maps",
            "maps-labels",
            "skin-duxaui",
            "skin-rustle",
            "skin-rustle-4k",
            "eq-classic-hd",
            "highres-4x-hd",
        ];
        let all = check(&demo(), &extras).unwrap();
        extras.reverse();
        extras.push("luclin");
        assert_eq!(all, check(&demo(), &extras).unwrap());
        assert_eq!(all.files.len(), 11);
        assert_eq!(all.excluded, ["demo.dds"]);
        assert!(all.files.iter().any(|f| f.kind == Kind::Map));
        assert!(all.files.iter().any(|f| f.kind == Kind::Skin));
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("payload");
        let control = crate::Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        };
        for f in all.files {
            std::fs::write(&path, &f.path).unwrap();
            assert_eq!(f.size, f.path.len() as u64);
            assert_eq!(f.sha256, crate::hash_file(&path, &control).unwrap());
        }
    }

    #[test]
    fn explicit_overrides_and_forks() {
        let mut doc = demo();
        for id in ["a", "b"] {
            doc["components"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":id,"type":"map_pack","stock":true,"requires":["maps"],"overrides":["maps"]}));
            doc["profiles"][0]["optional"]
                .as_array_mut()
                .unwrap()
                .push(json!(id));
            doc["sections"][1]["entries"]
                .as_array_mut()
                .unwrap()
                .push(json!(id));
            let mut file = doc["files"][4].clone();
            file["component"] = json!(id);
            file["sha256"] = json!(id.repeat(64));
            doc["files"].as_array_mut().unwrap().push(file);
        }
        let single = check(&doc, &["a"]).unwrap();
        assert_eq!(single.files.len(), 3);
        assert_eq!(single.files[2].sha256, "a".repeat(64));
        assert!(check(&doc, &["a", "b"]).is_err());
        doc["files"].as_array_mut().unwrap().reverse();
        assert!(check(&doc, &["b", "a"]).is_err());
        assert_eq!(single, check(&doc, &["a"]).unwrap());
        let layer = doc["components"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == "a")
            .unwrap();
        layer["overrides"] = json!([]);
        assert!(check(&doc, &["a"]).is_err());
    }

    #[test]
    fn reject_incompatible_choices() {
        assert!(resolve(DEMO, "unknown", &[]).is_err());
        assert!(check(&demo(), &["shared"]).is_err());
        assert!(check(&demo(), &["unknown"]).is_err());
        let mut doc = demo();
        doc["profiles"][0]["server"] = json!("quarm");
        assert!(check(&doc, &[]).is_err());
        doc["generation"] = json!("takp");
        doc["profiles"][1]["server"] = json!("quarm");
        assert!(check(&doc, &[]).is_ok());
        doc["profiles"][0]["executable"] = json!("../../evil");
        assert!(check(&doc, &[]).is_err());
    }

    #[test]
    fn reject_invalid_metadata_even_in_deselected_layers() {
        for (pointer, value) in [
            ("/schema", json!(1)),
            ("/revision", json!("")),
            ("/components/0/id", json!("maps")),
            ("/components/1/requires", json!(["classic"])),
            ("/components/1/requires", json!(["missing"])),
            ("/components/2/requires", json!(["luclin"])),
            ("/files/5/sha256", json!("ff")),
            ("/files/5/sha256", json!("z".repeat(64))),
            ("/files/5/component", json!("missing")),
            ("/files/5/path", json!("../x")),
            ("/files/5/path", json!("CORE.dat")),
            ("/files/5/path", json!("MAPS/alt.txt")),
            ("/files/5/path", json!("maps")),
            ("/files/5/path", json!("core.dat/a")),
            ("/files/6/path", json!("maps/demo.txt")),
        ] {
            let mut doc = demo();
            *doc.pointer_mut(pointer).unwrap() = value;
            assert!(check(&doc, &[]).is_err(), "accepted {pointer}");
        }
        let mut doc = demo();
        doc["unknown"] = json!(1);
        let parsed = Parsed::parse(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert!(parsed.check_publication().is_err());
    }
}

// Installed receipts use canonical server IDs.
fn canonical_server_id(id: &str, version: u32) -> bool {
    id == format!("p99-v{version}")
}
