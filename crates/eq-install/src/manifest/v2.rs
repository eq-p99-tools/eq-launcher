//! A typed v2 envelope around the existing, strictly checked inventory.
//! Filter unsupported components before interpreting ANY of their paths.
use super::*;
use sections::{ChoiceKind, Client, EntryType, Presentation, Section, SectionId};
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

// Value normally keeps the last duplicate key. Check nested maps first.
struct Unique;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_any(Unique)
    }
}
use serde::de::*;
impl<'de> Visitor<'de> for Unique {
    type Value = Unique;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("unique JSON keys")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> std::result::Result<Self, A::Error> {
        let mut seen = BTreeSet::new();
        while let Some(k) = a.next_key::<String>()? {
            if !seen.insert(k) {
                return Err(Error::custom("duplicate JSON key"));
            }
            a.next_value::<Unique>()?;
        }
        Ok(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> std::result::Result<Self, A::Error> {
        while a.next_element::<Unique>()?.is_some() {}
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_unit<E>(self) -> std::result::Result<Self, E> {
        Ok(self)
    }
}
fn object(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice::<Unique>(bytes)?;
    Ok(serde_json::from_slice(bytes)?)
}
fn list<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
    Ok(match v.get(k) {
        None => &[],
        Some(a) => a.as_array().context("expected list")?,
    })
}
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().context("missing or invalid text")
}
fn supported(v: &Value) -> Result<bool> {
    let enabled = v
        .get("enabled")
        .map(|x| x.as_bool().context("invalid enabled"))
        .transpose()?
        .unwrap_or(true);
    Ok(enabled
        && list(v, "needs")?.is_empty()
        && list(v, "when")?.iter().all(|r| {
            r.as_object().is_some_and(|m| {
                m.iter().all(|(k, x)| match k.as_str() {
                    "client" | "profile" | "stock" | "hint" => x.is_string(),
                    "maps_protected" | "hidden" => x.is_boolean(),
                    "choice" => matches!(x.as_str(), Some("one" | "one_or_none" | "many")),
                    _ => false,
                })
            })
        }))
}
fn role(v: &Value) -> Result<Option<EntryType>> {
    use EntryType::*;
    Ok(Some(match string(v, "type")? {
        "content" => Content,
        "server_layer" => ServerLayer,
        "map_part" | "map_pack" => MapPack,
        "ui_skin" => UiSkin,
        "graphics_pack" => GraphicsPack { native_pack: None },
        "graphics_replacement" => GraphicsPack {
            native_pack: Some(string(v, "for")?.into()),
        },
        "texture_addon" => TextureAddon,
        "cursor" => Cursor,
        _ => return Ok(None),
    }))
}

#[derive(Clone, Default, Debug)]
pub struct Layout {
    rows: Vec<Value>,
    items: BTreeMap<String, Value>,
    blocked: BTreeSet<String>,
    paused: BTreeSet<String>,
    pub(super) roles: BTreeMap<String, EntryType>,
}
impl Layout {
    fn read(v: &Value) -> Result<Self> {
        ensure!(list(v, "needs")?.is_empty(), "Needs a newer launcher");
        ensure!(
            list(v, "sections")?.len() <= 128
                && list(v, "components")?.len() <= 4096
                && list(v, "items")?.len() <= 256,
            "Too many rows or items"
        );
        let mut data = Self {
            rows: list(v, "sections")?.to_vec(),
            ..Default::default()
        };
        let mut seen = BTreeSet::new();
        for c in list(v, "components")?
            .iter()
            .chain(list(v, "items")?)
            .chain(&data.rows)
        {
            let id = string(c, "id")?;
            ensure!(
                valid_id(id) && id.len() <= 100 && seen.insert(id.to_ascii_lowercase()),
                "Invalid or duplicate ID {id}"
            );
            if c.get("label").is_some() {
                let l = string(c, "label")?;
                ensure!(
                    !l.trim().is_empty() && l.len() <= 100 && !l.chars().any(char::is_control),
                    "Bad label"
                );
            }
            if c["enabled"] == false {
                data.paused.insert(id.into());
            }
            ensure!(list(c, "when")?.len() <= 32, "Too many conditions");
        }
        for c in list(v, "components")? {
            let id = string(c, "id")?.to_owned();
            if let Some(t) = role(c)?
                && supported(c)?
            {
                data.roles.insert(id.clone(), t);
            } else {
                data.blocked.insert(id.clone());
            }
            data.items.insert(id, c.clone());
        }
        for c in list(v, "items")? {
            let id = string(c, "id")?;
            // A future program must not invalidate unrelated downloads.
            let known = matches!(
                (c["type"].as_str(), id, c["source"].as_str()),
                (Some("client"), "titanium", Some("local"))
                    | (Some("client"), "ma", Some("ma-client"))
                    | (Some("tool"), "proxy", Some("resources/proxy"))
                    | (Some("tool"), "ninjalooter", Some("resources/ninjalooter"))
            );
            if !known || !supported(c)? {
                data.blocked.insert(id.into());
            }
            data.items.insert(id.into(), c.clone());
        }
        let mut listed = BTreeSet::new();
        for row in &data.rows {
            let ok = supported(row)?
                && matches!(
                    row["choice"].as_str(),
                    Some("one" | "one_or_none" | "many" | "actions")
                );
            for e in list(row, "entries")? {
                let id = e.as_str().context("entry ID")?;
                ensure!(
                    data.items.contains_key(id) && listed.insert(id),
                    "Duplicate or unknown entry {id}"
                );
                if row["enabled"] == false {
                    data.paused.insert(id.into());
                }
                if !ok {
                    data.blocked.insert(id.to_owned());
                }
            }
        }
        loop {
            let count = data.blocked.len();
            for (id, c) in &data.items {
                if data.blocked.contains(id) {
                    continue;
                }
                if let Some(dependency) = list(c, "requires")?
                    .iter()
                    .chain(list(c, "overrides")?)
                    .chain(c.get("for"))
                    .chain(c.get("map_for"))
                    .filter_map(Value::as_str)
                    .find(|key| data.blocked.contains(*key))
                {
                    if data.paused.contains(dependency) {
                        data.paused.insert(id.clone());
                    }
                    data.blocked.insert(id.clone());
                }
            }
            if data.blocked.len() == count {
                break;
            }
        }
        data.roles.retain(|id, _| !data.blocked.contains(id));
        Ok(data)
    }
    fn file(&self, f: &mut Value) -> Result<bool> {
        let id = string(f, "component")?.to_owned();
        if self.blocked.contains(&id) {
            return Ok(false);
        }
        let t = self.roles.get(&id).context("Unknown file owner")?;
        let c = &self.items[&id];
        let path = string(f, "path")?;
        ensure!(f.get("kind").is_none(), "Unexpected file kind");
        let (kind, valid) = match t {
            EntryType::Content => ("required", asset(path)),
            EntryType::MapPack => (
                "map",
                if c["stock"] == true || c["type"] == "map_part" {
                    path.strip_prefix("maps/").is_some_and(|p| !p.contains('/'))
                } else {
                    path.starts_with(&format!("maps/packs/{id}/"))
                },
            ),
            EntryType::UiSkin => ("skin", path.starts_with("uifiles/")),
            EntryType::GraphicsPack {
                native_pack: Some(_),
            } => ("required", !path.contains('/')),
            EntryType::GraphicsPack { native_pack: None } | EntryType::TextureAddon => {
                ("skin", path.starts_with(&format!("graphics/packs/{id}/")))
            }
            EntryType::Cursor => ("skin", path.starts_with(&format!("cursors/{id}/"))),
            EntryType::ServerLayer => {
                let ui = list(c, "ui_files")?.iter().any(|p| p == path);
                (
                    if ui { "skin" } else { "required" },
                    if ui {
                        path.starts_with("uifiles/")
                    } else {
                        asset(path)
                    },
                )
            }
        };
        ensure!(valid, "Wrong destination for {id}: {path}");
        f["kind"] = kind.into();
        Ok(true)
    }
    fn files(&self, v: &mut Value) -> Result<()> {
        let files = v["files"].as_array_mut().context("missing files")?;
        let mut checked = Vec::new();
        for mut f in std::mem::take(files) {
            if self.file(&mut f)? {
                checked.push(f);
            }
        }
        *files = checked;
        Ok(())
    }
}

fn asset(path: &str) -> bool {
    path.split_once('/').is_none_or(|(dir, _)| {
        matches!(
            dir,
            "EnvEmitterEffects" | "Resources" | "SpellEffects" | "RenderEffects" | "sounds"
        )
    })
}
pub(super) fn parse(bytes: &[u8]) -> Result<Manifest> {
    if serde_json::from_slice::<Schema>(bytes)?.schema != 2 {
        return Ok(serde_json::from_slice(bytes)?);
    }
    let mut v = object(bytes)?;
    let layout = Layout::read(&v)?;
    let mut components = vec![];
    let mut package = Value::Null;
    let mut servers = 0;
    for (id, t) in &layout.roles {
        let c = &layout.items[id];
        let mut out = json!({"id":id});
        for k in [
            "label",
            "order",
            "publisher",
            "requires",
            "overrides",
            "default",
            "map_for",
        ] {
            if let Some(val) = c.get(k) {
                out[k] = val.clone();
            }
        }
        if matches!(t, EntryType::GraphicsPack { .. } | EntryType::TextureAddon) {
            out["graphics"] = true.into();
            out["overlay"] = matches!(t, EntryType::TextureAddon).into();
        }
        if let EntryType::GraphicsPack {
            native_pack: Some(base),
        } = t
        {
            ensure!(
                matches!(
                    layout.roles.get(base),
                    Some(EntryType::GraphicsPack { native_pack: None })
                ),
                "Unknown replacement base"
            );
        }
        if *t == EntryType::ServerLayer {
            servers += 1;
            ensure!(
                servers == 1
                    && c["server"] == "p99"
                    && c["version"].as_u64().is_some_and(|n| n >= 62),
                "Invalid server layer"
            );
            if let Some(p) = c.get("package") {
                ensure!(
                    p.is_object() && p.get("version").is_none(),
                    "Invalid server package"
                );
                package = p.clone();
                package["version"] = c["version"].clone();
            }
        } else {
            ensure!(c.get("package").is_none(), "Unexpected package");
        }
        components.push(out);
    }
    // Component order can affect precedence. Preserve the signed order.
    let order: BTreeMap<_, _> = list(&v, "components")?
        .iter()
        .enumerate()
        .map(|(i, c)| (c["id"].as_str().unwrap(), i))
        .collect();
    components.sort_by_key(|c| order[c["id"].as_str().unwrap()]);
    layout.files(&mut v)?;
    let mut profiles = Vec::new();
    for p in list(&v, "profiles")? {
        if list(p, "components")?
            .iter()
            .any(|id| id.as_str().is_some_and(|x| layout.blocked.contains(x)))
        {
            continue;
        }
        let mut p = p.clone();
        if p.get("optional").is_some() {
            ensure!(p["optional"].is_array(), "Invalid profile options");
        }
        if let Some(opts) = p["optional"].as_array_mut() {
            opts.retain(|id| !id.as_str().is_some_and(|x| layout.blocked.contains(x)));
        } else {
            p.as_object_mut().context("profile")?.remove("optional");
        }
        profiles.push(p);
    }
    let compositions: Vec<_> = list(&v, "compositions")?
        .iter()
        .filter(|c| {
            !c["overlays"].as_array().is_some_and(|ids| {
                ids.iter()
                    .any(|id| id.as_str().is_some_and(|x| layout.blocked.contains(x)))
            })
        })
        .collect();
    let mut doc: Manifest = serde_json::from_value(
        json!({"schema":1,"generation":v["generation"],
        "revision":v["revision"],"components":components,"files":v["files"],"profiles":profiles,"compositions":compositions,"p99":package}),
    )?;
    doc.layout = Some(layout);
    Ok(doc)
}

/// Only after authentication. Reconstruct the checked in-memory torrent inventory.
/// A torrent is indivisible: never seed or fetch a subset of an unsupported layer.
pub fn catalog(manifest: &[u8], bytes: &[u8]) -> Result<Vec<u8>> {
    let doc = Manifest::parse(manifest)?;
    let Some(layout) = doc.layout else {
        return Ok(bytes.to_vec());
    };
    let mut v = object(bytes)?;
    ensure!(v["schema"] == 2, "Expected a v2 catalog");
    let mut keep = vec![];
    for layer in list(&v, "layers")? {
        if list(layer, "files")?.iter().any(|f| {
            f["component"]
                .as_str()
                .is_some_and(|id| layout.blocked.contains(id))
        }) {
            continue;
        }
        let mut layer = layer.clone();
        layout.files(&mut layer)?;
        keep.push(layer);
    }
    v["schema"] = 1.into();
    v["layers"] = keep.into();
    Ok(serde_json::to_vec(&v)?)
}

impl Parsed {
    pub fn section_data(&self) -> Option<Layout> {
        self.0.layout.clone()
    }
}

fn effective(v: &Value, client: &str, profile: &str, protected: bool) -> Value {
    let mut row = v.clone();
    for rule in v["when"].as_array().into_iter().flatten() {
        if rule.get("client").is_some_and(|x| x != client)
            || rule.get("profile").is_some_and(|x| x != profile)
            || rule.get("maps_protected").is_some_and(|x| x != protected)
        {
            continue;
        }
        for k in ["hidden", "choice", "hint", "stock"] {
            if let Some(x) = rule.get(k) {
                row[k] = x.clone();
            }
        }
    }
    row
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
    fn reason(&self, id: &str) -> &'static str {
        if self.paused.contains(id) {
            "Paused"
        } else {
            "Needs a newer launcher"
        }
    }

    pub fn clients(&self) -> Option<ClientRow> {
        let row = self
            .rows
            .iter()
            .find(|r| r["page"] == "play" && r["choice"] == "one")?;
        let actions: Vec<_> = row["entries"]
            .as_array()?
            .iter()
            .filter_map(|v| {
                let id = v.as_str()?;
                Some(if self.blocked.contains(id) {
                    ClientAction::Unavailable(self.reason(id))
                } else {
                    match (self.items[id]["type"].as_str(), id) {
                        (Some("client"), "titanium") => ClientAction::Titanium,
                        (Some("client"), "ma") => ClientAction::Ma,
                        _ => ClientAction::Unavailable("Needs a newer launcher"),
                    }
                })
            })
            .collect();
        // Fall back to the offline controls if data would hide the local game.
        if !actions.contains(&ClientAction::Titanium) {
            return Some(ClientRow::default());
        }
        Some(ClientRow::new(
            row["id"].as_str()?,
            row["label"].as_str()?,
            actions,
        ))
    }
    pub fn sections(&self, options: &[Choice], profile: &str, client: Client<'_>) -> Vec<Section> {
        let (name, protected) = match client {
            Client::Unbound => ("none", false),
            Client::Titanium { .. } => ("titanium", false),
            Client::Ma { protected, .. } => ("ma", protected),
        };
        let mut out = vec![];
        for (position, s) in self.rows.iter().enumerate() {
            if s.get("page").is_some_and(|p| p != "files") {
                continue;
            }
            let mut row = effective(s, name, profile, protected);
            // An unknown condition must never expose a working fallback radio.
            if !supported(s).unwrap_or(false) {
                row["hidden"] = false.into();
                row["choice"] = "many".into();
            }
            if row["hidden"] == true {
                continue;
            }
            let mut entries = vec![];
            let mut unavailable = vec![];
            let mut id = SectionId::Content;
            for value in row["entries"].as_array().into_iter().flatten() {
                let Some(key) = value.as_str() else { continue };
                let item = &self.items[key];
                if self.blocked.contains(key) {
                    let label = item["label"].as_str().unwrap_or(key);
                    unavailable.push(format!("{label} ({})", self.reason(key)));
                    continue;
                }
                if effective(item, name, profile, protected)["hidden"] == true {
                    continue;
                }
                if let Some(i) = options
                    .iter()
                    .position(|o| o.id == key || o.native_pack() == Some(key))
                {
                    id = options[i].section;
                    entries.push(i);
                } else if item["type"] == "graphics_pack" {
                    id = SectionId::Graphics;
                } else if item["type"] == "map_pack" {
                    id = SectionId::Maps;
                }
            }
            let kind = match row["choice"].as_str() {
                Some("one") => ChoiceKind::One {
                    stock: row["stock"].as_str().unwrap_or_default().to_owned(),
                },
                Some("one_or_none") => ChoiceKind::OneOrNone,
                _ => ChoiceKind::Many,
            };
            if entries.is_empty()
                && unavailable.is_empty()
                && !matches!(kind, ChoiceKind::One { .. })
            {
                continue;
            }
            out.push(Section {
                id,
                position,
                entries,
                unavailable,
                key: row["id"].as_str().unwrap().into(),
                label: row["label"].as_str().unwrap_or_default().into(),
                kind,
                hint: row["hint"].as_str().map(str::to_owned),
                presentation: if row["view"] == "swatches" {
                    Presentation::Swatches
                } else {
                    Presentation::Standard
                },
            });
        }
        out
    }
}

#[test]
fn staged_pair_matches_v1() -> Result<()> {
    let Some(path) = std::env::var_os("EQ_STAGED_DATA") else {
        return Ok(());
    };
    let root = std::path::PathBuf::from(path);
    let raw = std::fs::read(root.join("v2/manifest.json"))?;
    let bytes = catalog(&raw, &std::fs::read(root.join("v2/catalog.json"))?)?;
    let layers = crate::repair::torrent::catalog::parse(&bytes)?;
    release_revision(&raw, layers.available())?;
    let old = Parsed::parse(&std::fs::read(root.join("v1/manifest.json"))?)?;
    let new = Parsed::parse(&raw)?;
    assert_eq!(old.profiles(), new.profiles());
    for p in old.profiles() {
        let (options, defaults) = old.profile_options(&p)?;
        for ids in std::iter::once(defaults.into_iter().collect())
            .chain(options.into_iter().map(|o| vec![o.id]))
        {
            assert_eq!(new.resolve(&p, &ids)?, old.resolve(&p, &ids)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Value {
        json!({"schema":2,"generation":"titanium","revision":"demo",
    "profiles":[{"id":"base","server":"eqemu","executable":"native","components":["classic"],"optional":["ku","future"]},
    {"id":"later","server":"eqemu","executable":"native","components":["future"]}],
    "components":[{"id":"classic","type":"content"},{"id":"ku","type":"content","label":"Kunark"},
     {"id":"future","type":"imaginary","default":true}],
    "sections":[{"id":"expansions","choice":"many","label":"Expansions","entries":["ku","future"]}],
    "files":[{"path":"a.s3d","component":"classic","size":1,"sha256":"a".repeat(64)},
    {"path":"../future-folder","component":"future"}]})
    }
    fn parse(v: &Value) -> Result<Parsed> {
        Parsed::parse(&serde_json::to_vec(v)?)
    }
    #[test]
    fn new_section_and_future_type_are_local() -> Result<()> {
        let mut v = sample();
        v["unknown"] = true.into();
        let doc = parse(&v)?;
        assert_eq!(doc.profiles(), ["base"]);
        let (options, defaults) = doc.profile_options("base")?;
        assert!(defaults.is_empty());
        let rows = doc
            .section_data()
            .unwrap()
            .sections(&options, "base", Client::Unbound);
        assert_eq!(rows[0].key, "expansions");
        assert_eq!(rows[0].entries, [0]);
        assert_eq!(rows[0].unavailable, ["future (Needs a newer launcher)"]);
        assert!(doc.resolve("base", &["future".into()]).is_err());
        v["components"][2]["type"] = "content".into();
        assert!(parse(&v).is_err());
        Ok(())
    }
    #[test]
    fn unsupported_rules_never_widen_access() -> Result<()> {
        for rule in [
            json!({"region":"x","hidden":true}),
            json!({"client":null,"hidden":true}),
        ] {
            let mut v = sample();
            v["sections"][0]["when"] = json!([rule]);
            assert!(parse(&v)?.choices("base")?.is_empty());
        }
        for extra in [json!({"needs":["later"]}), json!({"enabled":false})] {
            let mut v = sample();
            v["components"][1]
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(parse(&v)?.choices("base")?.is_empty());
        }
        Ok(())
    }
    #[test]
    fn unknown_programs_are_inert_and_local_play_survives_disabled_rows() -> Result<()> {
        let mut v = sample();
        v["items"] = json!([
            {"id":"titanium","type":"client","source":"local"},
            {"id":"ma","type":"client","source":"another/program"},
            {"id":"later","type":"tool","source":"resources/new"},
            {"id":"next","type":"client","source":"local"}
        ]);
        v["sections"].as_array_mut().unwrap().push(json!({
            "id":"game","label":"Play","page":"play","choice":"one","entries":["titanium","ma","next"]
        }));
        let doc = parse(&v)?;
        assert_eq!(doc.choices("base")?.len(), 1);
        let layout = doc.section_data().unwrap();
        assert!(layout.blocked.contains("later"));
        assert_eq!(
            layout.clients().unwrap().actions,
            [
                ClientAction::Titanium,
                ClientAction::Unavailable("Needs a newer launcher"),
                ClientAction::Unavailable("Needs a newer launcher")
            ]
        );
        for (index, mut variant) in [v.clone(), v].into_iter().enumerate() {
            if index == 0 {
                variant["items"][0]["enabled"] = false.into();
            } else {
                variant["sections"][1]["when"] = json!([{"region":"unknown"}]);
            }
            let row = parse(&variant)?.section_data().unwrap().clients().unwrap();
            assert_eq!(row.actions, ClientRow::default().actions);
            assert_eq!(row.section.label, "Game client");
        }
        Ok(())
    }

    #[test]
    fn paused_is_distinct_from_unknown() -> Result<()> {
        let mut v = sample();
        v["components"][1]["enabled"] = false.into();
        let rows = parse(&v)?
            .section_data()
            .unwrap()
            .sections(&[], "base", Client::Unbound);
        assert_eq!(
            rows[0].unavailable,
            ["Kunark (Paused)", "future (Needs a newer launcher)"]
        );
        Ok(())
    }

    #[test]
    fn rejects_duplicates_and_bad_targets() {
        let mut v = sample();
        let b = v.to_string().replace("\"size\":1", "\"size\":2,\"size\":1");
        assert!(Parsed::parse(b.as_bytes()).is_err());
        v["components"][0]["type"] = "ui_skin".into();
        assert!(parse(&v).is_err());
        v = sample();
        v["components"][0]["package"] = json!({});
        assert!(parse(&v).is_err());
    }
}
