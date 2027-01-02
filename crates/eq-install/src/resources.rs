//! Signed resource metadata, separate from game data and the two update feeds.
//! Cached bytes are verified on every use. An unavailable feed cannot choose
//! a different package or turn a stale receipt into a new download.
use crate::{
    Control, Selection, github,
    preferences::{self, Preference},
    trust::{self, Checkpoint, Policy, TrustedKey, valid_pin},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

const INDEX: &str =
    "https://raw.githubusercontent.com/eq-p99-tools/eq-launcher-data/main/resources/index";
const KEYS: &[TrustedKey<'static>] = &[TrustedKey {
    id: "resources-2026-12",
    public_key: [
        53, 27, 190, 139, 99, 48, 132, 145, 130, 176, 57, 93, 157, 226, 145, 246, 197, 171, 93,
        149, 75, 95, 137, 237, 85, 84, 152, 160, 43, 43, 56, 70,
    ],
}];

/// Only a fresh, verified resource list can advertise a download.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Availability {
    pub archive: bool,
    /// The signed list mentions the utility even if this host cannot install it.
    pub proxy_listed: bool,
    pub ninja_listed: bool,
    pub proxy: bool,
    /// Package bytes for this platform if offered in the verified feed.
    pub ninjalooter: Option<u64>,
}

fn enabled_by_default() -> bool {
    true
}

// Omission disables an entry. A present entry, even when disabled, must be
// a complete and valid object. Do not silently accept an explicit null.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resource {
    #[serde(default = "enabled_by_default")]
    enabled: bool,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub executable_sha256: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Proxy {
    #[serde(default = "enabled_by_default")]
    enabled: bool,
    version: String,
    #[serde(default, deserialize_with = "present")]
    windows: Option<Resource>,
    #[serde(default, deserialize_with = "present")]
    linux: Option<Resource>,
    #[serde(default, deserialize_with = "present")]
    macos: Option<Resource>,
}

impl Proxy {
    fn current(&self) -> Option<&Resource> {
        if !self.enabled || !crate::proxy_install::supported() {
            return None;
        }
        let package = if cfg!(windows) {
            &self.windows
        } else if cfg!(target_os = "macos") {
            &self.macos
        } else {
            &self.linux
        };
        package.as_ref().filter(|file| file.enabled)
    }

    fn validate(&self) -> Result<()> {
        validate_packages(
            &self.version,
            "p99-login-proxy",
            "P99LoginProxy",
            self.windows.as_ref(),
            self.linux.as_ref(),
            self.macos.as_ref(),
        )
    }
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct NinjaLooter {
    #[serde(default = "enabled_by_default")]
    enabled: bool,
    version: String,
    #[serde(default, deserialize_with = "present")]
    windows: Option<Resource>,
    #[serde(default, deserialize_with = "present")]
    linux: Option<Resource>,
}

impl NinjaLooter {
    fn current(&self) -> Option<&Resource> {
        if !self.enabled || !crate::ninjalooter::supported() {
            return None;
        }
        let package = if cfg!(windows) {
            &self.windows
        } else {
            &self.linux
        };
        package.as_ref().filter(|file| file.enabled)
    }

    fn validate(&self) -> Result<()> {
        validate_packages(
            &self.version,
            "ninjalooter",
            "ninjalooter",
            self.windows.as_ref(),
            self.linux.as_ref(),
            None,
        )
    }
}

// Both apps publish versioned v2 assets. The repository and asset prefix
// belong to the launcher, so a feed cannot substitute one app for the other.
fn validate_packages(
    v: &str,
    repo: &str,
    app: &str,
    windows: Option<&Resource>,
    linux: Option<&Resource>,
    macos: Option<&Resource>,
) -> Result<()> {
    trust::validate_release(v, "preview")?;
    ensure!(
        semver::Version::parse(v)?.major == 2,
        "Unsupported {app} release"
    );
    for (file, suffix) in [
        (windows, ".zip"),
        (linux, "-x86_64.AppImage"),
        (macos, "-universal.dmg"),
    ] {
        let Some(file) = file else { continue };
        let expected = format!(
            "https://github.com/eq-p99-tools/{repo}/releases/download/v{v}/{app}-{v}{suffix}"
        );
        ensure!(
            file.url == expected
                && (1..=128 << 20).contains(&file.size)
                && valid_pin(&file.sha256)
                && file.executable_sha256.as_deref().is_some_and(valid_pin),
            "Invalid {app} resource for {suffix}"
        );
    }
    ensure!(
        linux.is_none_or(|file| file.executable_sha256.as_ref() == Some(&file.sha256)),
        "Invalid AppImage digest"
    );
    Ok(())
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Lite {
    stock_paths_sha256: String,
    omit: Vec<[usize; 2]>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resources {
    #[serde(default, deserialize_with = "present")]
    archive: Option<Resource>,
    #[serde(default, deserialize_with = "present")]
    proxy: Option<Proxy>,
    #[serde(default, deserialize_with = "present")]
    ninjalooter: Option<NinjaLooter>,
    p99_lite: Lite,
}

impl Resources {
    pub(crate) fn archive(&self) -> Result<&Resource> {
        self.archive
            .as_ref()
            .filter(|file| file.enabled)
            .context("Internet Archive is unavailable. Choose Local ISOs or CDs.")
    }

    pub(crate) fn proxy(&self) -> Result<(&str, &Resource)> {
        self.proxy
            .as_ref()
            .and_then(|proxy| proxy.current().map(|file| (proxy.version.as_str(), file)))
            .context("P99 Login Proxy is unavailable for this platform.")
    }

    fn ninjalooter(&self) -> Result<(&str, &Resource)> {
        self.ninjalooter
            .as_ref()
            .and_then(|app| app.current().map(|file| (app.version.as_str(), file)))
            .context("NinjaLooter is unavailable for this platform.")
    }

    fn availability(&self) -> Availability {
        Availability {
            archive: self.archive().is_ok(),
            proxy_listed: self.proxy.is_some(),
            ninja_listed: self.ninjalooter.is_some(),
            proxy: self.proxy().is_ok(),
            ninjalooter: self.ninjalooter().ok().map(|(_, file)| file.size),
        }
    }

    fn validate(&self) -> Result<()> {
        if let Some(archive) = &self.archive {
            let url = reqwest::Url::parse(&archive.url)?;
            ensure!(
                url.scheme() == "https"
                    && url.host_str() == Some("archive.org")
                    && url.path().starts_with("/download/")
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.port().is_none()
                    && url.fragment().is_none()
                    && url.query().is_none()
                    && archive.executable_sha256.is_none()
                    && valid_pin(&archive.sha256)
                    && archive.size > 0,
                "Invalid Titanium resource"
            );
        }
        if let Some(proxy) = &self.proxy {
            proxy.validate()?;
        }
        if let Some(app) = &self.ninjalooter {
            app.validate()?;
        }
        let mut last = 0;
        ensure!(
            valid_pin(&self.p99_lite.stock_paths_sha256),
            "Missing P99 inventory identity"
        );
        for &[from, to] in &self.p99_lite.omit {
            ensure!(
                from >= last && from < to && to <= crate::titanium::FILE_COUNT,
                "Invalid P99 inventory exclusions"
            );
            last = to;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    checkpoint: Checkpoint,
    index: String,
    signature: Vec<u8>,
}
impl Preference for Record {
    const MAX_BYTES: u64 = 16384;
    fn validate(&self) -> Result<()> {
        ensure!(
            self.index.len() <= trust::MAX_INDEX_BYTES && self.signature.len() == 64,
            "Invalid resource cache"
        );
        Ok(())
    }
}
pub(crate) fn verify(
    doc: &[u8],
    sig: &[u8],
    previous: Option<&Checkpoint>,
) -> Result<(Resources, Checkpoint)> {
    let policy = Policy {
        keys: KEYS,
        channel: "stable",
        now: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        max_lifetime: 31 * 86400,
        previous,
    };
    let (resources, checkpoint) = trust::verify_resources(&policy, doc, sig)?;
    resources.validate()?;
    Ok((resources, checkpoint))
}
fn directory() -> Result<PathBuf> {
    Ok(crate::config_dir()?.join("resources"))
}
fn cached() -> Result<Option<Resources>> {
    let Some(record) = preferences::load::<Record>(&directory()?.join("stable.json"))? else {
        return Ok(None);
    };
    let (resources, checkpoint) = verify(
        record.index.as_bytes(),
        &record.signature,
        Some(&record.checkpoint),
    )?;
    ensure!(
        record.checkpoint == checkpoint,
        "Mismatched resource checkpoint"
    );
    Ok(Some(resources))
}

/// A comparison is possible only for a verified local image and a fresh
/// signed offer. Self-managed updates without a matching receipt are unknown.
pub fn tool_update_available(
    root: &std::path::Path,
    tool: crate::manifest::v2::Tool,
    control: &Control<'_>,
) -> Result<bool> {
    use crate::manifest::v2::Tool;
    let Some(list) = cached()? else {
        return Ok(false);
    };
    let (offered, installed) = match tool {
        Tool::Proxy => (
            list.proxy()?.0,
            crate::proxy_install::installed_version(root, control)?,
        ),
        Tool::NinjaLooter => (
            list.ninjalooter()?.0,
            crate::ninjalooter::installed_version(root, control)?,
        ),
    };
    newer_offer(offered, &installed)
}

fn newer_offer(offered: &str, installed: &str) -> Result<bool> {
    Ok(semver::Version::parse(offered)?
        .cmp_precedence(&semver::Version::parse(installed)?)
        .is_gt())
}

/// No network or writes. Missing cache is unknown. Expired, damaged or
/// untrusted records are errors, never authorization to start a download.
pub fn availability() -> Result<Option<Availability>> {
    Ok(cached()?.map(|resources| resources.availability()))
}

pub(crate) fn load(control: &Control<'_>) -> Result<Resources> {
    let Some(signed) = github::fetch_index(INDEX, control)? else {
        return cached()?
            .context("Cannot check the signed resource list. Reconnect and try again.");
    };
    let root = directory()?;
    let _lock = crate::ma_store::lock(&root)?;
    let path = root.join("stable.json");
    let prior = preferences::load::<Record>(&path)?;
    let (resources, checkpoint) = verify(
        &signed.doc,
        &signed.sig,
        prior.as_ref().map(|p| &p.checkpoint),
    )?;
    ensure!(!control.cancel.load(Ordering::Relaxed), "cancelled");
    if prior.as_ref().map(|r| &r.checkpoint) != Some(&checkpoint) {
        preferences::save(
            &path,
            &Record {
                checkpoint,
                index: String::from_utf8(signed.doc)?,
                signature: signed.sig,
            },
        )?;
    }
    Ok(resources)
}

/// Warm the small independent feed on the background file-list worker.
pub fn refresh(control: &Control<'_>) -> Result<()> {
    load(control).map(|_| ())
}

pub(crate) fn ninjalooter(control: &Control<'_>) -> Result<(String, Resource)> {
    let resources = load(control)?;
    let (version, file) = resources.ninjalooter()?;
    Ok((version.to_owned(), file.clone()))
}

/// Narrow only a managed P99 health check. Keep all patch files and any
/// explicitly selected packs. Never change the installer or recovery receipt.
pub fn apply_p99_scope(selection: &mut Selection) {
    if selection.revision.starts_with("titanium-p99-v")
        && let Ok(Some(resources)) = cached()
    {
        resources.p99_lite.apply(selection);
    }
}
impl Lite {
    fn apply(&self, selection: &mut Selection) {
        if selection.generation != "titanium" || !selection.revision.starts_with("titanium-p99-v") {
            return;
        }
        let mut paths: Vec<_> = selection
            .files
            .iter()
            .filter(|f| f.component == "titanium")
            .map(|f| f.path.to_ascii_lowercase())
            .filter(|p| !p.starts_with("titanium.stock/"))
            .collect();
        paths.sort_unstable();
        let key = trust::sha256((paths.join("\n") + "\n").as_bytes());
        if key != self.stock_paths_sha256 || self.omit.iter().any(|r| r[1] > paths.len()) {
            return;
        }
        let omitted: HashSet<_> = self
            .omit
            .iter()
            .flat_map(|&[start, end]| paths[start..end].iter())
            .collect();
        selection.files.retain(|entry| {
            let path = entry.path.to_ascii_lowercase();
            if entry.component == "titanium"
                && (path.starts_with("titanium.stock/") || omitted.contains(&path))
            {
                selection.excluded.push(entry.path.clone());
                return false;
            }
            true
        });
        selection.excluded.sort_unstable();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        let file = |suffix: &str| {
            serde_json::json!({
                "url": format!("https://github.com/eq-p99-tools/p99-login-proxy/releases/download/v2.9.0-rc.1/P99LoginProxy-2.9.0-rc.1{suffix}"),
                "size": 100, "sha256": "a".repeat(64), "executable_sha256": "a".repeat(64)
            })
        };
        serde_json::json!({
            "schema": 1, "version": 1, "issued_at": 100, "expires_at": 200,
            "key_id": "test", "channel": "stable",
            "archive": {"url": "https://archive.org/download/demo/discs.zip",
                        "size": 100, "sha256": "a".repeat(64)},
            "proxy": {
                "version": "2.9.0-rc.1", "windows": file(".zip"),
                "linux": file("-x86_64.AppImage"), "macos": file("-universal.dmg")
            },
            "p99_lite": {"stock_paths_sha256": "0".repeat(64), "omit": [[0,5],[8,10]]}
        })
    }

    fn signed(
        doc: &serde_json::Value,
        previous: Option<&Checkpoint>,
    ) -> Result<(Resources, Checkpoint)> {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let key = Ed25519KeyPair::from_seed_unchecked(&[1; 32]).unwrap();
        let keys = [TrustedKey {
            id: "test",
            public_key: key.public_key().as_ref().try_into().unwrap(),
        }];
        let policy = Policy {
            keys: &keys,
            channel: "stable",
            now: 150,
            max_lifetime: 100,
            previous,
        };
        let bytes = serde_json::to_vec(doc)?;
        let (resources, checkpoint) =
            trust::verify_resources(&policy, &bytes, key.sign(&bytes).as_ref())?;
        resources.validate()?;
        Ok((resources, checkpoint))
    }

    #[test]
    fn disabled_and_omitted_downloads_can_return_with_new_signed_versions() -> Result<()> {
        let mut doc = fixture();
        let (original, first) = signed(&doc, None)?;
        let expected = Availability {
            archive: true,
            proxy_listed: true,
            ninja_listed: false,
            proxy: crate::proxy_install::supported(),
            ninjalooter: None,
        };
        assert_eq!(original.availability(), expected);
        doc["version"] = 2.into();
        doc["archive"]["enabled"] = false.into();
        let (disabled, second) = signed(&doc, Some(&first))?;
        assert!(disabled.archive().is_err());
        assert_eq!(
            disabled.availability(),
            Availability {
                archive: false,
                ..expected
            }
        );
        assert!(signed(&fixture(), Some(&second)).is_err());
        doc["version"] = 3.into();
        doc["archive"]["enabled"] = true.into();
        doc["proxy"]["enabled"] = false.into();
        let (disabled, third) = signed(&doc, Some(&second))?;
        assert!(disabled.proxy().is_err());
        assert_eq!(
            disabled.availability(),
            Availability {
                proxy: false,
                ..expected
            }
        );
        doc["version"] = 4.into();
        doc.as_object_mut().unwrap().remove("archive");
        doc.as_object_mut().unwrap().remove("proxy");
        let (none, fourth) = signed(&doc, Some(&third))?;
        assert!(none.archive().is_err() && none.proxy().is_err());
        assert_eq!(
            none.availability(),
            Availability {
                archive: false,
                proxy_listed: false,
                proxy: false,
                ..expected
            }
        );
        assert_eq!(none.p99_lite.omit, [[0, 5], [8, 10]]);
        let mut restored = fixture();
        restored["version"] = 5.into();
        restored["proxy"]["enabled"] = true.into();
        assert_eq!(signed(&restored, Some(&fourth))?.0.availability(), expected);
        Ok(())
    }

    #[test]
    fn proxy_availability_is_per_platform() -> Result<()> {
        for platform in ["windows", "linux", "macos"] {
            let mut doc = fixture();
            let expected = crate::proxy_install::supported() && platform != std::env::consts::OS;
            doc["proxy"][platform]["enabled"] = false.into();
            let (disabled, _) = signed(&doc, None)?;
            assert!(disabled.availability().proxy_listed);
            assert_eq!(disabled.availability().proxy, expected);
            assert!(disabled.availability().archive);
            doc["proxy"].as_object_mut().unwrap().remove(platform);
            let (omitted, _) = signed(&doc, None)?;
            assert!(omitted.availability().proxy_listed);
            assert_eq!(omitted.proxy().is_ok(), expected);
        }
        Ok(())
    }

    fn with_ninjalooter() -> serde_json::Value {
        let mut doc = fixture();
        doc["ninjalooter"] = serde_json::json!({
            "version": "2.0.0-rc.10",
            "windows": {
                "url": "https://github.com/eq-p99-tools/ninjalooter/releases/download/v2.0.0-rc.10/ninjalooter-2.0.0-rc.10.zip",
                "size": 101, "sha256": "a".repeat(64), "executable_sha256": "b".repeat(64)
            },
            "linux": {
                "url": "https://github.com/eq-p99-tools/ninjalooter/releases/download/v2.0.0-rc.10/ninjalooter-2.0.0-rc.10-x86_64.AppImage",
                "size": 102, "sha256": "c".repeat(64), "executable_sha256": "c".repeat(64)
            }
        });
        doc
    }

    #[test]
    fn ninjalooter_availability_tracks_signed_app_and_platform_flags() -> Result<()> {
        let (omitted, first) = signed(&fixture(), None)?;
        let other = omitted.availability();
        assert!(!other.ninja_listed);
        assert!(other.ninjalooter.is_none() && omitted.ninjalooter().is_err());
        let listed = Availability {
            ninja_listed: true,
            ..other
        };
        let mut doc = with_ninjalooter();
        doc["version"] = 2.into();
        doc["ninjalooter"]["enabled"] = false.into();
        let (disabled, second) = signed(&doc, Some(&first))?;
        assert_eq!(disabled.availability(), listed);
        assert!(disabled.ninjalooter().is_err());
        doc["version"] = 3.into();
        doc["ninjalooter"]["enabled"] = true.into();
        let (resources, _) = signed(&doc, Some(&second))?;
        let size = match (std::env::consts::ARCH, std::env::consts::OS) {
            ("x86_64", "windows") => Some(101),
            ("x86_64", "linux") => Some(102),
            _ => None,
        };
        assert_eq!(
            resources.availability(),
            Availability {
                ninjalooter: size,
                ..listed
            }
        );
        if let Some(bytes) = size {
            let (version, file) = resources.ninjalooter()?;
            assert_eq!(version, "2.0.0-rc.10");
            assert_eq!(file.size, bytes);
        } else {
            assert!(resources.ninjalooter().is_err());
        }
        for platform in ["windows", "linux"] {
            let mut doc = with_ninjalooter();
            let expected = Availability {
                ninjalooter: size.filter(|_| platform != std::env::consts::OS),
                ..listed
            };
            doc["ninjalooter"][platform]["enabled"] = false.into();
            assert_eq!(signed(&doc, None)?.0.availability(), expected);
            doc["ninjalooter"].as_object_mut().unwrap().remove(platform);
            assert_eq!(signed(&doc, None)?.0.availability(), expected);
        }
        Ok(())
    }

    #[test]
    fn ninjalooter_rejects_substituted_assets_even_when_disabled() {
        let mut original = with_ninjalooter();
        original["ninjalooter"]["enabled"] = false.into();
        let app = &original["ninjalooter"];
        let url = app["windows"]["url"].as_str().unwrap();
        for (path, invalid) in [
            ("/ninjalooter", serde_json::Value::Null),
            ("/ninjalooter/windows", serde_json::Value::Null),
            ("/ninjalooter/version", "1.0.0".into()),
            ("/ninjalooter/version", "2.0.0-rc.9".into()),
            (
                "/ninjalooter/windows/url",
                url.replace("/ninjalooter/", "/other/").into(),
            ),
            (
                "/ninjalooter/windows/url",
                url.replace(".zip", ".exe").into(),
            ),
            ("/ninjalooter/windows/url", app["linux"]["url"].clone()),
            ("/ninjalooter/windows/sha256", "X".repeat(64).into()),
            ("/ninjalooter/windows/executable_sha256", "bad".into()),
            (
                "/ninjalooter/linux/executable_sha256",
                "a".repeat(64).into(),
            ),
            ("/ninjalooter/linux/size", 0.into()),
            ("/ninjalooter/windows/size", ((128 << 20) + 1).into()),
        ] {
            let mut doc = original.clone();
            *doc.pointer_mut(path).unwrap() = invalid;
            assert!(signed(&doc, None).is_err(), "{path}");
        }
        original["ninjalooter"]["macos"] = original["proxy"]["macos"].clone();
        assert!(signed(&original, None).is_err());
    }

    #[test]
    fn validate_all_present_entries_and_require_p99_even_when_downloads_are_off() {
        for (path, invalid) in [
            ("/proxy/macos/url", "https://example.com/other.dmg".into()),
            ("/proxy/linux/executable_sha256", "b".repeat(64).into()),
            ("/proxy/windows/url", "https://example.com/other.exe".into()),
            ("/proxy/version", "1.1.0".into()),
            (
                "/archive/url",
                "https://archive.org.example/download/demo/discs.zip".into(),
            ),
            ("/archive/sha256", "bad".into()),
            ("/p99_lite/omit", serde_json::json!([[0, 5], [4, 8]])),
            ("/p99_lite/stock_paths_sha256", "bad".into()),
            ("/proxy/windows", serde_json::Value::Null),
            ("/archive/enabled", "false".into()),
        ] {
            let mut doc = fixture();
            doc["archive"]["enabled"] = false.into();
            doc["proxy"]["enabled"] = false.into();
            *doc.pointer_mut(path).unwrap() = invalid;
            assert!(signed(&doc, None).is_err(), "{path}");
        }
        let mut doc = fixture();
        doc.as_object_mut().unwrap().remove("p99_lite");
        assert!(signed(&doc, None).is_err());
    }

    #[test]
    fn scope_only_omits_known_stock_and_never_server_files() {
        let file = |s: &str, c: &str| crate::Entry {
            path: s.into(),
            component: c.into(),
            size: 1,
            kind: crate::Kind::Required,
            sha256: "a".repeat(64),
        };
        let mut selection = Selection {
            server_component: None,
            revision: "titanium-p99-v62".into(),
            generation: "titanium".into(),
            files: vec![
                file("z", "titanium"),
                file("keep", "p99-v62"),
                file("a", "titanium"),
                file("Titanium.stock/x.original", "titanium"),
            ],
            excluded: vec![],
        };
        let rule = Lite {
            stock_paths_sha256: trust::sha256(b"a\nz\n"),
            omit: vec![[1, 2]],
        };
        let mut unknown = selection.clone();
        unknown.revision = "titanium".into();
        rule.apply(&mut unknown);
        assert_eq!(unknown.files.len(), 4);
        let mut unknown = selection.clone();
        unknown.files[0].path = "changed".into();
        rule.apply(&mut unknown);
        assert_eq!(unknown.files.len(), 4);
        rule.apply(&mut selection);
        assert_eq!(selection.files.len(), 2);
        assert_eq!(selection.files[0].path, "keep");
        assert_eq!(selection.files[1].path, "a");
    }
    #[test]
    #[ignore = "operator-supplied signed resource manifest and disposable installation inventory"]
    fn check_signed_resources() -> Result<()> {
        let path = PathBuf::from(
            std::env::var_os("RESOURCE_TRIAL").context("missing signed resource directory")?,
        );
        let doc = std::fs::read(path.join("index.json"))?;
        let sig = std::fs::read(path.join("index.sig"))?;
        let (r, _) = verify(&doc, &sig, None)?;
        let mut wrong = doc.clone();
        wrong.push(b' ');
        assert!(verify(&wrong, &sig, None).is_err());
        let inventory =
            std::fs::read(std::env::var_os("INVENTORY_TRIAL").context("missing inventory")?)?;
        crate::titanium::profile::inspect(&inventory)?;
        let mut selection = crate::manifest::resolve(&inventory, "titanium", &[])?;
        let server = |s: &Selection| {
            s.files
                .iter()
                .filter(|f| f.component.starts_with("p99-v"))
                .count()
        };
        let before = server(&selection);
        r.p99_lite.apply(&mut selection);
        assert_eq!(server(&selection), before);
        assert!(!selection.excluded.is_empty());
        println!(
            "{} active, {} server, {} excluded",
            selection.files.len(),
            before,
            selection.excluded.len()
        );
        Ok(())
    }
}

#[test]
fn tool_offers_compare_release_precedence() -> Result<()> {
    assert!(newer_offer("2.0.1", "2.0.0")?);
    assert!(!newer_offer("2.0.0", "2.0.0")?);
    assert!(!newer_offer("1.9.9", "2.0.0")?);
    assert!(newer_offer("2.0.0-rc.13", "2.0.0-rc.12")?);
    assert!(!newer_offer("2.0.0-rc.12", "2.0.0-rc.13")?);
    Ok(())
}
