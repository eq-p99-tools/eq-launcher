//! Translate v1 inventory conventions into the launcher's ordered choices.
//! Section membership is presentation data. It never authorizes a file write.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionId {
    Content,
    Maps,
    Skins,
    Graphics,
    Overlays,
    Cursor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceKind {
    /// A radio group with an explicit, named stock alternative.
    One {
        stock: &'static str,
    },
    OneOrNone,
    Many,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    Standard,
    Swatches,
}

pub struct Section {
    pub id: SectionId,
    pub label: &'static str,
    pub position: usize,
    pub kind: ChoiceKind,
    pub presentation: Presentation,
    pub hint: Option<&'static str>,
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
            Self::Unbound => !item.cursor,
            Self::Titanium { stock }
            | Self::Ma {
                stock,
                protected: true,
            } => item.cursor || !stock.contains(&item.id),
            Self::Ma {
                protected: false, ..
            } => true,
        }
    }
}

impl Choice {
    fn section(&self) -> SectionId {
        if self.cursor {
            return SectionId::Cursor;
        }
        if self.graphics {
            return if self.overlay {
                SectionId::Overlays
            } else {
                SectionId::Graphics
            };
        }
        match self.kind {
            Kind::Required => SectionId::Content,
            Kind::Map => SectionId::Maps,
            Kind::Skin => SectionId::Skins,
        }
    }

    pub fn native_pack(&self) -> Option<&str> {
        native_id(&self.id)
    }
}

impl SectionId {
    fn kind(self, original: bool, client: Client<'_>) -> ChoiceKind {
        match (self, client) {
            (Self::Maps, Client::Titanium { .. }) => ChoiceKind::One {
                stock: "Stock maps",
            },
            (Self::Graphics, Client::Titanium { .. }) => ChoiceKind::One {
                stock: "Original graphics",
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
            .filter(|(_, o)| o.section() == id && client.visible(o))
            .map(|(index, _)| index)
            .collect();
        // Titanium still offers stock when there are no alternative packs.
        if entries.is_empty() && !matches!(kind, ChoiceKind::One { .. }) {
            return None;
        }
        Some(Section {
            id,
            label,
            position,
            kind,
            entries,
            presentation: if id == Cursor {
                Presentation::Swatches
            } else {
                Presentation::Standard
            },
            hint: (id == Graphics && original).then_some("Choose one or none"),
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
    let section = item.section();
    let mut replaced = false;
    if section.kind(original, Client::Unbound) == ChoiceKind::OneOrNone {
        for other in options
            .iter()
            .filter(|o| o.section() == section && o.id != item.id)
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
        .map(|id| Choice {
            id: id.clone(),
            label: index[id].name().to_owned(),
            order: index[id].order,
            default: index[id].default,
            publisher: index[id].publisher.clone().or_else(|| {
                let pack = native_id(id)?;
                let pack = doc.components.iter().find(|c| c.id == pack)?;
                (index[id].graphics && pack.graphics)
                    .then(|| pack.publisher.clone())
                    .flatten()
            }),
            graphics: index[id].graphics,
            overlay: index[id].overlay,
            // Use the cursor inventory already checked by cursors::validate.
            cursor: doc.cursors.contains(id),
            requires: index[id]
                .requires
                .iter()
                .map(|dep| index[dep])
                .filter(|dep| dep.map_for.is_none())
                .map(|dep| dep.name().to_owned())
                .collect(),
            kind: kinds.get(id).copied().unwrap_or(&Kind::Required).clone(),
        })
        .collect())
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
            stock: "Stock maps"
        }
    );
    assert_eq!(bound[1].id, Graphics);
    assert_eq!(bound[1].position, unbound[0].position);
    assert_eq!(bound[1].entries, unbound[0].entries);
    assert_eq!(
        bound[1].kind,
        ChoiceKind::One {
            stock: "Original graphics"
        }
    );
    Ok(())
}
