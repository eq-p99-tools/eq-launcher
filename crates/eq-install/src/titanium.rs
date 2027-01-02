//! Full Titanium media installation into a new directory. Keep this separate
//! from donor repair: only the exact qualified media may supply executables.
pub(crate) mod discs;
pub(crate) mod fetch;
mod images;
pub mod p99;
pub mod profile;
mod siblings;
pub use siblings::expand_iso_selection;
#[cfg(test)]
mod tests;

use crate::{
    Control, Entry, State, hash_file, manifest, scan,
    space::{self, Allocation, VolumeBudget},
};
use anyhow::{Context, Result, ensure};
use same_file::Handle;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

// Keep preview and local installation offline. The extractor supports one
// qualified layout. Remote media must also match the signed resource list.
pub const ZIP_SIZE: u64 = 3_632_472_747;
pub const FILE_COUNT: usize = 4867;
pub const GAME_BYTES: u64 = 3_777_223_461;
pub const INVENTORY: &str = "Titanium.inventory.json";
const INVENTORY_RESERVE: u64 = 16 * 1024 * 1024;
// The seven SHA-256 pins correspond to the exact mounted
// members of the supported disc images, data1.hdr then data1.cab through data6.cab.
const CABINET_SHA256: [&str; 7] = [
    "019077aa8589ec68378f7e26caf62378f4e45eb36ee053638d57272ef2daa883",
    "2c0030bce0a295516b7e75bd96fd144a8162bc60433dfb13d16669fe343f3093",
    "1b641089b8c078163a00c660f742b0acf9b1adbebff75adb6b74e121f50c6e82",
    "13be87090226d607e2779d77f3669c956ae8318bae01c467aedfc769481ef8ba",
    "99ae4b6023dd4d0e8b4a8b6d781e94519025e6c7fb0b33bcddfc426ef29f04e6",
    "fcc3401c389d39730dfb30230f0e4542dcccafc634dee1b8f6f93e59f772683a",
    "fce2227b16ee03e84d29a766e0754d52532ce16ea316e225a382c635b726eb52",
];

/// Read the local inventory without following links or opening special files.
/// Missing metadata is normal for installations created outside the launcher.
pub fn read_inventory(directory: &Path) -> Result<Option<Vec<u8>>> {
    p99::update::read_inventory(&crate::repair::Root::open(directory)?)
}

// Pins identify a byte-for-byte copy of this particular Archive item. They
// make no claim of publisher authenticity or compatibility with other media.
const ZIP_HASH: &str = "da8ab58020dc9755a2d2197d4453f4f1176660dfb73209b54b9cfc08a541069d";
const DISCS: [(&str, u64, &str); 5] = [
    (
        "EverQuest Titanium/EQ_TITANIUM_CD1.iso",
        730734592,
        "535f1f801cd8b5ec9aaebbe2ada0faeea820fef4d209c62f02241f805e0ef5b0",
    ),
    (
        "EverQuest Titanium/EQ_TITANIUM_CD2.iso",
        732563456,
        "16fb375b446c64a665534048ffba080c61eecdd954daa9edea3df94718e393af",
    ),
    (
        "EverQuest Titanium/EQ_TITANIUM_CD3.iso",
        732563456,
        "f545b74549bffbbbe9324de4a61e9c4c621af55f50036447bfc3c36f042b3f24",
    ),
    (
        "EverQuest Titanium/EQ_TITANIUM_CD4.iso",
        732563456,
        "fb0c723ceccad6e162b8cc1592c419f004afc6b6ca1f759a511c0aee78383bfe",
    ),
    (
        "EverQuest Titanium/EQ_TITANIUM_CD5.iso",
        711628800,
        "97553fe25bdaa189632b4d119886f28fc5bdfead07ca012e18da7565ccf4dada",
    ),
];

/// The archive reports cumulative bytes in this order. Use the actual sizes
/// to show an equal share of progress for each disc image.
pub fn disc_image_sizes() -> [u64; 5] {
    DISCS.map(|(_, bytes, _)| bytes)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Archive,
    Zip(PathBuf),
    Isos(Vec<PathBuf>),
    /// Initially selected mounted disc. A swap may change its mount path.
    Cds(PathBuf),
}

#[derive(Debug)]
pub struct Plan {
    parent: PathBuf,
    identity: Handle,
    destination: PathBuf,
    source: Source,
    p99: Option<p99::Package>,
    pending: Option<(manifest::P99Release, Option<PathBuf>)>,
    budget: VolumeBudget,
    saved: Option<fetch::resume::Record>,
    settings: crate::transfers::Settings,
}

impl Plan {
    /// Review records the selected version and source without opening or
    /// downloading the ZIP. Reserve for the largest acceptable extraction.
    pub fn request_p99(mut self, release: manifest::P99Release) -> Result<Self> {
        release.validate()?;
        ensure!(
            self.p99.is_none() && self.pending.is_none(),
            "P99 already selected"
        );
        let local = p99::cached(
            &std::env::current_dir()?,
            release.version,
            &Control {
                cancel: &false.into(),
                progress: &|_, _| {},
            },
        )?;
        self.pending = Some((release, local));
        self.budget = self.initial_budget()?;
        Ok(self)
    }
    pub fn p99_version(&self) -> Option<u32> {
        self.pending
            .as_ref()
            .map(|(r, _)| r.version)
            .or_else(|| self.p99.as_ref().map(p99::Package::version))
    }
    /// Checkpoint hint only. The transfer verifies it before sending any Range request.
    pub fn saved_archive_bytes(&self) -> u64 {
        self.saved.as_ref().map_or(0, |record| record.bytes)
    }

    /// Remove only the reviewed checkpoint and partial download, never local media.
    pub fn discard_archive(self) -> Result<()> {
        self.recheck()?;
        let record = self.saved.as_ref().context("No saved Titanium download")?;
        fetch::resume::discard(&self.parent, record)
    }

    /// Upper bound for a complete download, including if a resume is refused.
    pub fn download_bytes(&self) -> u64 {
        let media = if matches!(self.source, Source::Archive) {
            ZIP_SIZE
        } else {
            0
        };
        media
            + match &self.pending {
                Some((release, None)) => release.size,
                _ => 0,
            }
    }
    pub fn with_p99(mut self, package: p99::Package) -> Result<Self> {
        ensure!(
            self.p99.is_none() && self.pending.is_none(),
            "P99 already selected"
        );
        self.p99 = Some(package);
        self.budget = self.initial_budget()?;
        Ok(self)
    }
    pub fn p99_package(&self) -> Option<&p99::Package> {
        self.p99.as_ref()
    }
    fn initial_budget(&self) -> Result<VolumeBudget> {
        let remaining = match self.source {
            Source::Isos(_) => Remaining::Images,
            Source::Cds(_) => Remaining::Payload,
            _ => Remaining::All,
        };
        self.stage_budget(&self.parent, remaining)
    }
    fn stage_budget(&self, directory: &Path, remaining: Remaining) -> Result<VolumeBudget> {
        self.check_remaining(directory, allocation_plan(directory, remaining))
    }
    fn check_remaining(&self, directory: &Path, mut plan: space::Plan) -> Result<VolumeBudget> {
        if let Some(pkg) = &self.p99 {
            p99::budget(&mut plan, directory, pkg);
        } else if self.pending.is_some() {
            p99::pending_budget(&mut plan, directory);
        }
        space::check(&plan)?
            .pop()
            .context("Cannot establish storage requirements")
    }
    fn archive_budget(&self, present: u64) -> Result<()> {
        self.recheck()?;
        let mut cost = allocation_plan(&self.parent, Remaining::All);
        cost.zip[0].present = present;
        self.check_remaining(&self.parent, cost)?;
        Ok(())
    }

    fn disc_budget(&self, output: &Path, written: u64) -> Result<()> {
        ensure!(written <= GAME_BYTES, "Unexpected disc output length");
        self.recheck()?;
        let mut cost = allocation_plan(output, Remaining::Payload);
        cost.additions[0].present = written;
        self.check_remaining(output, cost)?;
        Ok(())
    }

    fn release_zip(&self, zip: &Path) -> Result<()> {
        if let Err(error) = fs::remove_file(zip) {
            // The retained ZIP already occupies space. Charge only the
            // remaining work alongside it and keep TempDir cleanup armed.
            self.stage_budget(&self.parent, Remaining::Cabinets)
                .with_context(|| format!("Cannot release temporary ZIP space ({error})"))?;
        }
        Ok(())
    }
    pub fn settings(&self) -> crate::transfers::Settings {
        self.settings
    }
    pub fn destination(&self) -> &Path {
        &self.destination
    }
    pub fn budget(&self) -> &VolumeBudget {
        &self.budget
    }
    pub fn source(&self) -> &Source {
        &self.source
    }
    fn recheck(&self) -> Result<()> {
        space::existing_directory(&self.parent)?;
        ensure!(
            Handle::from_path(&self.parent)? == self.identity,
            "Parent folder changed. Preview again."
        );
        absent(&self.destination)
    }
}

fn absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => anyhow::bail!(
            "Destination already exists. Choose a new folder name. Existing installations are never replaced."
        ),
    }
}

fn local_size(path: &Path) -> Result<u64> {
    let meta = fs::symlink_metadata(path).context("Cannot open selected media")?;
    ensure!(meta.is_file(), "Choose a regular media file");
    Ok(meta.len())
}

#[derive(Clone, Copy)]
enum Remaining {
    All,
    Images,
    UnpackOnly,
    Cabinets,
    Payload,
}

fn allocation_plan(parent: &Path, remaining: Remaining) -> space::Plan {
    let file = |bytes| Allocation {
        directory: parent.into(),
        bytes,
        present: 0,
    };
    // Upper bound each directory and file's allocation rounding before the
    // authenticated installer header is available. Allow 16 MiB for inventory.
    let mut additions = std::iter::once(file(GAME_BYTES))
        .chain(std::iter::repeat_n(file(0), FILE_COUNT + 64))
        .collect();
    let mut cabinets = discs::cabinet_sizes().map(file).collect();
    // While the ZIP still exists, free space already excludes its size.
    // Recheck later allocations only after releasing that private copy.
    if matches!(remaining, Remaining::UnpackOnly) {
        additions = vec![];
        cabinets = vec![];
    }
    if matches!(remaining, Remaining::Payload) {
        cabinets = vec![];
    }
    space::Plan {
        zip: if matches!(remaining, Remaining::All) {
            vec![file(ZIP_SIZE)]
        } else {
            vec![]
        },
        isos: if matches!(remaining, Remaining::Cabinets | Remaining::Payload) {
            vec![]
        } else {
            DISCS.iter().map(|d| file(d.1)).collect()
        },
        cabinets,
        additions,
        scratch: vec![file(INVENTORY_RESERVE)],
        remove_zip_after_verification: true,
        ..Default::default()
    }
}
fn budget(parent: &Path, remaining: Remaining) -> Result<VolumeBudget> {
    space::check(&allocation_plan(parent, remaining))?
        .pop()
        .context("Cannot establish storage requirements")
}

fn image_sizes(paths: &[PathBuf]) -> Result<Vec<u64>> {
    checked_image_sizes(paths, DISCS.map(|d| d.1))
}

fn checked_image_sizes(paths: &[PathBuf], mut wanted: [u64; DISCS.len()]) -> Result<Vec<u64>> {
    let sizes = paths
        .iter()
        .map(|p| local_size(p))
        .collect::<Result<Vec<_>>>()?;
    let mut sorted = sizes.clone();
    sorted.sort_unstable();
    wanted.sort_unstable();
    ensure!(
        sorted == wanted,
        "Select all five matching Titanium ISO images"
    );
    Ok(sizes)
}

/// No network or writes. All temporary data will be placed on the target volume.
pub fn preview(destination: &Path, source: Source) -> Result<Plan> {
    preview_with_settings(destination, source, crate::transfers::Settings::default())
}

fn new_destination(destination: &Path) -> Result<(PathBuf, PathBuf)> {
    let name = destination
        .file_name()
        .and_then(|n| n.to_str())
        .context("Choose a new folder name")?;
    manifest::validate_path(name)?;
    let destination = std::path::absolute(destination)?;
    let parent = space::existing_directory(
        destination
            .parent()
            .context("Choose an existing parent folder")?,
    )?;
    absent(&destination)?;
    Ok((parent, destination))
}

/// A discard-only review cannot authorize an installation or transfer.
#[derive(Debug)]
pub struct ArchiveDiscard {
    destination: PathBuf,
    parent: crate::repair::Root,
    cache: fetch::resume::Discard,
}

impl ArchiveDiscard {
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    pub fn cache_directory(&self) -> &Path {
        self.cache.path()
    }

    /// Actual partial file length, including any uncommitted tail.
    pub fn bytes(&self) -> u64 {
        self.cache.bytes
    }

    pub fn discard(self) -> Result<()> {
        self.parent.check()?;
        absent(&self.destination)?;
        self.cache.discard(&self.parent.path)
    }
}

/// Read-only recovery is available even if a full install cannot fit.
pub fn review_archive_discard(destination: &Path) -> Result<ArchiveDiscard> {
    let (parent, destination) = new_destination(destination)?;
    let parent = crate::repair::Root::open(&parent)?;
    let cache = fetch::resume::Discard::review(&parent.path)?;
    Ok(ArchiveDiscard {
        destination,
        parent,
        cache,
    })
}

pub fn preview_with_settings(
    destination: &Path,
    source: Source,
    settings: crate::transfers::Settings,
) -> Result<Plan> {
    settings.validate()?;
    let (parent, destination) = new_destination(destination)?;
    let remaining = match &source {
        Source::Cds(root) => {
            ensure!(root.is_absolute(), "Choose the mounted disc folder");
            space::existing_directory(root).context("Insert the first CD and select its drive")?;
            Remaining::Payload
        }
        Source::Isos(paths) => {
            image_sizes(paths)?;
            Remaining::Images
        }
        Source::Zip(path) => {
            ensure!(
                local_size(path)? == ZIP_SIZE,
                "Expected the original five-disc Titanium ZIP from Internet Archive"
            );
            Remaining::All
        }
        Source::Archive => Remaining::All,
    };
    Ok(Plan {
        saved: if matches!(source, Source::Archive) {
            fetch::resume::review(&parent)?
        } else {
            None
        },
        pending: None,
        settings,
        p99: None,
        identity: Handle::from_path(&parent)?,
        budget: budget(&parent, remaining)?,
        parent,
        destination,
        source,
    })
}

fn active(control: &Control<'_>) -> Result<()> {
    ensure!(
        !control.cancel.load(Ordering::Relaxed),
        "Installation cancelled"
    );
    Ok(())
}

// Never parse a user-controlled path after qualifying its contents. Capture a
// bounded copy first and use only private files throughout the extraction.
fn copy_input(src: &Path, dest: &Path, size: u64, control: &Control<'_>) -> Result<()> {
    ensure!(local_size(src)? == size, "Media size changed");
    let mut src = File::open(src)?.take(size + 1);
    let mut out = File::create_new(dest)?;
    let mut bytes = vec![0; 256 * 1024];
    let mut done = 0;
    loop {
        active(control)?;
        let n = src.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        done += n as u64;
        ensure!(done <= size, "Oversized media");
        out.write_all(&bytes[..n])?;
        (control.progress)(done as usize, size as usize);
    }
    ensure!(done == size, "Truncated media");
    Ok(())
}

fn read_images(
    plan: &Plan,
    root: &Path,
    control: &Control<'_>,
    stage: &dyn Fn(&'static str),
) -> Result<Vec<PathBuf>> {
    let dir = root.join("images");
    fs::create_dir(&dir)?;
    let zip = root.join("media.zip");
    match &plan.source {
        Source::Cds(_) => anyhow::bail!("Physical discs must be read one at a time"),
        Source::Isos(paths) => {
            let mut ordered = [const { None }; 5];
            let mut cost = allocation_plan(&plan.parent, Remaining::Images);
            for (i, (path, size)) in paths.iter().zip(image_sizes(paths)?).enumerate() {
                stage("Copying and checking local discs");
                plan.recheck()?;
                plan.check_remaining(&plan.parent, cost.clone())?;
                let private = dir.join(format!("{i}.iso"));
                copy_input(path, &private, size, control)?;
                let hash = hash_file(&private, control)?;
                let index = DISCS
                    .iter()
                    .position(|d| d.2 == hash)
                    .context("Unrecognized Titanium disc")?;
                ensure!(ordered[index].replace(private).is_none(), "Duplicate disc");
                cost.isos[index].present = size;
            }
            return ordered
                .into_iter()
                .map(|p| p.context("Missing disc"))
                .collect();
        }
        Source::Zip(path) => {
            stage("Copying local ZIP");
            copy_input(path, &zip, ZIP_SIZE, control)?;
        }
        Source::Archive => {
            fetch::download(plan, &zip, control, stage)?;
        }
    }
    active(control)?;
    stage("Checking ZIP integrity");
    ensure!(
        local_size(&zip)? == ZIP_SIZE && hash_file(&zip, control)? == ZIP_HASH,
        "Unexpected Titanium ZIP. Check your source or retry the download."
    );
    plan.recheck()?;
    budget(&plan.parent, Remaining::UnpackOnly)?;
    stage("Extracting and verifying five discs");
    let paths = images::unpack(&zip, &dir, control)?;
    plan.release_zip(&zip)?;
    Ok(paths)
}

fn inventory(entries: &[Entry]) -> Result<Vec<u8>> {
    let files = entries
        .iter()
        .map(manifest::v2::File::from)
        .collect::<Vec<_>>();
    if let Some(component) = files
        .iter()
        .map(|f| &f.component)
        .find(|id| id.starts_with("p99-v"))
    {
        return Ok(serde_json::to_vec(&serde_json::json!({
            "schema":2,"revision":format!("titanium-{component}"),"generation":"titanium",
            "profiles":[{"id":"titanium","server":"p99","executable":"original","components":["titanium",component]}],
            "components":[{"id":"titanium","type":"content"},{"id":component,"type":"server_layer","server":"p99","version":component[5..].parse::<u32>()?,"ui_files":entries.iter().filter(|e|e.component==*component&&e.kind==crate::Kind::Skin).map(|e|&e.path).collect::<Vec<_>>()}],"files":files
        }))?);
    }
    Ok(serde_json::to_vec(&serde_json::json!({
        "schema":2,"revision":"titanium-cds-1","generation":"titanium",
        "profiles":[{"id":"titanium","server":"eqemu","executable":"original","components":["titanium"]}],
        "components":[{"id":"titanium","type":"content"}],"files":files
    }))?)
}

fn verify_payload(payload: &Path, files: &[Entry], control: &Control<'_>) -> Result<()> {
    let doc = inventory(files)?;
    let selection = manifest::resolve(&doc, "titanium", &[])?;
    let report = scan::inspect_staged(payload, &selection, control)?;
    ensure!(
        report.findings.len() == files.len()
            && report.findings.iter().all(|f| f.state == State::Verified),
        "Staged installation failed its integrity check"
    );
    // The scan may take minutes. Recheck the actual remaining write with
    // all media and the staged payload already occupying this volume.
    space::check(&space::Plan {
        additions: vec![Allocation {
            directory: payload.to_owned(),
            bytes: doc.len() as u64,
            present: 0,
        }],
        ..Default::default()
    })?;
    File::create_new(payload.join(INVENTORY))?.write_all(&doc)?;
    Ok(())
}

fn publish(plan: &Plan, payload: &Path, control: &Control<'_>) -> Result<()> {
    plan.recheck()?;
    active(control)?;
    publish_new(payload, &plan.destination)
}

fn publish_new(payload: &Path, destination: &Path) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::{
            fs::{CWD, RenameFlags, renameat_with},
            io::Errno,
        };
        match renameat_with(CWD, payload, CWD, destination, RenameFlags::NOREPLACE) {
            Err(Errno::INVAL | Errno::NOTSUP) => publish_over_own(payload, destination)?,
            result => result?,
        }
    }
    #[cfg(windows)]
    // TempPath requests a same-volume Windows move without REPLACE_EXISTING.
    // The enclosing TempDir owns the directory tree on failure.
    tempfile::TempPath::try_from_path(payload)?.persist_noclobber(destination)?;
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    anyhow::bail!("Scratch installation requires Windows, Linux or macOS");
    Ok(())
}

/// For NFS and FUSE drivers such as ntfs-3g, which refuse all rename flags.
/// Creating the folder claims its name. The rename replaces only that empty one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish_over_own(payload: &Path, destination: &Path) -> Result<()> {
    fs::create_dir(destination)?;
    fs::rename(payload, destination).inspect_err(|_| {
        let _ = fs::remove_dir(destination);
    })?;
    Ok(())
}

/// Consumes the reviewed plan. The caller must obtain explicit consent first.
/// A cancelled transfer keeps its private checkpoint for a later review.
/// Other temporary installation data is discarded on failure.
pub fn install(plan: Plan, control: &Control<'_>, stage: &dyn Fn(&'static str)) -> Result<()> {
    install_with_discs(plan, control, stage, &mut |_, _| {
        anyhow::bail!("Choose the interactive CD installation to change discs")
    })
}

/// The callback returns a mounted folder for the requested 1-based disc.
/// A retry carries the error from the previous attempt. No drive handles
/// are retained during the callback, so the user can eject the old CD.
pub fn install_with_discs(
    mut plan: Plan,
    control: &Control<'_>,
    stage: &dyn Fn(&'static str),
    next: &mut dyn FnMut(usize, Option<&str>) -> Result<PathBuf>,
) -> Result<()> {
    active(control)?;
    plan.recheck()?;
    plan.initial_budget()?;
    if let Some((release, local)) = plan.pending.take() {
        ensure!(
            p99::authorized_release(control)? == release,
            "P99 files changed. Review the installation again."
        );
        let package = if let Some(path) = local {
            stage("Checking local Project 1999 files");
            p99::Package::local(&path)?
        } else {
            stage("Downloading Project 1999 files");
            p99::check(&plan.parent, None, &release, plan.settings, control)?
                .context("No P99 package available")?
        };
        ensure!(
            package.matches_release(&release),
            "Project 1999 files changed during setup."
        );
        plan = plan.with_p99(package)?;
        active(control)?;
        plan.recheck()?;
    }

    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp = builder
        .prefix(".eq-launcher-install-")
        .tempdir_in(&plan.parent)?;
    let root = temp.path();
    let payload = root.join("payload");
    fs::create_dir(&payload)?;
    let mut files = if matches!(plan.source, Source::Cds(_)) {
        const LABELS: [&str; 5] = [
            "Reading CD 1 of 5",
            "Reading CD 2 of 5",
            "Reading CD 3 of 5",
            "Reading CD 4 of 5",
            "Reading CD 5 of 5",
        ];
        discs::extract_cds(&payload, control, &mut |n, reason, written| {
            active(control)?;
            let label = LABELS
                .get(n.wrapping_sub(1))
                .context("Invalid disc number")?;
            let folder = next(n, reason)?;
            active(control)?;
            plan.disc_budget(&payload, written)?;
            stage(label);
            Ok(folder)
        })?
    } else {
        let paths = read_images(&plan, root, control, stage)?;
        active(control)?;
        plan.recheck()?;
        plan.stage_budget(root, Remaining::Cabinets)?;
        let cabinets = root.join("cabinets");
        fs::create_dir(&cabinets)?;
        stage("Reading disc cabinets");
        discs::extract(&paths, &cabinets, &payload, control, || {
            stage("Extracting game files");
            plan.recheck()?;
            plan.stage_budget(&payload, Remaining::Payload)?;
            Ok(())
        })?
    };
    ensure!(
        files.len() == FILE_COUNT
            && files.iter().map(|f| f.size).sum::<u64>() == GAME_BYTES
            && files
                .iter()
                .any(|f| f.path.eq_ignore_ascii_case("eqgame.exe")),
        "Incomplete Titanium game group"
    );
    if let Some(bytes) = plan.p99_package() {
        let release = p99::authorized_release(control)?;
        ensure!(
            bytes.matches_release(&release),
            "P99 files changed. Review the installation again."
        );
        stage("Applying P99 files and preserving original files");
        p99::apply(bytes, &payload, &mut files, control)?;
    }
    stage("Verifying installation");
    verify_payload(&payload, &files, control)?;
    stage("Finishing installation");
    publish(&plan, &payload, control)
}
