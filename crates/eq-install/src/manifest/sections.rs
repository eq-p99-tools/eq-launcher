//! Typed launcher sections. The inventory reader supplies entry types and placement.
//! Section membership is presentation data. It never authorizes a file write.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionId {
    GameClient,
    Content,
    Maps,
    Skins,
    Graphics,
    Overlays,
    Cursor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChoiceKind {
    Required,
    /// A radio group with an explicit, named stock alternative.
    One {
        stock: String,
    },
    OneOrNone,
    Many,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    Standard,
    Swatches,
}

#[derive(Clone, Debug)]
pub struct Section {
    pub id: SectionId,
    pub key: String,
    pub unavailable: Vec<String>,
    pub label: String,
    pub position: usize,
    pub kind: ChoiceKind,
    pub presentation: Presentation,
    pub hint: Option<String>,
    /// Indices into the profile choices, retaining their stable order.
    pub entries: Vec<usize>,
}

#[derive(Clone, Copy)]
pub enum Client<'a> {
    Unbound,
    Titanium {
        stock: &'a BTreeSet<String>,
    },
    Ma {
        stock: &'a BTreeSet<String>,
        protected: bool,
    },
}

impl Client<'_> {
    pub fn visible(self, item: &Choice) -> bool {
        match self {
            Self::Unbound => item.entry_type != EntryType::Cursor,
            Self::Titanium { stock }
            | Self::Ma {
                stock,
                protected: true,
            } => item.entry_type == EntryType::Cursor || !stock.contains(&item.id),
            Self::Ma {
                protected: false, ..
            } => true,
        }
    }
}

/// An entry's role is independent of the section where it appears.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryType {
    Content,
    ServerLayer,
    MapPack,
    UiSkin,
    GraphicsPack { native_pack: Option<String> },
    TextureAddon,
    Cursor,
}

impl Choice {
    pub fn native_pack(&self) -> Option<&str> {
        match &self.entry_type {
            EntryType::GraphicsPack { native_pack } => native_pack.as_deref(),
            _ => None,
        }
    }
}

impl SectionId {
    fn kind(self, original: bool, client: Client<'_>) -> ChoiceKind {
        match (self, client) {
            (Self::Maps, Client::Titanium { .. }) => ChoiceKind::One {
                stock: "Stock maps".into(),
            },
            (Self::Graphics, Client::Titanium { .. }) => ChoiceKind::One {
                stock: "Original graphics".into(),
            },
            (Self::Graphics, _) if original => ChoiceKind::OneOrNone,
            (Self::Cursor, _) => ChoiceKind::OneOrNone,
            _ => ChoiceKind::Many,
        }
    }
}

/// Assemble visible rows in position order for the current binding. The
/// profile choices remain intact when a row or a stock entry is hidden.
pub fn layout(options: &[Choice], original: bool, client: Client<'_>) -> Vec<Section> {
    use SectionId::*;
    [
        (Content, "Content"),
        (Maps, "Map packs"),
        (Skins, "UI skins"),
        (Graphics, "Graphics packs"),
        (Overlays, "Texture add-ons"),
        (Cursor, "Cursor"),
    ]
    .into_iter()
    .enumerate()
    .filter_map(|(position, (id, label))| {
        let kind = id.kind(original, client);
        let entries: Vec<_> = options
            .iter()
            .enumerate()
            .filter(|(_, o)| o.section == id && client.visible(o))
            .map(|(index, _)| index)
            .collect();
        // Titanium still offers stock when there are no alternative packs.
        if entries.is_empty() && !matches!(kind, ChoiceKind::One { .. }) {
            return None;
        }
        Some(Section {
            id,
            key: format!("{id:?}"),
            unavailable: vec![],
            label: label.into(),
            position,
            kind,
            entries,
            presentation: if id == Cursor {
                Presentation::Swatches
            } else {
                Presentation::Standard
            },
            hint: (id == Graphics && original).then(|| "Choose one or none".into()),
        })
    })
    .collect()
}

/// Change an installation checkbox. Explicit Titanium activation requests
/// are separate, even when they refer to the same pack.
pub fn toggle(
    options: &[Choice],
    original: bool,
    extras: &mut BTreeSet<String>,
    index: usize,
    enabled: bool,
) -> bool {
    let item = &options[index];
    if !enabled {
        extras.remove(&item.id);
        return false;
    }
    let section = item.section;
    let mut replaced = false;
    if section.kind(original, Client::Unbound) == ChoiceKind::OneOrNone {
        for other in options
            .iter()
            .filter(|o| o.section == section && o.id != item.id)
        {
            replaced |= extras.remove(&other.id);
        }
    }
    extras.insert(item.id.clone());
    replaced
}

impl Parsed {
    pub fn profile_options(&self, profile: &str) -> Result<(Vec<Choice>, BTreeSet<String>)> {
        let mut options = self.choices(profile)?;
        // Ranked choices come first, with profile order breaking ties.
        options.sort_by_key(|o| (o.order.is_none(), o.order));
        let defaults = options
            .iter()
            .filter(|o| o.default)
            .map(|o| o.id.clone())
            .collect();
        Ok((options, defaults))
    }
}

#[test]
fn section_positions_survive_hidden_rows() -> Result<()> {
    use SectionId::*;
    let doc = Parsed::parse(include_bytes!("../../../../fixtures/sections.json"))?;
    let (options, _) = doc.profile_options("titanium-graphics")?;
    let original = doc.single_graphics("titanium-graphics")?;
    let stock = BTreeSet::new();
    let unbound = layout(&options, original, Client::Unbound);
    assert_eq!(unbound.len(), 1);
    assert_eq!(unbound[0].id, Graphics);
    assert_eq!(unbound[0].kind, ChoiceKind::OneOrNone);
    let bound = layout(&options, original, Client::Titanium { stock: &stock });
    assert_eq!(bound.len(), 2);
    assert_eq!(bound[0].id, Maps);
    assert!(bound[0].entries.is_empty());
    assert_eq!(
        bound[0].kind,
        ChoiceKind::One {
            stock: "Stock maps".into()
        }
    );
    assert_eq!(bound[1].id, Graphics);
    assert_eq!(bound[1].position, unbound[0].position);
    assert_eq!(bound[1].entries, unbound[0].entries);
    assert_eq!(
        bound[1].kind,
        ChoiceKind::One {
            stock: "Original graphics".into()
        }
    );
    Ok(())
}

#[test]
fn inventory_assigns_roles_independently_of_the_display_row() -> Result<()> {
    let doc = Parsed::parse(include_bytes!("../../../../fixtures/sections.json"))?;
    let options = doc.choices("zone-and-pack-audit")?;
    for (id, role, section) in [
        ("kunark", EntryType::Content, SectionId::Content),
        ("p99-v64", EntryType::ServerLayer, SectionId::Content),
        ("brewalls", EntryType::MapPack, SectionId::Maps),
        ("skin-duxaui", EntryType::UiSkin, SectionId::Skins),
        (
            "eq-classic-hd",
            EntryType::GraphicsPack { native_pack: None },
            SectionId::Graphics,
        ),
        (
            "better-elementals",
            EntryType::TextureAddon,
            SectionId::Overlays,
        ),
        ("custom-arrow", EntryType::Cursor, SectionId::Cursor),
    ] {
        let choice = options.iter().find(|o| o.id == id).unwrap();
        assert_eq!(choice.entry_type, role);
        assert_eq!(choice.section, section);
    }
    let legacy = doc.choices("titanium-graphics")?;
    let pack = legacy
        .iter()
        .find(|o| o.id == "legacy-eq-classic-hd")
        .unwrap();
    assert_eq!(pack.native_pack(), Some("eq-classic-hd"));
    Ok(())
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
            let layout = &doc.layout;
            let t = layout.roles[id].clone();
            let section = match &t {
                EntryType::Cursor => SectionId::Cursor,
                EntryType::MapPack => SectionId::Maps,
                EntryType::UiSkin => SectionId::Skins,
                EntryType::GraphicsPack { .. } => SectionId::Graphics,
                EntryType::TextureAddon => SectionId::Overlays,
                _ => SectionId::Content,
            };
            let entry_type = t;
            Choice {
                entry_type,
                section,
                id: id.clone(),
                label: component.name().to_owned(),
                order: component.order,
                default: component.default,
                publisher: component.publisher.clone().or_else(|| {
                    let pack = super::native_id(&doc.layout, id)?;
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
