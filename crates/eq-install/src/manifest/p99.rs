//! P99 package metadata is authoritative only in an authenticated data
//! release. A player inventory cannot grant trust.
use super::Manifest;
use crate::trust::valid_pin;
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::BTreeSet;

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct P99Release {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    pub version: u32,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    /// Stock zone assets backed up without an active replacement.
    pub disable: Vec<String>,
}

impl P99Release {
    pub(crate) fn disabled_paths(&self) -> BTreeSet<String> {
        self.disable
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect()
    }

    pub(crate) fn zone_asset(path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        super::validate_path(path).is_ok()
            && lower
                .strip_suffix(".eqg")
                .or_else(|| lower.strip_suffix("_environmentemitters.txt"))
                .is_some_and(|zone| {
                    zone.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && zone.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                })
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.version >= 62, "Unsupported P99 ZIP version");
        ensure!(
            self.disable.len() <= 1024
                && self.disable.iter().all(|path| Self::zone_asset(path))
                && self.disabled_paths().len() == self.disable.len(),
            "Invalid or duplicate P99 stock zone path"
        );
        ensure!(
            (1..=64 * 1024 * 1024).contains(&self.size),
            "Invalid P99 ZIP size"
        );
        ensure!(valid_pin(&self.sha256), "Invalid P99 ZIP SHA-256");
        crate::manifest::validate_publisher_url(&self.url)
    }
}

/// Parse a complete manifest. Authenticate its source before using any URL.
pub fn p99_release(json: &[u8]) -> Result<Option<P99Release>> {
    Ok(Manifest::parse(json)?.p99.filter(|release| release.enabled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const DEMO: &[u8] = include_bytes!("../../../../fixtures/demo.json");

    fn example() -> Value {
        json!({
            "version":62,"size":123,"sha256":"a".repeat(64), "disable":["Zone1.eqg", "zone1_EnvironmentEmitters.txt"],
            "url":"https://drive.usercontent.google.com/download?id=synthetic&export=download&confirm=t"
        })
    }

    fn add_server(doc: &mut Value) -> &mut Value {
        let mut pkg = example();
        pkg.as_object_mut().unwrap().remove("version");
        let components = doc["components"].as_array_mut().unwrap();
        components.push(
            json!({"id":"p99-v62","type":"server_layer","server":"p99","version":62,"package":pkg}),
        );
        components.last_mut().unwrap()
    }

    #[test]
    fn only_explicit_manifest_metadata_nominates_a_release() -> Result<()> {
        assert_eq!(p99_release(DEMO)?, None);
        let mut doc: Value = serde_json::from_slice(DEMO)?;
        add_server(&mut doc);
        assert_eq!(
            p99_release(&serde_json::to_vec(&doc)?)?,
            Some(serde_json::from_value(example())?)
        );
        doc["components"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["version"] = json!(63);
        doc["components"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["package"]["url"] =
            json!("https://www.project1999.com/files/P99FilesV63.zip");
        doc["components"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["package"]["size"] = json!(64 << 20);
        assert_eq!(
            p99_release(&serde_json::to_vec(&doc)?)?.unwrap().version,
            63
        );
        doc["schema"] = json!(1);
        assert!(p99_release(&serde_json::to_vec(&doc)?).is_err());
        Ok(())
    }

    #[test]
    fn paused_p99_is_unavailable_without_removing_or_relaxing_pins() -> Result<()> {
        let mut doc: Value = serde_json::from_slice(DEMO)?;
        add_server(&mut doc);
        doc["components"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["package"]["enabled"] = json!(false);
        assert!(p99_release(&serde_json::to_vec(&doc)?)?.is_none());
        doc["components"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["package"]["enabled"] = json!(true);
        assert_eq!(
            p99_release(&serde_json::to_vec(&doc)?)?.unwrap().version,
            62
        );
        doc["components"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["package"]["enabled"] = json!("true");
        assert!(p99_release(&serde_json::to_vec(&doc)?).is_err());
        doc["components"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["package"]["enabled"] = json!(false);
        doc["components"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["package"]["url"] = json!("http://example.invalid");
        assert!(p99_release(&serde_json::to_vec(&doc)?).is_err());
        Ok(())
    }

    #[test]
    fn bad_pins_reject_the_entire_manifest() -> Result<()> {
        for (field, bad) in [
            ("version", json!(61)),
            ("size", json!(0)),
            ("size", json!((64 << 20) + 1)),
            ("sha256", json!("A".repeat(64))),
            ("sha256", json!("g".repeat(64))),
            ("sha256", json!("0".repeat(63))),
            ("unexpected", json!(1)),
        ] {
            let mut doc: Value = serde_json::from_slice(DEMO)?;
            add_server(&mut doc);
            doc["components"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap()["package"][field] = bad;
            let raw = serde_json::to_vec(&doc)?;
            assert!(p99_release(&raw).is_err(), "{field}");
            assert!(crate::manifest::profiles(&raw).is_err(), "{field}");
        }
        Ok(())
    }

    #[test]
    fn only_explicit_safe_zone_assets_can_be_disabled() -> Result<()> {
        let mut doc = example();
        doc.as_object_mut().unwrap().remove("disable");
        assert!(serde_json::from_value::<P99Release>(doc).is_err());
        let mut release: P99Release = serde_json::from_value(example())?;
        release.validate()?;
        release.disable.push("ZONE1.EQG".into());
        assert!(release.validate().is_err());
        for unsafe_name in [
            "../zone.eqg",
            "maps/zone.eqg",
            "C:\\zone.eqg",
            "eqhost.txt",
            "eqgame.exe",
            "login-servers.txt",
            "zone.eqg.original",
            "nul.eqg",
            ".eqg",
            "_EnvironmentEmitters.txt",
        ] {
            release.disable = vec![unsafe_name.into()];
            assert!(release.validate().is_err(), "{unsafe_name}");
        }
        release.disable.clear();
        release.validate()
    }

    #[test]
    fn p99_uses_the_shared_publisher_url_policy() -> Result<()> {
        let mut release: P99Release = serde_json::from_value(example())?;
        for url in [
            "https://downloads.example.org/patches/current.zip",
            "https://www.project1999.com/files/P99FilesV62.zip?mirror=1",
            "https://drive.usercontent.google.com/download?id=abc&export=download",
        ] {
            release.url = url.into();
            release.validate()?;
        }
        for url in [
            "http://www.project1999.com/files/P99FilesV62.zip",
            "https://www.project1999.com@other.example.org/files/P99FilesV62.zip",
            "https://127.0.0.1/files/P99FilesV62.zip",
            "https://drive.usercontent.google.com/download?id=abc&export=download&confirm=t#other",
        ] {
            release.url = url.into();
            assert!(release.validate().is_err(), "{url}");
        }
        Ok(())
    }
}
