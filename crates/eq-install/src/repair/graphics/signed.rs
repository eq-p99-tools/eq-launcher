//! Bind explicit Titanium switches to a signed selection. The expectation is
//! kept only in the reviewed plan. Launching a client never uses it.
use super::*;
use crate::repair::torrent::{self, Downloads};
use crate::{manifest, preferences, trust::data::Release};
use std::fs;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug)]
pub(super) struct Selection {
    data: Release,
    profile: String,
    archives: Vec<Archive>,
}

#[derive(Clone, Debug)]
struct Archive {
    desired: Entry,
    stock: Entry,
}

fn installed_layer(root: &Root) -> Result<Option<String>> {
    use crate::titanium::{self, profile::Profile};
    if let Some(bytes) = titanium::read_inventory(&root.path)?
        && let Profile::Project1999(version) = titanium::profile::inspect(&bytes)?
    {
        return Ok(Some(format!("p99-v{version}")));
    }
    Ok(None)
}

// Existing managed server files remain protected even when they are
// outside this review. A stock receipt does not veto adding a server.
fn check_receipt(root: &Root, bytes: &[u8], profile: &str) -> Result<()> {
    if let Some(id) = installed_layer(root)? {
        ensure!(
            manifest::graphics_profile(bytes, Some(&id))? == profile,
            "Installed server files changed. Verify this installation."
        );
    }
    Ok(())
}

fn detect(root: &Root, bytes: &[u8], control: &Control<'_>) -> Result<String> {
    let server = match installed_layer(root)? {
        Some(id) => Some(id),
        None => manifest::detect::installed_server(root, bytes, control)?,
    };
    manifest::graphics_profile(bytes, server.as_deref())
}

pub(super) fn single_link(path: &Path) -> Result<()> {
    #[cfg(windows)]
    let links = winapi_util::file::information(&File::open(path)?)?.number_of_links();
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&fs::symlink_metadata(path)?);
    ensure!(links == 1, "Refusing a hard-linked graphics file");
    Ok(())
}

const RESERVED: &[&str] = &["original", "composed", "switch.lock", "switch.json"];

fn names_in(path: &Path, reserved: &[&str], archives: bool) -> Result<HashSet<String>> {
    let mut names = HashSet::new();
    for item in fs::read_dir(path)? {
        let name = item?.file_name();
        let Some(name) = name.to_str() else { continue };
        let key = name.to_ascii_lowercase();
        if (archives && key.ends_with(".s3d")) || reserved.contains(&key.as_str()) {
            ensure!(names.insert(key.clone()), "Ambiguous graphics path {key}");
            if !key.ends_with(".s3d") {
                ensure!(name == key, "Unexpected graphics path {name}");
            }
        }
    }
    Ok(names)
}

fn check_cache(root: &Root) -> Result<()> {
    root.check()?;
    if names_in(&root.path, &[CACHE], false)?.contains(CACHE) {
        super::super::check_dir(&root.path.join(CACHE))?;
        check_mounts(
            root,
            &journal::internal(".eq-launcher-graphics/switch.lock"),
        )?;
        names_in(&root.path.join(CACHE), RESERVED, false)?;
    }
    Ok(())
}

const RECEIPT: &str = ".eq-launcher-graphics/last-pack.json";

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u8,
    pack: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    overlays: Vec<String>,
}

impl preferences::Preference for Receipt {
    const MAX_BYTES: u64 = 16384;

    fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "Unknown graphics receipt");
        for id in &self.overlays {
            packs::validate_pack_id(id)?;
        }
        if let Some(id) = &self.pack {
            packs::validate_pack_id(id)?;
        }
        Ok(())
    }
}

/// Last approved signed pack, for display only. No receipt, originals and an
/// interrupted switch all leave the selection unset. Never used for launch,
/// profile detection, repair or as evidence that installed files still match.
pub fn active_pack(root: &Path) -> Result<Option<String>> {
    let target = Root::open(root)?;
    if size(&target, &journal::internal(RECEIPT))?.is_none() || Journal::read(&target)?.is_some() {
        return Ok(None);
    }
    Ok(preferences::load::<Receipt>(&target.path.join(RECEIPT))?.and_then(|r| r.pack))
}

pub fn active_overlays(root: &Path) -> Result<Vec<String>> {
    let target = Root::open(root)?;
    if size(&target, &journal::internal(RECEIPT))?.is_none() || Journal::read(&target)?.is_some() {
        return Ok(vec![]);
    }
    Ok(preferences::load::<Receipt>(&target.path.join(RECEIPT))?
        .map(|r| r.overlays)
        .unwrap_or_default())
}

fn save_receipt(target: &Root, archives: &[Archive]) -> Result<()> {
    let pack = selected_pack(archives).map(str::to_owned);
    write_receipt(target, pack, vec![])
}

fn write_receipt(target: &Root, pack: Option<String>, overlays: Vec<String>) -> Result<()> {
    target.check()?;
    check_mounts(target, &journal::internal(RECEIPT))?;
    preferences::save(
        &target.path.join(RECEIPT),
        &Receipt {
            version: 1,
            pack,
            overlays,
        },
    )
}

// While the switch lock is held, after successful verification and journal
// removal. Failing to save a UI hint must not invalidate an approved switch.
pub(super) fn remember(plan: &Plan) {
    if let Some(selection) = &plan.selection {
        let _ = if plan.layers.overlays.is_empty() {
            save_receipt(&plan.target, &selection.archives)
        } else {
            write_receipt(
                &plan.target,
                plan.layers.pack.clone(),
                plan.layers.overlays.clone(),
            )
        };
    }
}

/// Preview a pack from `graphics/packs/<id>` or restore the verified originals
/// with None. Only the signed profile matching the installed files is eligible.
pub fn preview_pack(
    target: &Path,
    data: &Release,
    pack: Option<&str>,
    control: &Control<'_>,
) -> Result<Plan> {
    preview_install(target, data, pack, &[], control)
}

/// Include missing named assets in the same review as a Titanium switch.
/// Both the primary download and the legacy replacement must be signed.
pub fn preview_install(
    target: &Path,
    data: &Release,
    pack: Option<&str>,
    downloads: &[Entry],
    control: &Control<'_>,
) -> Result<Plan> {
    preview_with(target, data, pack, Downloads::Missing(downloads), control)
}

/// Accept named graphics cache replacements only from the reviewed repair.
/// Root texture switches must remain independent of its writes.
pub fn preview_changes(
    target: &Path,
    data: &Release,
    pack: Option<&str>,
    plan: &torrent::Plan,
    control: &Control<'_>,
) -> Result<Plan> {
    preview_with(target, data, pack, Downloads::Reviewed(plan), control)
}

pub fn preview_install_with_overlays(
    target: &Path,
    data: &Release,
    pack: Option<&str>,
    overlays: &[String],
    downloads: &[Entry],
    control: &Control<'_>,
) -> Result<Plan> {
    preview_layers(
        target,
        data,
        pack,
        overlays,
        Downloads::Missing(downloads),
        control,
    )
}
pub fn preview_changes_with_overlays(
    target: &Path,
    data: &Release,
    pack: Option<&str>,
    overlays: &[String],
    plan: &torrent::Plan,
    control: &Control<'_>,
) -> Result<Plan> {
    preview_layers(
        target,
        data,
        pack,
        overlays,
        Downloads::Reviewed(plan),
        control,
    )
}
fn preview_layers(
    target: &Path,
    data: &Release,
    pack: Option<&str>,
    overlays: &[String],
    downloads: Downloads<'_>,
    control: &Control<'_>,
) -> Result<Plan> {
    data.recheck(control)?;
    let (plan, profile, archives) =
        layer_plan(target, data.manifest(), pack, overlays, downloads, control)?;
    Ok(bind(plan, data, profile, archives))
}

fn preview_with(
    target: &Path,
    data: &Release,
    pack: Option<&str>,
    downloads: Downloads<'_>,
    control: &Control<'_>,
) -> Result<Plan> {
    data.recheck(control)?;
    let (plan, profile, archives) = pack_plan(target, data.manifest(), pack, downloads, control)?;
    Ok(bind(plan, data, profile, archives))
}

fn pack_plan(
    target: &Path,
    bytes: &[u8],
    pack: Option<&str>,
    downloads: Downloads<'_>,
    control: &Control<'_>,
) -> Result<(Plan, String, Vec<Archive>)> {
    layer_plan(target, bytes, pack, &[], downloads, control)
}

fn layer_plan(
    target: &Path,
    bytes: &[u8],
    pack: Option<&str>,
    overlays: &[String],
    downloads: Downloads<'_>,
    control: &Control<'_>,
) -> Result<(Plan, String, Vec<Archive>)> {
    check_cancel(control)?;
    let root = Root::open(target)?;
    let profile = match downloads {
        Downloads::Reviewed(plan) => {
            let installed = installed_layer(&root)?;
            let server = plan.server_component.as_deref().or(installed.as_deref());
            let profile = manifest::graphics_profile(bytes, server)?;
            check_receipt(&root, bytes, &profile)?;
            profile
        }
        Downloads::Missing(_) => detect(&root, bytes, control)?,
    };
    let mut extras = Vec::new();
    let mut pending = BTreeMap::new();
    if let Some(id) = pack {
        extras.push(manifest::sections::legacy_id(id));
    }
    for id in pack.into_iter().chain(overlays.iter().map(String::as_str)) {
        packs::validate_pack_id(id)?;
        let prefix = format!("graphics/packs/{id}/");
        for file in downloads
            .entries()
            .iter()
            .filter(|e| e.path.starts_with(&prefix))
        {
            ensure!(
                pending
                    .insert(file.path.as_str(), (file, downloads.previous(file)))
                    .is_none(),
                "Duplicate graphics download"
            );
        }
        if !pending.is_empty() {
            let primary = manifest::profiles(bytes)?
                .into_iter()
                .next()
                .context("Missing primary profile")?;
            let selected = manifest::resolve(bytes, &primary, &[id.to_owned()])?;
            let verified = selected
                .files
                .iter()
                .filter(|e| {
                    e.component == id
                        && e.kind == Kind::Skin
                        && pending.get(e.path.as_str()).map(|(file, _)| file) == Some(e)
                })
                .count();
            ensure!(
                verified == pending.keys().filter(|p| p.starts_with(&prefix)).count(),
                "Unexpected graphics download"
            );
        }
    }
    let (plan, archives) = preview_detected(
        &root,
        None,
        bytes,
        &profile,
        (&extras, overlays),
        &pending,
        control,
    )?;
    downloads.check_switch(&plan.target, archives.iter().map(|a| &a.stock.path))?;
    ensure!(
        plan.layers.pack.as_deref() == pack
            && (pack.is_none()
                || selected_pack(&archives) == pack
                || plan
                    .layers
                    .builds
                    .values()
                    .any(|b| Some(b.base.graphics_pack_id()) == pack)),
        "Graphics pack is unavailable for this installation"
    );
    Ok((plan, profile, archives))
}

fn selected_pack(archives: &[Archive]) -> Option<&str> {
    archives
        .iter()
        .find(|a| a.desired != a.stock && !overlay::generated(&a.desired))
        .map(|a| a.desired.graphics_pack_id())
}

/// Read and verify a Titanium switch without creating any files.
pub fn preview_signed(
    target: &Path,
    donor: Option<&Path>,
    data: &Release,
    profile: &str,
    extras: &[String],
    control: &Control<'_>,
) -> Result<Plan> {
    data.recheck(control)?;
    let (plan, archives) =
        preview_profile(target, donor, data.manifest(), profile, extras, control)?;
    Ok(bind(plan, data, profile.to_owned(), archives))
}

fn bind(mut plan: Plan, data: &Release, profile: String, archives: Vec<Archive>) -> Plan {
    plan.selection = Some(Box::new(Selection {
        data: data.clone(),
        profile,
        archives,
    }));
    plan
}

fn preview_profile(
    target: &Path,
    donor: Option<&Path>,
    bytes: &[u8],
    profile: &str,
    extras: &[String],
    control: &Control<'_>,
) -> Result<(Plan, Vec<Archive>)> {
    let root = Root::open(target)?;
    ensure!(
        detect(&root, bytes, control)? == profile,
        "Select the graphics profile that matches this installation"
    );
    preview_detected(
        &root,
        donor,
        bytes,
        profile,
        (extras, &[]),
        &BTreeMap::new(),
        control,
    )
}

fn preview_detected(
    root: &Root,
    donor: Option<&Path>,
    bytes: &[u8],
    profile: &str,
    choices: (&[String], &[String]),
    downloads: &Pending<'_>,
    control: &Control<'_>,
) -> Result<(Plan, Vec<Archive>)> {
    check_cache(root)?;
    let (extras, overlays) = choices;
    let mut changes = manifest::texture_changes(bytes, profile, extras)?;
    let layers = overlay::Layers::resolve(root, bytes, profile, extras, overlays, &mut changes)?;
    ensure!(!changes.is_empty(), "Missing graphics profile");
    let plan = preview_with_downloads(&root.path, donor, &changes, downloads, layers, control)?;
    let switching = plan
        .switches
        .iter()
        .map(|s| s.stock.path.as_str())
        .collect::<HashSet<_>>();
    let mut selected_pack = None;
    let mut archives = Vec::with_capacity(changes.len());
    for change in changes {
        let path = change.original.path.as_str();
        ensure!(
            path.is_ascii()
                && path == path.to_ascii_lowercase()
                && path.ends_with(".s3d")
                && !path.contains('/'),
            "Expected a canonical graphics archive path"
        );
        single_link(&plan.target.path.join(path))?;
        if change.desired != change.original {
            let id = change.desired.graphics_pack_id();
            ensure!(
                overlay::generated(&change.desired)
                    || (change.desired.component == manifest::sections::legacy_id(id)
                        && selected_pack.get_or_insert_with(|| id.to_owned()) == id),
                "Conflicting graphics replacements"
            );
            // An already active replacement must still be reversible.
            if !switching.contains(path) {
                verify_backup(&plan.target, &change.original, control)?;
            }
        }
        archives.push(Archive {
            stock: change.original,
            desired: change.desired,
        });
    }
    Ok((plan, archives))
}

fn verify_backup(target: &Root, stock: &Entry, control: &Control<'_>) -> Result<()> {
    let backup = cache_file(stock, stock);
    verify(target, &backup, control).context("Missing or changed original graphics backup")?;
    single_link(&target.path.join(backup.path))
}

fn verify_files(
    target: &Root,
    archives: &[Archive],
    offset: usize,
    control: &Control<'_>,
) -> Result<()> {
    let names = names_in(&target.path, &[CACHE], true)?;
    let original = target.path.join(CACHE).join("original");
    let backups = if names_in(&target.path.join(CACHE), RESERVED, false)?.contains("original") {
        super::super::check_dir(&original)?;
        names_in(&original, &[], true)?
    } else {
        HashSet::new()
    };
    for (i, archive) in archives.iter().enumerate() {
        check_cancel(control)?;
        let path = &archive.stock.path;
        ensure!(names.contains(path), "Missing active archive {path}");
        verify(target, &archive.desired, control)?;
        single_link(&target.path.join(path))?;
        if archive.stock != archive.desired || backups.contains(path) {
            verify_backup(target, &archive.stock, control)?;
        }
        (control.progress)(offset + i + 1, offset + archives.len());
    }
    check_cancel(control)
}

impl Selection {
    // A download can take minutes. Revalidate even untouched archives and
    // their originals before the first cache or journal write. Switches and
    // their cache sources are checked by the caller against the same plan.
    pub(super) fn recheck(&self, plan: &Plan, control: &Control<'_>) -> Result<()> {
        let target = &plan.target;
        check_cache(target)?;
        self.preflight(target, control)?;
        let switching: HashSet<_> = plan.switches.iter().map(|s| &s.stock.path).collect();
        let names = names_in(&target.path, &[CACHE], true)?;
        for archive in &self.archives {
            check_cancel(control)?;
            let path = &archive.stock.path;
            ensure!(names.contains(path), "Missing active archive {path}");
            if !switching.contains(path) {
                verify(target, &archive.desired, control)?;
                if archive.desired != archive.stock || has_original(target, &archive.stock) {
                    verify_backup(target, &archive.stock, control)?;
                }
            }
            single_link(&target.path.join(path))?;
        }
        Ok(())
    }

    pub(super) fn archive_count(&self) -> usize {
        self.archives.len()
    }

    pub(super) fn preflight(&self, target: &Root, control: &Control<'_>) -> Result<()> {
        self.data.recheck(control)?;
        check_receipt(target, self.data.manifest(), &self.profile)
    }

    pub(super) fn verify(&self, plan: &Plan, control: &Control<'_>) -> Result<()> {
        verify_files(&plan.target, &self.archives, plan.switches.len(), control)?;
        single_link(&plan.target.path.join(CACHE).join("switch.lock"))?;
        self.data.recheck(control)?;
        check_receipt(&plan.target, self.data.manifest(), &self.profile)
    }
}
