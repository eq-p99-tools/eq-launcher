//! Translate the conventions of schema 1 into typed choices once at load time.
//! File authorization remains with the manifest and installation validators.
use super::sections::{EntryType, SectionId};
use super::*;

impl Profile {
    pub(super) fn single_graphics(&self) -> bool {
        self.executable == "original"
    }
}

pub(crate) fn native_id(id: &str) -> Option<&str> {
    id.strip_prefix("legacy-")
}

pub(crate) fn legacy_id(id: &str) -> String {
    format!("legacy-{id}")
}

// Only a required server layer or an explicit selection has authority over
// other layers. A pack cannot acquire it through a dependency.
pub(crate) fn p99_version(id: &str) -> bool {
    id.strip_prefix("p99-v").is_some_and(|n| {
        !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<u32>().is_ok()
    })
}

fn placement(component: &Component, kind: &Kind, cursor: bool) -> (EntryType, SectionId) {
    if cursor {
        return (EntryType::Cursor, SectionId::Cursor);
    }
    if component.graphics {
        return if component.overlay {
            (EntryType::TextureAddon, SectionId::Overlays)
        } else {
            (
                EntryType::GraphicsPack {
                    native_pack: native_id(&component.id).map(str::to_owned),
                },
                SectionId::Graphics,
            )
        };
    }
    match kind {
        Kind::Required if p99_version(&component.id) => {
            (EntryType::ServerLayer, SectionId::Content)
        }
        Kind::Required => (EntryType::Content, SectionId::Content),
        Kind::Map => (EntryType::MapPack, SectionId::Maps),
        Kind::Skin => (EntryType::UiSkin, SectionId::Skins),
    }
}

pub(super) fn choices_for(doc: &Manifest, profile: &str) -> Result<Vec<Choice>> {
    let mut kinds = BTreeMap::new();
    for file in &doc.files {
        let kind = kinds.entry(&file.component).or_insert(&file.kind);
        if *kind != &file.kind {
            *kind = &Kind::Required;
        }
    }
    let index: BTreeMap<_, _> = doc.components.iter().map(|c| (&c.id, c)).collect();
    Ok(doc
        .profile(profile)?
        .optional
        .iter()
        .map(|id| {
            let component = index[id];
            let kind = kinds.get(id).copied().unwrap_or(&Kind::Required);
            let cursor = doc.cursors.contains(id);
            let (entry_type, section) = if let Some(layout) = &doc.layout {
                let t = layout.roles[id].clone();
                let section = match &t {
                    EntryType::Cursor => SectionId::Cursor,
                    EntryType::MapPack => SectionId::Maps,
                    EntryType::UiSkin => SectionId::Skins,
                    EntryType::GraphicsPack { .. } => SectionId::Graphics,
                    EntryType::TextureAddon => SectionId::Overlays,
                    _ => SectionId::Content,
                };
                (t, section)
            } else {
                placement(component, kind, cursor)
            };
            Choice {
                entry_type,
                section,
                id: id.clone(),
                label: component.name().to_owned(),
                order: component.order,
                default: component.default,
                publisher: component.publisher.clone().or_else(|| {
                    let pack = super::native_id(doc.layout.as_ref(), id)?;
                    let pack = doc.components.iter().find(|c| c.id == pack)?;
                    (component.graphics && pack.graphics)
                        .then(|| pack.publisher.clone())
                        .flatten()
                }),
                graphics: component.graphics,
                overlay: component.overlay,
                cursor,
                requires: component
                    .requires
                    .iter()
                    .map(|dep| index[dep])
                    .filter(|dep| dep.map_for.is_none())
                    .map(|dep| dep.name().to_owned())
                    .collect(),
                kind: kind.clone(),
            }
        })
        .collect())
}
