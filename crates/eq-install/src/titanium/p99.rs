//! Review an optional server package before changing an installation.
mod archive;
mod download;
pub mod update;
use super::{
    Allocation, Control, Entry, File, Path, PathBuf, Result, active, ensure, fs, manifest, space,
};
use crate::{Kind, manifest::P99Release, transfers::Settings};
use anyhow::Context;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    sync::Arc,
};

const LIMIT: u64 = 64 * 1024 * 1024;
pub(super) const REQUIRED: [&str; 2] = ["dsetup.dll", "spells_us.txt"];

// The inventory already records every stock backup. A backup with a
// replacement is an ordinary overlay, not a disabled zone asset.
pub(super) fn disabled_backups(files: &[Entry]) -> BTreeMap<String, &Entry> {
    let replacements: BTreeSet<_> = files
        .iter()
        .filter(|file| file.component.starts_with("p99-v"))
        .map(|file| file.path.to_ascii_lowercase())
        .collect();
    files
        .iter()
        .filter(|file| file.component == "titanium" && file.kind == Kind::Required)
        .filter_map(|file| {
            let path = file
                .path
                .strip_prefix("Titanium.stock/")?
                .strip_suffix(".original")?;
            let key = path.to_ascii_lowercase();
            (P99Release::zone_asset(path) && !replacements.contains(&key)).then_some((key, file))
        })
        .collect()
}

#[derive(Clone)]
pub struct Package {
    version: u32,
    bytes: Arc<[u8]>,
    items: Arc<[archive::Item]>,
    source: String,
    digest: String,
    disable: BTreeSet<String>,
    warning: Option<String>,
}

impl std::fmt::Debug for Package {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Package")
            .field("version", &self.version)
            .field("sha256", &self.digest)
            .finish()
    }
}

impl Package {
    pub fn version(&self) -> u32 {
        self.version
    }
    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn digest(&self) -> &str {
        &self.digest
    }
    pub fn matches_release(&self, release: &P99Release) -> bool {
        release.enabled
            && self.version == release.version
            && self.digest == release.sha256
            && self.bytes.len() as u64 == release.size
            && self.disable == release.disabled_paths()
    }
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }
    pub fn files(&self) -> impl ExactSizeIterator<Item = &str> {
        self.items.iter().map(|i| i.path.as_str())
    }

    fn entry(&self, item: &archive::Item) -> Entry {
        Entry {
            path: item.path.clone(),
            sha256: item.sha256.clone(),
            size: item.size,
            component: format!("p99-v{}", self.version),
            kind: if item.path.to_ascii_lowercase().starts_with("uifiles/") {
                Kind::Skin
            } else {
                Kind::Required
            },
        }
    }

    /// Offline catalog generation only. Reuse the installer's archive
    /// validation, classification and settings policy without extracting.
    pub fn scan_entries(path: &Path, release: &P99Release) -> Result<Vec<Entry>> {
        release.validate()?;
        let control = Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        };
        let pkg = Self::review(
            release.version,
            local_bytes(path, release, &control)?,
            path.display().to_string(),
            Some(release),
        )?;
        Ok(pkg
            .items
            .iter()
            .filter(|item| !crate::scan::local_setting(&item.path))
            .map(|item| pkg.entry(item))
            .collect())
    }

    fn review(
        version: u32,
        bytes: Vec<u8>,
        source: String,
        pin: Option<&P99Release>,
    ) -> Result<Self> {
        ensure!(
            version >= 62 && bytes.len() <= LIMIT as usize,
            "Unsupported P99 files"
        );
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(&bytes) {
            write!(digest, "{byte:02x}")?;
        }
        if let Some(release) = pin {
            release.validate()?;
            ensure!(
                version == release.version
                    && bytes.len() as u64 == release.size
                    && digest == release.sha256,
                "The P99 v{version} ZIP does not match its expected size and SHA-256."
            );
        }
        let items = archive::inspect(&bytes)?;
        let disable = pin.map(P99Release::disabled_paths).unwrap_or_default();
        ensure!(
            items
                .iter()
                .all(|item| !disable.contains(&item.path.to_ascii_lowercase())),
            "A disabled P99 zone asset is also included in the ZIP"
        );
        ensure!(
            REQUIRED.iter().all(|path| items
                .iter()
                .any(|item| item.size != 0 && item.path.eq_ignore_ascii_case(path))),
            "Incomplete P99 server package"
        );
        Ok(Self {
            version,
            bytes: bytes.into(),
            items: items.into(),
            source,
            digest,
            disable,
            warning: pin
                .is_none()
                .then(|| "Local package has no built-in checksum.".into()),
        })
    }

    /// Local files need the same signed authorization as downloaded packages.
    pub fn local(path: &Path) -> Result<Self> {
        let control = Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        };
        let release = authorized_release(&control)?;
        let version = version_of(path).context("Expected P99FilesV<number>.zip")?;
        ensure!(
            version == release.version,
            "P99 version differs from the signed file list"
        );
        let bytes = local_bytes(path, &release, &control)?;
        Self::review(version, bytes, path.display().to_string(), Some(&release))
    }
}

pub(super) fn authorized_release(control: &Control<'_>) -> Result<P99Release> {
    let signed = crate::trust::data::cached(control)?;
    manifest::p99_release(signed.manifest())?.context("The signed file list has no P99 release")
}

fn local_bytes(path: &Path, release: &P99Release, control: &Control<'_>) -> Result<Vec<u8>> {
    ensure!(
        super::local_size(path)? == release.size,
        "Unexpected local P99 ZIP size"
    );
    download::read_local(File::open(path)?, release.size, control)
}

fn version_of(path: &Path) -> Option<u32> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let n = name.strip_prefix("p99filesv")?.strip_suffix(".zip")?;
    let v = n.parse::<u32>().ok()?;
    (v >= 62 && v.to_string() == n).then_some(v)
}

pub(super) fn cached(
    directory: &Path,
    version: u32,
    control: &Control<'_>,
) -> Result<Option<PathBuf>> {
    let mut candidate = None;
    for entry in fs::read_dir(directory)? {
        active(control)?;
        let path = entry?.path();
        if version_of(&path) == Some(version) {
            ensure!(
                candidate.replace(path).is_none(),
                "Duplicate P99 ZIP versions in working directory"
            );
        }
    }
    Ok(candidate)
}

fn reserve(plan: &mut space::Plan, parent: &Path, total: u64, count: usize) {
    let file = |bytes| Allocation {
        directory: parent.to_owned(),
        bytes,
        present: 0,
    };
    plan.additions.push(file(total));
    plan.additions
        .extend(std::iter::repeat_n(file(0), count + 128));
}

pub(super) fn pending_budget(plan: &mut space::Plan, parent: &Path) {
    reserve(plan, parent, archive::MAX_TOTAL, archive::MAX_FILES);
}

pub(super) fn budget(plan: &mut space::Plan, parent: &Path, package: &Package) {
    reserve(
        plan,
        parent,
        package.items.iter().map(|item| item.size).sum(),
        package.items.len(),
    );
}

/// Only the release selected from the authenticated manifest can be reviewed.
/// Hold that exact ZIP in memory through approval. Never rediscover a version
/// or reopen a working-directory path after the user has reviewed it.
pub fn check(
    directory: &Path,
    installed: Option<u32>,
    release: &P99Release,
    settings: Settings,
    control: &Control<'_>,
) -> Result<Option<Package>> {
    active(control)?;
    release.validate()?;
    if installed.is_some_and(|v| v >= release.version) {
        return Ok(None);
    }
    ensure!(
        &authorized_release(control)? == release,
        "P99 release changed. Refresh and review again."
    );
    settings.validate()?;
    let mut plan = space::Plan::default();
    pending_budget(&mut plan, directory);
    space::check(&plan)?;
    let cwd = std::env::current_dir()?;
    acquire(&cwd, release, control, || {
        download::fetch(release, settings, control)
    })
    .map(Some)
}

fn acquire(
    cwd: &Path,
    release: &P99Release,
    control: &Control<'_>,
    download: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Package> {
    active(control)?;
    let version = release.version;
    let (bytes, source) = if let Some(path) = cached(cwd, version, control)? {
        // A corrupt local match must fail visibly, never silently fall back.
        let bytes = local_bytes(&path, release, control)?;
        (bytes, path.display().to_string())
    } else {
        let origin = if release.url.starts_with("https://www.project1999.com/") {
            "Project 1999"
        } else {
            "Google Drive"
        };
        (download()?, format!("{origin} · P99FilesV{version}.zip"))
    };
    active(control)?;
    let package = Package::review(version, bytes, source, Some(release))?;
    active(control)?;
    Ok(package)
}

fn save_stock(root: &Path, file: &mut Entry) -> Result<()> {
    let backup = format!("Titanium.stock/{}.original", file.path);
    manifest::validate_path(&backup)?;
    let dest = root.join(&backup);
    fs::create_dir_all(dest.parent().context("Missing backup parent")?)?;
    super::absent(&dest)?;
    fs::rename(root.join(&file.path), dest)?;
    file.path = backup;
    Ok(())
}

// Only an unpublished scratch installation reaches this path.
pub(super) fn apply(
    pkg: &Package,
    root: &Path,
    files: &mut Vec<Entry>,
    control: &Control<'_>,
) -> Result<()> {
    let mut plan = space::Plan::default();
    budget(&mut plan, root, pkg);
    plan.additions.push(Allocation {
        directory: root.to_owned(),
        bytes: super::INVENTORY_RESERVE,
        present: 0,
    });
    space::check(&plan)?;
    let temp = tempfile::tempdir_in(root.parent().context("Missing staging directory")?)?;
    archive::extract(&pkg.bytes, temp.path(), &pkg.items, control)?;
    let mut stock: BTreeMap<_, _> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.to_ascii_lowercase(), i))
        .collect();
    // Resolve the entire set against the freshly extracted media before
    // moving anything. Never interpret a manifest string as a disk path.
    ensure!(stock.len() == files.len(), "Duplicate Titanium asset");
    let mut disable = Vec::new();
    for key in &pkg.disable {
        active(control)?;
        let index = stock
            .remove(key)
            .context("Missing expected Titanium zone file")?;
        let file = &files[index];
        ensure!(
            file.component == "titanium" && file.kind == Kind::Required,
            "Expected stock Titanium zone"
        );
        disable.push(index);
    }
    for index in disable {
        active(control)?;
        save_stock(root, &mut files[index])?;
    }
    for item in pkg.items.iter() {
        active(control)?;
        let key = item.path.to_ascii_lowercase();
        if let Some(index) = stock.remove(&key) {
            save_stock(root, &mut files[index])?;
        }
        let path = root.join(&item.path);
        fs::create_dir_all(path.parent().context("Missing destination parent")?)?;
        super::absent(&path)?;
        fs::rename(temp.path().join(&item.path), path)?;
        files.push(pkg.entry(item));
    }
    Ok(())
}

#[test]
fn payload_recheck_includes_the_reviewed_server_patch() -> Result<()> {
    use super::{Remaining, Source, preview};
    let dir = tempfile::tempdir()?;
    let package = Package {
        version: 63,
        bytes: Arc::from([]),
        items: Arc::from([archive::Item {
            path: "example.dat".into(),
            size: 17,
            sha256: "0".repeat(64),
        }]),
        source: "synthetic".into(),
        digest: String::new(),
        disable: BTreeSet::new(),
        warning: None,
    };
    let dest = dir.path().join("new");
    let plain = space::with_available(&[u64::MAX], || preview(&dest, Source::Archive))?;
    let available = space::with_available(&[u64::MAX], || {
        plain.stage_budget(dir.path(), Remaining::Payload)
    })?
    .required;
    let patched = space::with_available(&[u64::MAX], || plain.with_p99(package))?;
    let err = space::with_available(&[available], || {
        patched.stage_budget(dir.path(), Remaining::Payload)
    })
    .unwrap_err();
    assert!(err.to_string().contains("shortfall"));
    assert!(fs::read_dir(dir.path())?.next().is_none());
    Ok(())
}

#[test]
fn cwd_packages_are_exact_and_numeric() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for name in [
        "P99FilesV062.zip",
        "P99FilesV61.zip",
        "P99FilesV105.zip.bak",
        "P99FilesV62.zip",
        "p99filesv100.ZIP",
    ] {
        fs::write(dir.path().join(name), b"x")?;
    }
    let control = Control {
        cancel: &false.into(),
        progress: &|_, _| {},
    };
    let path = cached(dir.path(), 62, &control)?.unwrap();
    assert_eq!(path.file_name().unwrap(), "P99FilesV62.zip");
    assert!(cached(dir.path(), 99, &control)?.is_none());
    let synthetic = P99Release {
        disable: vec![],
        enabled: true,
        version: 62,
        size: 2,
        sha256: "a".repeat(64),
        url: "https://www.project1999.com/files/P99FilesV62.zip".into(),
    };
    assert!(local_bytes(&path, &synthetic, &control).is_err());
    Ok(())
}

#[test]
fn selected_release_is_pinned_before_inspection_for_both_sources() -> Result<()> {
    use std::io::{Cursor, Write as _};
    use zip::{ZipWriter, write::SimpleFileOptions};
    let dir = tempfile::tempdir()?;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for name in
        REQUIRED
            .into_iter()
            .chain(["eqhost.txt", "uifiles/default/EQUI.xml", "overlap.eqg"])
    {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(b"sample")?;
    }
    let bytes = zip.finish()?.into_inner();
    let mut release = P99Release {
        disable: vec!["sample.eqg".into()],
        enabled: true,
        version: 63,
        url: "https://www.project1999.com/files/P99FilesV63.zip".into(),
        size: bytes.len() as u64,
        sha256: Sha256::digest(&bytes)
            .iter()
            .fold(String::new(), |mut s, byte| {
                write!(s, "{byte:02x}").unwrap();
                s
            }),
    };
    release.validate()?;
    let control = Control {
        cancel: &false.into(),
        progress: &|_, _| {},
    };
    fs::write(dir.path().join("P99FilesV100.zip"), b"ignored")?;
    let remote = acquire(dir.path(), &release, &control, || Ok(bytes.clone()))?;
    assert!(remote.matches_release(&release));
    let mut modified = release.clone();
    modified.disable = vec!["different.eqg".into()];
    assert!(!remote.matches_release(&modified));
    modified.disable = vec!["OVERLAP.EQG".into()];
    let error = acquire(dir.path(), &modified, &control, || Ok(bytes.clone())).unwrap_err();
    assert!(error.to_string().contains("also included in the ZIP"));
    check_disabled_assets(&remote, &control)?;
    assert_eq!(remote.version(), 63);
    assert_eq!(remote.digest(), release.sha256);
    let path = dir.path().join("P99FilesV63.zip");
    fs::write(&path, &bytes)?;
    let entries = Package::scan_entries(&path, &release)?;
    assert_eq!(entries.len(), REQUIRED.len() + 2);
    assert!(
        entries
            .iter()
            .all(|e| e.component == "p99-v63" && e.path != "eqhost.txt")
    );
    assert!(entries.iter().any(|e| e.kind == Kind::Skin));
    let local = || -> Result<Vec<u8>> { panic!("must use exact working-directory match") };
    let package = acquire(dir.path(), &release, &control, local)?;
    assert_eq!(package.digest(), remote.digest());
    let mut corrupt = bytes.clone();
    corrupt[4] ^= 1;
    fs::write(&path, &corrupt)?;
    assert!(Package::scan_entries(&path, &release).is_err());
    let error = acquire(dir.path(), &release, &control, local).unwrap_err();
    assert!(error.to_string().contains("SHA-256"));
    assert_eq!(package.bytes.as_ref(), bytes);
    release.size += 1;
    assert!(acquire(dir.path(), &release, &control, local).is_err());
    release.size -= 1;
    fs::remove_file(&path)?;
    let error = acquire(dir.path(), &release, &control, || Ok(corrupt)).unwrap_err();
    assert!(error.to_string().contains("SHA-256"));
    let settings = Settings::default();
    assert!(check(dir.path(), Some(64), &release, settings, &control)?.is_none());
    release.url = "http://example.invalid/".into();
    assert!(check(dir.path(), None, &release, settings, &control).is_err());
    Ok(())
}

#[test]
fn existing_backup_survives() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut file = Entry {
        path: "stock.dat".into(),
        size: 1,
        component: "titanium".into(),
        sha256: "0".repeat(64),
        kind: Kind::Required,
    };
    let orig = dir.path().join(&file.path);
    fs::write(&orig, b"a")?;
    let mut second = file.clone();
    save_stock(dir.path(), &mut file)?;
    fs::write(&orig, b"b")?;
    assert!(save_stock(dir.path(), &mut second).is_err());
    assert_eq!(fs::read(dir.path().join(file.path))?, b"a");
    assert_eq!(fs::read(orig)?, b"b");
    Ok(())
}

#[cfg(test)]
fn check_disabled_assets(package: &Package, control: &Control<'_>) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let mut files = vec![];
    for path in ["eqgame.exe", "Sample.EQG", "untouched.eqg", "overlap.eqg"] {
        fs::write(root.join(path), b"stock")?;
        files.push(Entry {
            path: path.into(),
            component: "titanium".into(),
            kind: Kind::Required,
            size: 5,
            sha256: crate::trust::sha256(b"stock"),
        });
    }
    let mut invalid = package.clone();
    invalid.disable.insert("unavailable.eqg".into());
    assert!(apply(&invalid, root, &mut files, control).is_err());
    assert!(!root.join("Titanium.stock").exists());
    apply(package, root, &mut files, control)?;
    assert!(!root.join("Sample.EQG").exists());
    assert_eq!(
        fs::read(root.join("Titanium.stock/Sample.EQG.original"))?,
        b"stock"
    );
    assert_eq!(fs::read(root.join("untouched.eqg"))?, b"stock");
    assert_eq!(fs::read(root.join("overlap.eqg"))?, b"sample");
    assert_eq!(
        fs::read(root.join("Titanium.stock/overlap.eqg.original"))?,
        b"stock"
    );
    fs::write(root.join(super::INVENTORY), super::inventory(&files)?)?;
    let installed = super::profile::ServerFiles::load(root)?;
    assert!(installed.disabled("sample.eqg"));
    assert!(!installed.disabled("untouched.eqg"));
    assert!(!installed.disabled("overlap.eqg"));
    Ok(())
}
