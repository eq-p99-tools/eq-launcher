//! The signed file list has one schema. File roles determine the permitted
//! locations and the in-memory inventory used for installation.
use super::*;
use sections::{ChoiceKind, Client, EntryType, Presentation, Section, SectionId};

mod unique;
pub(crate) use unique::Unique;
type Extra = BTreeMap<String, serde::de::IgnoredAny>;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Extensions {
    #[serde(default)]
    pub(crate) needs: Vec<String>,
    #[serde(flatten)]
    pub(crate) extra: Extra,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reason {
    Paused,
    Upgrade,
}

impl Reason {
    fn label(self) -> &'static str {
        match self {
            Self::Paused => "Paused",
            Self::Upgrade => "Needs a newer launcher",
        }
    }
}

pub const PAUSED_MESSAGE: &str = "The main file list is paused. Local play is still available.";
pub const UPGRADE_MESSAGE: &str = "This file list needs a newer launcher";

#[derive(Debug)]
pub(crate) struct Paused;
impl std::fmt::Display for Paused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(PAUSED_MESSAGE)
    }
}
impl std::error::Error for Paused {}

#[derive(Debug)]
pub(crate) struct Unsupported;
impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(UPGRADE_MESSAGE)
    }
}
impl std::error::Error for Unsupported {}

pub(super) fn enabled() -> bool {
    true
}
#[derive(Deserialize)]
struct Document {
    #[serde(flatten)]
    extensions: Extensions,
    schema: u32,
    revision: String,
    generation: String,
    profiles: Vec<serde_json::Value>,
    #[serde(deserialize_with = "components")]
    components: Vec<Component>,
    #[serde(default)]
    items: Vec<serde_json::Value>,
    #[serde(default)]
    sections: Vec<serde_json::Value>,
    #[serde(default)]
    compositions: Vec<serde_json::Value>,
    files: Vec<serde_json::Value>,
}
#[derive(Deserialize, serde::Serialize)]
pub struct File {
    #[serde(flatten, skip_serializing)]
    pub(crate) extra: Extra,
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
    #[serde(other)]
    Unknown,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    One,
    OneOrNone,
    Many,
    Actions,
    #[serde(other)]
    Unknown,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Page {
    #[default]
    Files,
    Play,
    Tools,
    #[serde(other)]
    Unknown,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum View {
    #[default]
    Standard,
    Swatches,
    #[serde(other)]
    Unknown,
}
#[derive(Clone, Debug, Deserialize)]
pub(super) struct Rule {
    #[serde(flatten)]
    extensions: Extensions,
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
struct Row {
    #[serde(flatten)]
    extensions: Extensions,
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
    #[serde(other)]
    Unknown,
}
#[derive(Deserialize)]
struct Program {
    #[serde(flatten)]
    extensions: Extensions,
    id: String,
    label: String,
    #[serde(rename = "type")]
    kind: ProgramType,
    #[serde(default)]
    source: serde_json::Value,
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
    unavailable: BTreeMap<String, Reason>,
    publication_errors: Vec<String>,
    unknown_components: BTreeSet<String>,
    tools: BTreeMap<String, Tool>,
    conditions: Vec<(String, String, bool)>,
    pub(super) roles: BTreeMap<String, EntryType>,
}
fn label_ok(l: &str) -> bool {
    !l.trim().is_empty() && l.len() <= 100 && !l.chars().any(char::is_control)
}
impl Layout {
    fn report_fields(&mut self, id: &str, fields: &Extra) {
        self.publication_errors
            .extend(fields.keys().map(|k| format!("{id}.{k}")));
    }

    // Additive metadata is harmless. A future restriction must declare needs.
    // An unknown condition must never broaden the rule it belongs to.
    fn unsupported(&mut self, id: &str, ext: &Extensions, rules: &[Rule]) -> bool {
        self.report_fields(id, &ext.extra);
        let mut unsupported = !ext.needs.is_empty();
        for (n, rule) in rules.iter().enumerate() {
            if let Some(client) = &rule.client {
                self.conditions.push((id.into(), client.clone(), true));
            }
            if let Some(profile) = &rule.profile {
                self.conditions.push((id.into(), profile.clone(), false));
            }
            self.report_fields(&format!("{id}.when[{n}]"), &rule.extensions.extra);
            unsupported |= !rule.extensions.extra.is_empty()
                || !rule.extensions.needs.is_empty()
                || rule.choice == Some(Mode::Unknown);
        }
        unsupported
    }

    fn upgrade(&mut self, id: &str) {
        self.publication_errors
            .push(format!("{id} requires a newer launcher"));
        self.unavailable.insert(id.into(), Reason::Upgrade);
    }

    fn propagate(&mut self, components: &[Component]) {
        // Each state can only progress from available to paused to unsupported.
        loop {
            let mut changed = false;
            for c in components {
                let reason = c
                    .requires
                    .iter()
                    .chain(&c.replaces)
                    .chain(&c.map_for)
                    .filter_map(|id| self.unavailable.get(id))
                    .copied()
                    .max();
                if reason > self.unavailable.get(&c.id).copied()
                    && let Some(reason) = reason
                {
                    self.unavailable.insert(c.id.clone(), reason);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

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
            self.unavailable.entry(id.into()).or_insert(Reason::Paused);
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
            if self.unavailable.contains_key(&row.id) {
                continue;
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
            Unknown => anyhow::bail!(Unsupported),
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
            Unknown => anyhow::bail!(Unsupported),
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

fn needs_upgrade(value: &serde_json::Value) -> bool {
    value
        .get("needs")
        .is_some_and(|n| n.as_array().is_some_and(|a| !a.is_empty()))
}

fn unknown_fields(v: &serde_json::Value, known: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|fields| fields.keys().any(|key| !known.contains(&key.as_str())))
}

// A future condition must never broaden a rule. Reject just the owner
// when a selector, choice or other rule field changes shape.
fn unknown_rules(v: &serde_json::Value) -> bool {
    v.get("when")
        .is_some_and(|rules| Vec::<Rule>::deserialize(rules).is_err())
}

fn new_publisher_fields(v: &serde_json::Value) -> bool {
    unknown_fields(v, &["page", "archives", "files"])
        || v["archives"].as_array().is_some_and(|archives| {
            archives.iter().any(|a| {
                unknown_fields(a, &["url", "sha256", "size", "strip_prefix", "destination"])
            })
        })
}

// Future kinds own their own payload (including fields named "package" or
// "for"). Read only the shared identity and dependency contract for them.
fn components<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<Component>, D::Error> {
    use serde::de::Error;
    Vec::<serde_json::Value>::deserialize(d)?
        .into_iter()
        .map(|mut raw| {
            let role = Role::deserialize(&raw["type"]).map_err(D::Error::custom)?;
            if role == Role::Unknown
                || (role == Role::ServerLayer && raw["server"].as_str().is_some_and(|s| s != "p99"))
            {
                let fields = raw
                    .as_object_mut()
                    .ok_or_else(|| D::Error::custom("Expected component"))?;
                fields.retain(|key, _| matches!(key.as_str(), "id" | "requires" | "label"));
                fields.insert("type".into(), "unknown".into());
            } else if needs_upgrade(&raw)
                || unknown_rules(&raw)
                || new_publisher_fields(&raw["publisher"])
            {
                raw["needs"] = serde_json::json!(["unsupported component metadata"]);
                // Keep ownership, paths, and dependency checks on known kinds.
                raw.as_object_mut().unwrap().retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "type"
                            | "id"
                            | "needs"
                            | "requires"
                            | "overrides"
                            | "server"
                            | "stock"
                            | "for"
                            | "map_for"
                            | "label"
                    )
                });
            }
            serde_json::from_value(raw).map_err(D::Error::custom)
        })
        .collect()
}

fn profiles(
    raw: Vec<serde_json::Value>,
    generation: &str,
    layout: &mut Layout,
) -> Result<Vec<Profile>> {
    let mut profiles = vec![];
    let mut seen = BTreeSet::new();
    for (position, v) in raw.into_iter().enumerate() {
        let id = v["id"].as_str().context("Missing profile ID")?;
        ensure!(
            valid_id(id) && seen.insert(id.to_owned()),
            "Invalid or duplicate profile {id}"
        );
        if needs_upgrade(&v) {
            ensure!(position != 0, Unsupported);
            layout
                .publication_errors
                .push(format!("Unsupported profile {id}"));
            continue;
        }
        let compatible = match v["server"].as_str().context("Missing server")? {
            "p99" => generation == "titanium",
            "quarm" | "takp" => generation == "takp",
            "eqemu" => matches!(generation, "titanium" | "rof2"),
            _ => false,
        };
        if !compatible
            || !matches!(
                v["executable"].as_str().context("Missing executable")?,
                "native" | "original"
            )
        {
            ensure!(position != 0, Unsupported);
            layout
                .publication_errors
                .push(format!("Unsupported profile {id}"));
            continue;
        }
        let p: Profile = serde_json::from_value(v)?;
        layout.report_fields(&p.id, &p.extensions.extra);
        profiles.push(p);
    }
    Ok(profiles)
}

pub(super) fn parse(bytes: &[u8]) -> Result<Manifest> {
    serde_json::from_slice::<Unique>(bytes)?;
    let mut d: Document = serde_json::from_slice(bytes).context(Unsupported)?;
    ensure!(d.schema == 2 && d.extensions.needs.is_empty(), Unsupported);
    ensure!(
        d.sections.len() <= 128 && d.components.len() <= 4096 && d.items.len() <= 256,
        "Inventory too large"
    );
    let mut layout = Layout::default();
    layout.report_fields("manifest", &d.extensions.extra);
    let mut profiles = profiles(d.profiles, &d.generation, &mut layout)?;
    // Dependencies remain strict even for an unavailable component.
    let ids = d.components.iter().map(|c| &c.id).collect();
    Manifest::validate_graph(&d.components, &ids)?;
    for p in &profiles {
        let mut seen = BTreeSet::new();
        for id in p.components.iter().chain(&p.optional) {
            ensure!(
                ids.contains(id) && seen.insert(id),
                "unknown or duplicate component {id} in profile {}",
                p.id
            );
        }
    }
    let mut p99 = None;
    let mut server = false;
    for c in &mut d.components {
        // These fields are derived from the type. They cannot be supplied as metadata.
        ensure!(
            !c.extensions.extra.contains_key("graphics")
                && !c.extensions.extra.contains_key("overlay"),
            "Conflicting role fields on {}",
            c.id
        );
        let rules = std::mem::take(&mut c.when);
        if layout.unsupported(&c.id, &c.extensions, &rules) || c.role == Role::Unknown {
            layout.upgrade(&c.id);
        }
        layout.item(&c.id, c.name(), rules, c.enabled, None)?;
        if c.role == Role::Unknown {
            layout.unknown_components.insert(c.id.clone());
            ensure!(c.package.is_none(), "Package outside server layer");
            continue;
        }
        let role = c.role()?;
        c.graphics = matches!(
            role,
            EntryType::GraphicsPack { .. } | EntryType::TextureAddon
        );
        c.overlay = role == EntryType::TextureAddon;
        if role == EntryType::ServerLayer {
            ensure!(!server, "Duplicate P99 server layer");
            server = true;
            if !c.extensions.needs.is_empty() {
                layout.roles.insert(c.id.clone(), role);
                continue;
            }
            let version = c.version.context("Missing server version")?;
            ensure!(
                c.server.as_deref() == Some("p99") && version >= 62,
                "Invalid server layer"
            );
            if !super::canonical_server_id(&c.id, version) {
                layout
                    .publication_errors
                    .push(format!("Expected p99-v{version} for server layer {}", c.id));
            }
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
    for raw in d.items {
        let kind = ProgramType::deserialize(&raw["type"])?;
        if matches!(kind, ProgramType::Unknown) || needs_upgrade(&raw) || unknown_rules(&raw) {
            let id = raw["id"].as_str().context("Missing item ID")?;
            layout.upgrade(id);
            let action = matches!(kind, ProgramType::Client)
                .then_some(ClientAction::Unavailable(Reason::Upgrade.label()));
            layout.item(
                id,
                raw["label"].as_str().unwrap_or(id),
                vec![],
                true,
                action,
            )?;
            continue;
        }
        let item: Program = serde_json::from_value(raw)?;
        if layout.unsupported(&item.id, &item.extensions, &item.when) {
            layout.upgrade(&item.id);
        }
        let action = match (
            &item.kind,
            item.id.as_str(),
            item.source.as_str().unwrap_or_default(),
        ) {
            (ProgramType::Client, "titanium", "local") => Some(ClientAction::Titanium),
            (ProgramType::Client, "ma", "ma-client") => Some(ClientAction::Ma),
            (ProgramType::Tool, "proxy", "resources/proxy") => {
                layout.tools.insert(item.id.clone(), Tool::Proxy);
                None
            }
            (ProgramType::Tool, "ninjalooter", "resources/ninjalooter") => {
                layout.tools.insert(item.id.clone(), Tool::NinjaLooter);
                None
            }
            _ => {
                layout.upgrade(&item.id);
                matches!(item.kind, ProgramType::Client)
                    .then_some(ClientAction::Unavailable(Reason::Upgrade.label()))
            }
        };
        layout.item(&item.id, &item.label, item.when, item.enabled, action)?;
    }
    for mut raw in d.sections {
        if needs_upgrade(&raw)
            || unknown_rules(&raw)
            || Mode::deserialize(&raw["choice"]).is_err()
            || raw.get("page").is_some_and(|p| {
                p.as_str()
                    .is_some_and(|s| !matches!(s, "play" | "files" | "tools"))
            })
        {
            let fields = raw.as_object_mut().context("Expected section")?;
            fields.retain(|k, _| matches!(k.as_str(), "entries" | "id" | "label"));
            fields.insert("choice".into(), "unknown".into());
        }
        let row: Row = serde_json::from_value(raw)?;
        if row.view == View::Unknown {
            layout
                .publication_errors
                .push(format!("Unknown view for {}", row.id));
        }
        if layout.unsupported(&row.id, &row.extensions, &row.when)
            || row.page == Page::Unknown
            || row.choice == Mode::Unknown
        {
            layout.upgrade(&row.id);
            for id in &row.entries {
                layout
                    .unavailable
                    .entry(id.clone())
                    .or_insert(Reason::Upgrade);
            }
        }
        layout.rows.push(row);
    }
    for (owner, value, is_client) in &layout.conditions {
        let valid = if *is_client {
            value == "none" || layout.items.get(value).is_some_and(|i| i.action.is_some())
        } else {
            profiles.iter().any(|p| p.id == *value)
        };
        if !valid {
            layout
                .publication_errors
                .push(format!("Unknown condition {value} for {owner}"));
        }
    }
    layout.validate(&profiles)?;
    let mut tool_rows = layout.rows.iter().filter(|r| r.page == Page::Tools);
    let tools = tool_rows.next();
    if tool_rows.next().is_some()
        || tools.is_some_and(|r| {
            r.choice != Mode::Actions || r.entries.iter().any(|id| !layout.tools.contains_key(id))
        })
        || layout
            .tools
            .keys()
            .any(|id| !tools.is_some_and(|r| r.entries.contains(id)))
    {
        layout
            .publication_errors
            .push("Tools must occur once in a Tools actions section".into());
    }
    for c in &d.components {
        if let Some(base) = &c.replaces
            && !layout.unavailable.contains_key(base)
        {
            ensure!(
                matches!(
                    layout.roles.get(base),
                    Some(EntryType::GraphicsPack { native_pack: None })
                ),
                "Unknown replacement base"
            );
        }
    }
    let index: BTreeMap<_, _> = d.components.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut files = Vec::new();
    for raw in d.files {
        let owner = raw["component"].as_str().context("Missing file owner")?;
        ensure!(
            raw["path"].as_str().is_some_and(|s| !s.is_empty()),
            "Missing file path"
        );
        let component = index.get(owner).context("Unknown file owner")?;
        if component.role == Role::Unknown {
            continue;
        }
        let f: File = serde_json::from_value(raw)?;
        ensure!(valid_pin(&f.sha256), "Invalid SHA-256");
        validate_path(&f.path)?;
        ensure!(
            !f.extra.contains_key("kind"),
            "File kind is derived from the component"
        );
        if !f.extra.is_empty() {
            layout.report_fields(&f.path, &f.extra);
            layout.upgrade(&f.component);
        }
        files.push(component.entry(f)?);
    }
    let mut compositions = Vec::new();
    for raw in d.compositions {
        if unknown_fields(
            &raw,
            &[
                "archive",
                "base_sha256",
                "overlays",
                "size",
                "sha256",
                "imports",
            ],
        ) || raw["imports"].as_array().is_some_and(|imports| {
            imports
                .iter()
                .any(|e| unknown_fields(e, &["size", "sha256"]))
        }) {
            layout
                .publication_errors
                .push("Unsupported composition fields".into());
            continue;
        }
        compositions.push(serde_json::from_value::<Composition>(raw)?);
    }
    layout.propagate(&d.components);
    if let Some(reason) = profiles
        .first()
        .into_iter()
        .flat_map(|p| &p.components)
        .filter_map(|id| layout.unavailable.get(id))
        .max()
    {
        match reason {
            Reason::Paused => anyhow::bail!(Paused),
            Reason::Upgrade => anyhow::bail!(Unsupported),
        }
    }
    // A recipe for a disabled base is unusable too. Keep genuine
    // references to nonexistent assets subject to normal validation.
    if !layout.unavailable.is_empty() && !compositions.is_empty() {
        let available = |id: &String| !layout.unavailable.contains_key(id);
        let replaced: BTreeSet<_> = d
            .components
            .iter()
            .filter(|c| available(&c.id))
            .filter_map(|c| c.replaces.as_ref())
            .collect();
        let mut bases = BTreeMap::new();
        for f in &files {
            // A replacement takes its archive from the native pack's folder.
            let native = f.path.strip_prefix("graphics/packs/").and_then(|p| {
                p.strip_prefix(f.component.as_str())
                    .and_then(|p| p.strip_prefix('/'))
            });
            let (path, usable) = match native {
                Some(path) => (path, replaced.contains(&f.component)),
                None if f.kind == Kind::Required
                    && !matches!(layout.roles.get(&f.component), Some(EntryType::ServerLayer)) =>
                {
                    (f.path.as_str(), true)
                }
                None => continue,
            };
            *bases.entry((path, f.sha256.as_str())).or_insert(false) |=
                usable && available(&f.component);
        }
        compositions
            .retain(|c| bases.get(&(c.archive.as_str(), c.base_sha256.as_str())) != Some(&false));
    }
    // Retain known inactive paths as exclusions only. An active owner for
    // the same path still supplies its own validated record.
    let mut inactive_paths = BTreeSet::new();
    files.retain(|f| {
        if layout.unavailable.contains_key(&f.component) {
            inactive_paths.insert(f.path.clone());
            false
        } else {
            true
        }
    });
    for f in &files {
        inactive_paths.remove(&f.path);
    }
    if let Some(release) = &mut p99 {
        release.enabled &= !d
            .components
            .iter()
            .any(|c| c.role == Role::ServerLayer && layout.unavailable.contains_key(&c.id));
    }
    profiles.retain(|p| {
        !p.components
            .iter()
            .any(|id| layout.unavailable.contains_key(id))
    });
    // A withdrawn row must not leave an invisible checked option. Keep
    // component data for dependencies, and flag unlisted choices at publish time.
    let listed: BTreeSet<_> = layout
        .rows
        .iter()
        .flat_map(|r| r.entries.iter().map(String::as_str))
        .collect();
    let mut unlisted = BTreeSet::new();
    for p in &mut profiles {
        p.optional.retain(|id| {
            if layout.unavailable.contains_key(id) {
                return false;
            }
            let key = native_id(&layout, id).unwrap_or(id);
            if listed.contains(key) {
                return true;
            }
            unlisted.insert(format!("Unlisted option {id}"));
            layout.rows.is_empty()
        });
    }
    layout.publication_errors.extend(unlisted);
    d.components
        .retain(|c| !layout.unavailable.contains_key(&c.id));
    compositions.retain(|c| {
        !c.overlays
            .iter()
            .any(|id| layout.unavailable.contains_key(id))
    });
    Ok(Manifest {
        revision: d.revision,
        generation: d.generation,
        components: d.components,
        profiles,
        files,
        compositions,
        inactive_paths,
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
        for c in &self.0.components {
            if self.0.server_layer(&c.id) {
                ensure!(
                    super::canonical_server_id(&c.id, c.version.context("Missing server version")?),
                    "Server ID does not match its version"
                );
            }
        }
        Ok(())
    }
    pub(crate) fn inventory(&self) -> BTreeMap<(&str, &str), &Entry> {
        self.0
            .files
            .iter()
            .map(|e| ((e.component.as_str(), e.path.as_str()), e))
            .collect()
    }
    pub(crate) fn known_owner(&self, id: &str) -> bool {
        self.0.layout.roles.contains_key(id) || self.0.layout.unknown_components.contains(id)
    }
    pub(crate) fn unavailable(&self, id: &str) -> bool {
        self.0.layout.unavailable.contains_key(id)
    }

    pub fn section_data(&self) -> Layout {
        self.0.layout.clone()
    }
    pub fn check_publication(&self) -> Result<()> {
        let l = &self.0.layout;
        ensure!(
            l.publication_errors.is_empty(),
            "Unsupported manifest data: {}",
            l.publication_errors.join(", ")
        );
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientAction {
    Titanium,
    Ma,
    MaUnavailable(&'static str),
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
/// Only these built-in identities can select executable code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Proxy,
    NinjaLooter,
}

#[derive(Clone, Debug)]
pub struct ToolEntry {
    pub tool: Option<Tool>,
    pub label: String,
    pub unavailable: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct ToolSection {
    pub label: String,
    pub entries: Vec<ToolEntry>,
}

impl Default for ToolSection {
    fn default() -> Self {
        Self {
            label: "Tools".into(),
            entries: [
                (Tool::Proxy, "P99 Login Proxy"),
                (Tool::NinjaLooter, "NinjaLooter"),
            ]
            .into_iter()
            .map(|(tool, label)| ToolEntry {
                tool: Some(tool),
                label: label.into(),
                unavailable: None,
            })
            .collect(),
        }
    }
}

impl Layout {
    pub fn tools(&self) -> ToolSection {
        let mut section = ToolSection {
            label: "Tools".into(),
            entries: Vec::new(),
        };
        if let Some(row) = self.rows.iter().find(|r| {
            r.page == Page::Tools
                && r.choice == Mode::Actions
                && !self.unavailable.contains_key(&r.id)
        }) {
            section.label.clone_from(&row.label);
            for id in &row.entries {
                let tool = self.tools.get(id).copied();
                let item = &self.items[id];
                let unavailable = if tool.is_none() {
                    Some(Reason::Upgrade.label())
                } else {
                    self.unavailable.get(id).map(|r| r.label())
                };
                section.entries.push(ToolEntry {
                    tool,
                    label: item.label.clone(),
                    unavailable,
                });
            }
        }
        section
    }

    /// Without a readable Play row, use the built-in one. It must still not
    /// offer a paused MA Client.
    pub fn clients(&self) -> ClientRow {
        let Some(row) = self.rows.iter().find(|r| {
            r.page == Page::Play && r.choice == Mode::One && !self.unavailable.contains_key(&r.id)
        }) else {
            let mut fallback = ClientRow::default();
            if self.items.get("ma").is_some_and(|i| i.action.is_some())
                && self.unavailable.get("ma") == Some(&Reason::Paused)
            {
                fallback.actions[1] = ClientAction::MaUnavailable(Reason::Paused.label());
            }
            return fallback;
        };
        let mut actions: Vec<_> = row
            .entries
            .iter()
            .filter_map(|id| {
                let action = self.items[id].action?;
                if id == "titanium" {
                    return Some(ClientAction::Titanium);
                }
                Some(if let Some(reason) = self.unavailable.get(id) {
                    if id == "ma" {
                        ClientAction::MaUnavailable(reason.label())
                    } else {
                        ClientAction::Unavailable(reason.label())
                    }
                } else {
                    action
                })
            })
            .collect();
        if !actions.contains(&ClientAction::Titanium) {
            actions.insert(0, ClientAction::Titanium);
        }
        ClientRow::new(&row.id, &row.label, actions)
    }
    pub fn sections(&self, options: &[Choice], profile: &str, client: Client) -> Vec<Section> {
        let (name, protected) = match client {
            Client::Unbound => ("none", false),
            Client::Titanium => ("titanium", false),
            Client::Ma { protected } => ("ma", protected),
        };
        let mut out = vec![];
        for (position, row) in self.rows.iter().enumerate() {
            if row.page != Page::Files || self.unavailable.contains_key(&row.id) {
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
                if let Some(reason) = self.unavailable.get(key) {
                    unavailable.push(format!("{} ({})", item.label, reason.label()));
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
            extra: Extra::new(),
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
    fn unknown_rules_and_sources_disable_only_their_owners() -> Result<()> {
        let mut v = sample();
        v["sections"][0]["when"] = json!([{"future":true}]);
        v["sections"][3]["when"] = json!([{"future":true}]);
        v["components"][0]["when"] = json!([{"future":true}]);
        v["components"][5]["enabled"] = false.into();
        let doc = parse(&v)?;
        let layout = doc.section_data();
        assert_eq!(layout.clients().actions, ClientRow::default().actions);
        let profile = "zone-and-pack-audit";
        let rows = layout.sections(&doc.choices(profile)?, profile, Client::Unbound);
        assert!(!rows.iter().any(|r| r.key == "skins"));
        let labels = &rows
            .iter()
            .find(|r| r.key == "map-packs")
            .unwrap()
            .unavailable;
        assert!(labels.iter().any(|l| l.ends_with("(Paused)")));
        assert!(
            labels
                .iter()
                .any(|l| l.ends_with("(Needs a newer launcher)"))
        );
        assert!(doc.check_publication().is_err());

        let mut v = sample();
        v["items"][1]["source"] = "other".into();
        let doc = parse(&v)?;
        assert_eq!(
            doc.section_data().clients().actions,
            [
                ClientAction::Titanium,
                ClientAction::MaUnavailable("Needs a newer launcher")
            ]
        );
        assert!(doc.check_publication().is_err());
        Ok(())
    }

    #[test]
    fn publish_reports_ignored_metadata_and_runtime_stays_strict() -> Result<()> {
        let mut v = sample();
        v["items"][0]["extra"] = true.into();
        v["components"][0]["typo"] = true.into();
        let err = parse(&v)?.check_publication().unwrap_err().to_string();
        assert!(err.contains("titanium.extra") && err.contains("brewalls.typo"));
        let repeated =
            serde_json::to_string(&v)?.replace(r#""extra":true"#, r#""extra":{"a":1,"a":2}"#);
        assert!(Parsed::parse(repeated.as_bytes()).is_err());
        for (ptr, value) in [
            ("/schema", json!(1)),
            ("/files/0/sha256", json!("bad")),
            ("/files/0/size", json!(-1)),
            ("/files/0/component", json!("unlisted")),
        ] {
            let mut v = sample();
            *v.pointer_mut(ptr).unwrap() = value;
            assert!(parse(&v).is_err());
        }
        let mut v = sample();
        v["files"][0]["extra"] = true.into();
        assert!(parse(&v)?.check_publication().is_err());
        let mut v = sample();
        v["components"][0]["type"] = "future".into();
        v["components"][0]["requires"] = json!(["missing"]);
        assert!(parse(&v).is_err());
        Ok(())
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
        let layout = doc.section_data();
        assert_eq!(layout.clients().actions, ClientRow::default().actions);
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
