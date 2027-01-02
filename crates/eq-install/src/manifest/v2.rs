//! The signed file list has one schema. File roles determine the permitted
//! locations and the in-memory inventory used for installation.
use super::*;
use sections::{ChoiceKind, Client, EntryType, Presentation, Section, SectionId};

#[derive(Debug)]
pub(crate) struct Unsupported;
impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This file list needs a newer launcher")
    }
}
impl std::error::Error for Unsupported {}

pub(super) fn enabled() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    revision: String,
    generation: String,
    profiles: Vec<Profile>,
    components: Vec<Component>,
    #[serde(default)]
    items: Vec<Program>,
    #[serde(default)]
    sections: Vec<Row>,
    #[serde(default)]
    compositions: Vec<Composition>,
    files: Vec<File>,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub path: String,
    pub component: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Package {
    #[serde(default = "enabled")]
    enabled: bool,
    url: String,
    size: u64,
    sha256: String,
    disable: Vec<String>,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Content,
    MapPack,
    MapPart,
    Cursor,
    GraphicsPack,
    GraphicsReplacement,
    TextureAddon,
    ServerLayer,
    UiSkin,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    One,
    OneOrNone,
    Many,
    Actions,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Page {
    #[default]
    Files,
    Play,
    Tools,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum View {
    #[default]
    Standard,
    Swatches,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    #[serde(default, deserialize_with = "condition")]
    client: Option<String>,
    profile: Option<String>,
    maps_protected: Option<bool>,
    hidden: Option<bool>,
    choice: Option<Mode>,
    stock: Option<String>,
    hint: Option<String>,
}
fn condition<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
impl Rule {
    fn matches(&self, client: &str, profile: &str, protected: bool) -> bool {
        self.client.as_deref().is_none_or(|v| v == client)
            && self.profile.as_deref().is_none_or(|v| v == profile)
            && self.maps_protected.is_none_or(|v| v == protected)
    }
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    label: String,
    entries: Vec<String>,
    choice: Mode,
    stock: Option<String>,
    hint: Option<String>,
    #[serde(default)]
    page: Page,
    #[serde(default)]
    view: View,
    #[serde(default)]
    when: Vec<Rule>,
}
impl Row {
    fn effective(
        &self,
        client: &str,
        profile: &str,
        protected: bool,
    ) -> (Mode, Option<&str>, Option<&str>, bool) {
        let (mut choice, mut stock, mut hint, mut hidden) = (
            self.choice,
            self.stock.as_deref(),
            self.hint.as_deref(),
            false,
        );
        for rule in self
            .when
            .iter()
            .filter(|r| r.matches(client, profile, protected))
        {
            choice = rule.choice.unwrap_or(choice);
            stock = rule.stock.as_deref().or(stock);
            hint = rule.hint.as_deref().or(hint);
            hidden = rule.hidden.unwrap_or(hidden);
        }
        (choice, stock, hint, hidden)
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProgramType {
    Client,
    Tool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Program {
    id: String,
    label: String,
    #[serde(rename = "type")]
    kind: ProgramType,
    source: String,
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default)]
    when: Vec<Rule>,
    #[serde(default, rename = "default")]
    _default: bool,
}
#[derive(Clone, Debug)]
struct Item {
    label: String,
    when: Vec<Rule>,
    action: Option<ClientAction>,
}
#[derive(Clone, Debug, Default)]
pub struct Layout {
    rows: Vec<Row>,
    items: BTreeMap<String, Item>,
    paused: BTreeSet<String>,
    pub(super) roles: BTreeMap<String, EntryType>,
}
fn label_ok(l: &str) -> bool {
    !l.trim().is_empty() && l.len() <= 100 && !l.chars().any(char::is_control)
}
impl Layout {
    fn item(
        &mut self,
        id: &str,
        label: &str,
        when: Vec<Rule>,
        active: bool,
        action: Option<ClientAction>,
    ) -> Result<()> {
        ensure!(
            valid_id(id) && id.len() <= 100 && label_ok(label) && when.len() <= 32,
            "Invalid item {id}"
        );
        ensure!(
            self.items
                .insert(
                    id.into(),
                    Item {
                        label: label.into(),
                        when,
                        action
                    }
                )
                .is_none(),
            "Duplicate ID {id}"
        );
        if !active {
            self.paused.insert(id.into());
        }
        Ok(())
    }
    fn validate(&self, profiles: &[Profile]) -> Result<()> {
        let mut ids = BTreeSet::new();
        for id in self.items.keys().chain(self.rows.iter().map(|r| &r.id)) {
            ensure!(
                valid_id(id) && id.len() <= 100 && ids.insert(id.to_ascii_lowercase()),
                "Duplicate or invalid ID {id}"
            );
        }
        let mut listed = BTreeSet::new();
        for row in &self.rows {
            ensure!(
                label_ok(&row.label) && row.when.len() <= 32,
                "Invalid section"
            );
            let mut maps = false;
            let mut graphics = false;
            for id in &row.entries {
                ensure!(
                    self.items.contains_key(id) && listed.insert(id),
                    "Unknown or repeated entry {id}"
                );
                maps |= matches!(self.roles.get(id), Some(EntryType::MapPack));
                graphics |= matches!(self.roles.get(id), Some(EntryType::GraphicsPack { .. }));
            }
            ensure!(!(maps && graphics), "Separate maps and graphics");
            if maps || graphics {
                ensure!(row.page == Page::Files, "Pack outside Files");
            }
            if row.page != Page::Files {
                continue;
            }
            for p in profiles {
                for (client, protected) in [
                    ("none", false),
                    ("titanium", false),
                    ("ma", false),
                    ("ma", true),
                ] {
                    let (choice, stock, _, _) = row.effective(client, &p.id, protected);
                    if choice == Mode::One {
                        ensure!(
                            stock.is_some_and(label_ok),
                            "Missing stock text in {}",
                            row.id
                        );
                    }
                    if (maps || graphics) && client == "titanium" {
                        ensure!(choice == Mode::One, "Missing Titanium switch in {}", row.id);
                    }
                }
            }
        }
        Ok(())
    }
}

impl Component {
    fn role(&self) -> Result<EntryType> {
        use Role::*;
        ensure!(
            self.package.is_none() || self.role == ServerLayer,
            "Package outside server layer"
        );
        ensure!(
            self.replaces.is_some() == (self.role == GraphicsReplacement),
            "Invalid replacement"
        );
        Ok(match self.role {
            Content => EntryType::Content,
            MapPack | MapPart => EntryType::MapPack,
            UiSkin => EntryType::UiSkin,
            GraphicsPack | GraphicsReplacement => EntryType::GraphicsPack {
                native_pack: self.replaces.clone(),
            },
            TextureAddon => EntryType::TextureAddon,
            Cursor => EntryType::Cursor,
            ServerLayer => EntryType::ServerLayer,
        })
    }
    fn entry(&self, f: File) -> Result<Entry> {
        use Role::*;
        let path = f.path.as_str();
        let asset = || {
            path.split_once('/').is_none_or(|(dir, _)| {
                matches!(
                    dir,
                    "EnvEmitterEffects" | "Resources" | "SpellEffects" | "RenderEffects" | "sounds"
                )
            })
        };
        let (kind, valid) = match self.role {
            Content if self.id == "titanium" => (crate::titanium::discs::kind(path), true),
            Content => (Kind::Required, asset()),
            MapPart | MapPack if self.stock || self.role == MapPart => (
                Kind::Map,
                path.strip_prefix("maps/").is_some_and(|p| !p.contains('/')),
            ),
            MapPack | MapPart => (
                Kind::Map,
                path.starts_with(&format!("maps/packs/{}/", self.id)),
            ),
            UiSkin => (Kind::Skin, path.starts_with("uifiles/")),
            GraphicsReplacement => (Kind::Required, !path.contains('/')),
            GraphicsPack | TextureAddon => (
                Kind::Skin,
                path.starts_with(&format!("graphics/packs/{}/", self.id)),
            ),
            Cursor => (
                Kind::Skin,
                path.starts_with(&format!("cursors/{}/", self.id)),
            ),
            ServerLayer if self.ui_files.contains(path) => {
                (Kind::Skin, path.starts_with("uifiles/"))
            }
            ServerLayer => (Kind::Required, asset()),
        };
        ensure!(valid, "Wrong destination for {}: {path}", self.id);
        Ok(Entry {
            path: f.path,
            component: f.component,
            sha256: f.sha256,
            size: f.size,
            kind,
        })
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Manifest> {
    let mut d: Document = serde_json::from_slice(bytes).context(Unsupported)?;
    ensure!(d.schema == 2, Unsupported);
    ensure!(
        d.sections.len() <= 128 && d.components.len() <= 4096 && d.items.len() <= 256,
        "Inventory too large"
    );
    let mut layout = Layout {
        rows: d.sections,
        ..Default::default()
    };
    let mut p99 = None;
    let mut server = false;
    for c in &mut d.components {
        let role = c.role()?;
        c.graphics = matches!(
            role,
            EntryType::GraphicsPack { .. } | EntryType::TextureAddon
        );
        c.overlay = role == EntryType::TextureAddon;
        let rules = std::mem::take(&mut c.when);
        layout.item(&c.id, c.name(), rules, c.enabled, None)?;
        if role == EntryType::ServerLayer {
            let version = c.version.context("Missing server version")?;
            ensure!(
                !server && c.server.as_deref() == Some("p99") && version >= 62,
                "Invalid server layer"
            );
            server = true;
            if let Some(pkg) = c.package.take() {
                p99 = Some(P99Release {
                    version,
                    enabled: pkg.enabled && c.enabled,
                    url: pkg.url,
                    size: pkg.size,
                    sha256: pkg.sha256,
                    disable: pkg.disable,
                });
            }
        }
        layout.roles.insert(c.id.clone(), role);
    }
    for item in d.items {
        let action = match (item.kind, item.id.as_str(), item.source.as_str()) {
            (ProgramType::Client, "titanium", "local") => Some(ClientAction::Titanium),
            (ProgramType::Client, "ma", "ma-client") => Some(ClientAction::Ma),
            (ProgramType::Tool, "proxy", "resources/proxy")
            | (ProgramType::Tool, "ninjalooter", "resources/ninjalooter") => None,
            _ => anyhow::bail!(Unsupported),
        };
        layout.item(&item.id, &item.label, item.when, item.enabled, action)?;
    }
    layout.validate(&d.profiles)?;
    for c in &d.components {
        if let Some(base) = &c.replaces {
            ensure!(
                matches!(
                    layout.roles.get(base),
                    Some(EntryType::GraphicsPack { native_pack: None })
                ),
                "Unknown replacement base"
            );
        }
    }
    loop {
        let count = layout.paused.len();
        for c in &d.components {
            if c.requires
                .iter()
                .chain(&c.overrides)
                .chain(&c.replaces)
                .chain(&c.map_for)
                .any(|id| layout.paused.contains(id))
            {
                layout.paused.insert(c.id.clone());
            }
        }
        if count == layout.paused.len() {
            break;
        }
    }
    let index: BTreeMap<_, _> = d.components.iter().map(|c| (&c.id, c)).collect();
    let files = d
        .files
        .into_iter()
        .map(|f| {
            index
                .get(&f.component)
                .context("Unknown file owner")?
                .entry(f)
        })
        .collect::<Result<_>>()?;
    d.profiles
        .retain(|p| !p.components.iter().any(|id| layout.paused.contains(id)));
    for p in &mut d.profiles {
        p.optional.retain(|id| !layout.paused.contains(id));
    }
    d.components.retain(|c| !layout.paused.contains(&c.id));
    let mut files: Vec<Entry> = files;
    files.retain(|f| !layout.paused.contains(&f.component));
    d.compositions
        .retain(|c| !c.overlays.iter().any(|id| layout.paused.contains(id)));
    Ok(Manifest {
        revision: d.revision,
        generation: d.generation,
        components: d.components,
        profiles: d.profiles,
        files,
        compositions: d.compositions,
        p99,
        layout,
        cursors: BTreeSet::new(),
    })
}

impl Parsed {
    // The local disc inventory can describe files outside the download roots.
    // Neither a current nor a historical published catalog can use that owner.
    pub(crate) fn check_download_owners(&self) -> Result<()> {
        ensure!(
            !self.0.layout.roles.contains_key("titanium"),
            "Disc inventory cannot be published"
        );
        Ok(())
    }
    pub(crate) fn inventory(&self) -> BTreeMap<(&str, &str), &Entry> {
        self.0
            .files
            .iter()
            .map(|e| ((e.component.as_str(), e.path.as_str()), e))
            .collect()
    }
    pub(crate) fn paused(&self, id: &str) -> bool {
        self.0.layout.paused.contains(id)
    }

    pub fn section_data(&self) -> Option<Layout> {
        (!self.0.layout.rows.is_empty()).then(|| self.0.layout.clone())
    }
    pub fn check_publication(&self) -> Result<()> {
        let l = &self.0.layout;
        let listed: BTreeSet<_> = l.rows.iter().flat_map(|r| &r.entries).collect();
        for id in self.0.profiles.iter().flat_map(|p| &p.optional) {
            let key = native_id(l, id).unwrap_or(id);
            ensure!(
                listed.iter().any(|x| x.as_str() == key),
                "Unlisted option {id}"
            );
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientAction {
    Titanium,
    Ma,
    Unavailable(&'static str),
}

#[derive(Clone, Debug)]
pub struct ClientRow {
    pub section: Section,
    pub actions: Vec<ClientAction>,
}
impl Default for ClientRow {
    fn default() -> Self {
        Self::new(
            "game",
            "Game client",
            vec![ClientAction::Titanium, ClientAction::Ma],
        )
    }
}
impl ClientRow {
    fn new(key: &str, label: &str, actions: Vec<ClientAction>) -> Self {
        Self {
            section: Section {
                key: key.into(),
                id: SectionId::GameClient,
                label: label.into(),
                position: 0,
                kind: ChoiceKind::Required,
                entries: (0..actions.len()).collect(),
                presentation: Presentation::Standard,
                hint: None,
                unavailable: vec![],
            },
            actions,
        }
    }
}
impl Layout {
    pub fn clients(&self) -> Option<ClientRow> {
        let row = self
            .rows
            .iter()
            .find(|r| r.page == Page::Play && r.choice == Mode::One)?;
        let actions: Vec<_> = row
            .entries
            .iter()
            .filter_map(|id| {
                let action = self.items[id].action?;
                Some(if self.paused.contains(id) {
                    ClientAction::Unavailable("Paused")
                } else {
                    action
                })
            })
            .collect();
        if !actions.contains(&ClientAction::Titanium) {
            return Some(ClientRow::default());
        }
        Some(ClientRow::new(&row.id, &row.label, actions))
    }
    pub fn sections(&self, options: &[Choice], profile: &str, client: Client<'_>) -> Vec<Section> {
        let (name, protected) = match client {
            Client::Unbound => ("none", false),
            Client::Titanium { .. } => ("titanium", false),
            Client::Ma { protected, .. } => ("ma", protected),
        };
        let mut out = vec![];
        for (position, row) in self.rows.iter().enumerate() {
            if row.page != Page::Files {
                continue;
            }
            let (mode, stock, hint, hidden) = row.effective(name, profile, protected);
            if hidden {
                continue;
            }
            let mut unavailable = vec![];
            let mut entries = vec![];
            let mut id = SectionId::Content;
            for key in &row.entries {
                let item = &self.items[key];
                if item
                    .when
                    .iter()
                    .filter(|r| r.matches(name, profile, protected))
                    .filter_map(|r| r.hidden)
                    .next_back()
                    == Some(true)
                {
                    continue;
                }
                if self.paused.contains(key) {
                    unavailable.push(format!("{} (Paused)", item.label));
                    continue;
                }
                if let Some(i) = options
                    .iter()
                    .position(|o| o.id == *key || o.native_pack() == Some(key))
                {
                    id = options[i].section;
                    entries.push(i);
                } else if matches!(self.roles.get(key), Some(EntryType::GraphicsPack { .. })) {
                    id = SectionId::Graphics;
                } else if matches!(self.roles.get(key), Some(EntryType::MapPack)) {
                    id = SectionId::Maps;
                }
            }
            let kind = match mode {
                Mode::One => ChoiceKind::One {
                    stock: stock.unwrap_or_default().into(),
                },
                Mode::OneOrNone => ChoiceKind::OneOrNone,
                _ => ChoiceKind::Many,
            };
            if entries.is_empty() && unavailable.is_empty() && mode != Mode::One {
                continue;
            }
            out.push(Section {
                id,
                position,
                entries,
                unavailable,
                key: row.id.clone(),
                label: row.label.clone(),
                kind,
                hint: hint.map(str::to_owned),
                presentation: if row.view == View::Swatches {
                    Presentation::Swatches
                } else {
                    Presentation::Standard
                },
            });
        }
        out
    }
}

impl From<&Entry> for File {
    fn from(e: &Entry) -> Self {
        Self {
            path: e.path.clone(),
            component: e.component.clone(),
            size: e.size,
            sha256: e.sha256.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn sample() -> Value {
        serde_json::from_slice(include_bytes!("../../../../fixtures/sections.json")).unwrap()
    }
    fn parse(v: &Value) -> Result<Parsed> {
        Parsed::parse(&serde_json::to_vec(v)?)
    }
    #[test]
    fn rejects_unknown_fields_types_and_program_sources() {
        for (ptr, value) in [
            ("/schema", json!(1)),
            ("/items/1/source", json!("other")),
            ("/components/1/type", json!("unknown")),
            ("/sections/1/choice", json!("unknown")),
        ] {
            let mut v = sample();
            *v.pointer_mut(ptr).unwrap() = value;
            assert!(parse(&v).err().unwrap().is::<Unsupported>());
        }
        for ptr in ["", "/components/0", "/files/0", "/sections/2/when/0"] {
            let mut v = sample();
            v.pointer_mut(ptr).unwrap()["extra"] = true.into();
            assert!(parse(&v).is_err());
        }
    }
    #[test]
    fn disc_inventory_is_local_only() -> Result<()> {
        let doc = parse(&json!({
            "schema":2,"generation":"titanium","revision":"local",
            "profiles":[{"id":"titanium","server":"eqemu","executable":"original","components":["titanium"]}],
            "components":[{"id":"titanium","type":"content"}],
            "files":[{"component":"titanium","path":"eqgame.exe","size":1,"sha256":"0".repeat(64)}]
        }))?;
        assert!(doc.check_download_owners().is_err());
        parse(&sample())?.check_download_owners()
    }
    #[test]
    fn local_client_survives_pause() -> Result<()> {
        let mut v = sample();
        v["items"][0]["enabled"] = false.into();
        v["components"][0]["enabled"] = false.into();
        let doc = parse(&v)?;
        let layout = doc.section_data().unwrap();
        assert_eq!(
            layout.clients().unwrap().actions,
            ClientRow::default().actions
        );
        assert!(
            !doc.choices("zone-and-pack-audit")?
                .iter()
                .any(|o| o.id == "brewalls")
        );
        Ok(())
    }
    #[test]
    fn publication_rejects_broken_titanium_switches() {
        let mut v = sample();
        v["sections"][2]["when"][0]["stock"] = " ".into();
        assert!(parse(&v).is_err());
        let mut v = sample();
        v["sections"][4]["when"] = json!([]);
        assert!(parse(&v).is_err());
        let mut v = sample();
        let pack = v["sections"][4]["entries"]
            .as_array_mut()
            .unwrap()
            .pop()
            .unwrap();
        v["sections"][2]["entries"]
            .as_array_mut()
            .unwrap()
            .push(pack);
        assert!(parse(&v).is_err());
    }
}
