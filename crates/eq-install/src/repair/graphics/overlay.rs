//! Compose only from independently verified stock or named assets. Combined
//! archives are private cache entries, never native packs or torrent sources.
use super::*;
use crate::manifest::{self, overlays};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
};

#[derive(Clone, Debug, Default)]
pub(super) struct Layers {
    pub pack: Option<String>,
    pub overlays: Vec<String>,
    pub builds: BTreeMap<String, Build>,
}

#[derive(Clone, Debug)]
pub(super) struct Build {
    pub base: Entry,
    pub(super) named_base: bool,
    textures: Vec<Entry>,
}

pub(super) fn generated(e: &Entry) -> bool {
    e.component.strip_prefix("composed-") == Some(e.sha256.as_str())
}

impl Layers {
    pub fn resolve(
        target: &Root,
        bytes: &[u8],
        profile: &str,
        ids: &[String],
        changes: &mut Vec<TextureChange>,
    ) -> Result<Self> {
        let mut selected = ids.to_vec();
        selected.sort();
        ensure!(
            selected.windows(2).all(|w| w[0] != w[1]),
            "Duplicate texture add-on"
        );
        let mut result = Self {
            pack: changes
                .iter()
                .find(|c| c.desired != c.original)
                .map(|c| c.desired.component.clone()),
            overlays: selected,
            builds: BTreeMap::new(),
        };
        let (recipes, files) = overlays::catalog(bytes)?;
        if recipes.is_empty() && ids.is_empty() {
            return Ok(result);
        }
        let mut requested = BTreeMap::<&str, Vec<Entry>>::new();
        for id in &result.overlays {
            let mut found = false;
            for e in files.iter().filter(|e| &e.component == id) {
                let (archive, _) = overlays::member(e)?;
                requested.entry(archive).or_default().push(e.clone());
                found = true;
            }
            ensure!(found, "Unknown texture add-on {id}");
        }
        // An add-on may target a stock archive no full replacement uses.
        let archives: BTreeSet<_> = recipes.iter().map(|r| r.archive.as_str()).collect();
        let existing: BTreeSet<_> = changes.iter().map(|c| c.original.path.clone()).collect();
        let selection = manifest::resolve(bytes, profile, &[])?;
        for e in selection.files {
            if !archives.contains(e.path.as_str()) || existing.contains(&e.path) {
                continue;
            }
            if selection.server_component.as_ref() == Some(&e.component) {
                requested.remove(e.path.as_str());
                continue;
            }
            if !requested.contains_key(e.path.as_str()) && !has_original(target, &e) {
                continue;
            }
            ensure!(
                e.kind == Kind::Required,
                "Missing original graphics archive"
            );
            changes.push(TextureChange {
                original: e.clone(),
                desired: e,
                variants: vec![],
            });
        }
        for change in changes {
            let path = &change.original.path;
            if !archives.contains(path.as_str()) {
                continue;
            }
            let mut pieces = requested.remove(path.as_str());
            let mut matches = Vec::new();
            for recipe in recipes.iter().filter(|r| r.archive == *path) {
                if !std::iter::once(&change.original)
                    .chain(&change.variants)
                    .any(|e| e.sha256 == recipe.base_sha256 && !generated(e))
                {
                    continue;
                }
                let projected = recipe.entry();
                if recipe.base_sha256 == change.desired.sha256
                    && let Some(inputs) = &pieces
                {
                    let ids = inputs.iter().map(|f| &f.component).collect::<BTreeSet<_>>();
                    if ids.into_iter().eq(recipe.overlays.iter()) {
                        matches.push(projected.clone());
                    }
                }
                change.variants.push(projected);
            }
            if let Some(textures) = pieces.take() {
                ensure!(
                    matches.len() == 1,
                    "No verified combination of these texture add-ons for {path}"
                );
                result.builds.insert(
                    path.clone(),
                    Build {
                        base: change.desired.clone(),
                        named_base: change.desired != change.original,
                        textures,
                    },
                );
                change.desired = matches.remove(0);
            }
        }
        ensure!(
            requested.is_empty(),
            "No verified combination of these texture add-ons for the selected archives"
        );
        ensure!(
            ids.is_empty() || !result.builds.is_empty(),
            "Server files take priority over this texture add-on"
        );
        Ok(result)
    }
}

pub(super) fn inputs(
    plan: &mut Plan,
    change: &TextureChange,
    pending: &Pending<'_>,
    control: &Control<'_>,
) -> Result<()> {
    let Some(build) = plan.layers.builds.get(&change.original.path) else {
        return Ok(());
    };
    let base = cache_file(&build.base, &change.original);
    let named = (build.base != change.original).then_some(base);
    for file in named.iter().chain(&build.textures) {
        let present = size(&plan.target, file)?.is_some();
        let source = if let Some(&(incoming, old)) = pending.get(file.path.as_str()) {
            ensure!(
                present == old.is_some()
                    && incoming.size == file.size
                    && incoming.sha256 == file.sha256
                    && incoming.component == file.component,
                "Changed texture add-on download"
            );
            if let Some(previous) = old {
                ensure!(
                    fingerprint(&plan.target.path.join(&file.path), control)? == *previous,
                    "Texture cache changed"
                );
            }
            Source::Download
        } else if present {
            verify(&plan.target, file, control)?;
            Source::Cached
        } else if named.as_ref() == Some(file) {
            verify(&plan.target, &build.base, control)?;
            Source::Active(build.base.clone())
        } else {
            anyhow::bail!("Install the selected add-on before switching graphics")
        };
        ensure!(
            plan.cache
                .insert(
                    file.path.to_ascii_lowercase(),
                    CacheItem {
                        file: file.clone(),
                        source
                    }
                )
                .is_none(),
            "Duplicate texture source"
        );
    }
    Ok(())
}

impl Build {
    pub fn stage(&self, plan: &Plan, output: &Entry, control: &Control<'_>) -> Result<TempPath> {
        let read = |file: &Entry| -> Result<Vec<u8>> {
            check_cancel(control)?;
            ensure!(
                file.size <= 512 << 20 && size(&plan.target, file)? == Some(file.size),
                "Missing or oversized overlay input"
            );
            let path = plan.target.path.join(&file.path);
            signed::single_link(&path)?;
            let mut data = Vec::new();
            File::open(path)?
                .take(file.size + 1)
                .read_to_end(&mut data)?;
            ensure!(
                data.len() as u64 == file.size && crate::trust::sha256(&data) == file.sha256,
                "Changed overlay input"
            );
            Ok(data)
        };
        let base = if self.named_base {
            Entry {
                path: format!("graphics/packs/{}/{}", self.base.component, self.base.path),
                ..self.base.clone()
            }
        } else {
            cache_file(&self.base, &self.base)
        };
        let mut textures = BTreeMap::new();
        let mut budget = 256u64 << 20;
        for file in &self.textures {
            let (_, name) = overlays::member(file)?;
            budget = budget
                .checked_sub(file.size)
                .context("Texture add-ons exceed memory budget")?;
            ensure!(
                textures
                    .insert(name.to_ascii_lowercase(), read(file)?)
                    .is_none(),
                "Duplicate texture"
            );
        }
        let data = crate::s3d::compose(&read(&base)?, &textures)?;
        check_cancel(control)?;
        ensure!(
            data.len() as u64 == output.size && crate::trust::sha256(&data) == output.sha256,
            "Rebuilt graphics archive differs from signed result"
        );
        let mut tmp = tempfile::Builder::new()
            .prefix(".eq-launcher-")
            .suffix(".part")
            .tempfile_in(plan.target.path.join(CACHE))?;
        tmp.write_all(&data)?;
        tmp.as_file().sync_all()?;
        verify_path(tmp.path(), output, control)?;
        Ok(tmp.into_temp_path())
    }
}
