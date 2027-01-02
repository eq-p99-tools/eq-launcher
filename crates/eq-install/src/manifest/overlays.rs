//! Signed fingerprints for deterministic Titanium builds. MA uses the loose
//! originals directly. No generated archive is eligible for distribution.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Composition {
    pub archive: String,
    pub base_sha256: String,
    pub overlays: Vec<String>,
    pub size: u64,
    pub sha256: String,
    #[serde(default)]
    pub imports: Vec<crate::Fingerprint>,
}

impl Composition {
    pub(super) fn has_base(&self, layout: &v2::Layout, files: &[Entry]) -> bool {
        files.iter().any(|f| {
            f.path == self.archive
                && f.kind == Kind::Required
                && !matches!(
                    layout.roles.get(&f.component),
                    Some(sections::EntryType::ServerLayer)
                )
                && f.sha256 == self.base_sha256
        })
    }

    pub fn entry(&self) -> Entry {
        Entry {
            path: self.archive.clone(),
            component: format!("composed-{}", self.sha256),
            kind: Kind::Required,
            sha256: self.sha256.clone(),
            size: self.size,
        }
    }
}

pub fn overlay_files(json: &[u8]) -> Result<Vec<Entry>> {
    Ok(catalog(json)?.1)
}

pub(crate) fn catalog(json: &[u8]) -> Result<(Vec<Composition>, Vec<Entry>)> {
    let doc = Manifest::parse(json)?;
    let ids: BTreeSet<_> = doc
        .components
        .iter()
        .filter(|c| c.overlay)
        .map(|c| &c.id)
        .collect();
    Ok((
        doc.compositions,
        doc.files
            .into_iter()
            .filter(|e| ids.contains(&e.component))
            .collect(),
    ))
}

pub(crate) fn member(e: &Entry) -> Result<(&str, &str)> {
    e.path
        .strip_prefix(&format!("graphics/packs/{}/", e.component))
        .and_then(|s| s.split_once('/'))
        .context("Expected an archive and texture name")
}

pub(super) fn validate(doc: &Manifest) -> Result<()> {
    let ids: BTreeSet<_> = doc
        .components
        .iter()
        .filter(|c| c.overlay)
        .map(|c| &c.id)
        .collect();
    if ids.is_empty() && doc.compositions.is_empty() {
        return Ok(());
    }
    let mut members = BTreeMap::<_, BTreeSet<_>>::new();
    for c in doc.components.iter().filter(|c| c.overlay) {
        crate::packs::validate_pack_id(&c.id)?;
        ensure!(
            c.graphics
                && c.replaces.is_none()
                && c.overrides.is_empty()
                && c.requires.is_empty()
                && !doc
                    .components
                    .iter()
                    .any(|o| o.replaces.as_ref() == Some(&c.id))
                && doc
                    .profiles
                    .iter()
                    .any(|p| p.executable == "native" && p.optional.contains(&c.id)),
            "Invalid texture overlay component {}",
            c.id
        );
    }
    for e in doc.files.iter().filter(|e| ids.contains(&e.component)) {
        let (archive, name) = member(e)?;
        ensure!(
            e.kind == Kind::Skin
                && archive.is_ascii()
                && archive == archive.to_ascii_lowercase()
                && archive.ends_with(".s3d")
                && name.is_ascii()
                && !name.contains('/')
                && matches!(
                    name.to_ascii_lowercase().rsplit_once('.'),
                    Some((_, "bmp" | "dds"))
                ),
            "Invalid texture overlay {}",
            e.path
        );
        ensure!(
            members
                .entry((archive, &e.component))
                .or_default()
                .insert(name.to_ascii_lowercase()),
            "Duplicate overlay member"
        );
    }
    let mut keys = BTreeSet::new();
    let mut outputs = BTreeSet::new();
    for r in &doc.compositions {
        ensure!(
            valid_pin(&r.sha256)
                && r.size > 0
                && valid_pin(&r.base_sha256)
                && !r.overlays.is_empty()
                && r.overlays.windows(2).all(|w| w[0] < w[1])
                && keys.insert((&r.archive, &r.base_sha256, &r.overlays)),
            "Invalid or duplicate archive composition for {}",
            r.archive
        );
        let mut seen = BTreeSet::new();
        for id in &r.overlays {
            let textures = members
                .get(&(r.archive.as_str(), id))
                .context("Composition has no matching overlay members")?;
            ensure!(
                textures.iter().all(|name| seen.insert(name)),
                "Two overlays replace the same texture in {}",
                r.archive
            );
        }
        for (n, hash) in std::iter::once((r.size, &r.sha256))
            .chain(r.imports.iter().map(|f| (f.size, &f.sha256)))
        {
            ensure!(
                n > 0
                    && valid_pin(hash)
                    && outputs.insert((&r.archive, hash))
                    && !doc
                        .files
                        .iter()
                        .any(|e| e.path == r.archive && e.sha256 == *hash),
                "Ambiguous archive result for {}",
                r.archive
            );
        }
    }
    Ok(())
}
