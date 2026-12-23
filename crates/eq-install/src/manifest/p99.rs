//! P99 package metadata is authoritative only in an authenticated data
//! release. A player inventory cannot grant trust.
use super::Manifest;
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::BTreeSet;

const DRIVE: &str = "https://drive.usercontent.google.com/download?id=";
const QUERY: &str = "&export=download&confirm=t";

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
        ensure!(
            self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "Invalid P99 ZIP SHA-256"
        );
        // Compare the original spelling. Reject URLs that only match after
        // normalization, duplicate query parameters, fragments or credentials.
        let drive = self
            .url
            .strip_prefix(DRIVE)
            .and_then(|rest| rest.strip_suffix(QUERY))
            .is_some_and(|id| {
                (1..=128).contains(&id.len())
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            });
        ensure!(
            drive
                || self.url
                    == format!(
                        "https://www.project1999.com/files/P99FilesV{}.zip",
                        self.version
                    ),
            "Unsupported P99 ZIP URL"
        );
        Ok(())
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
            "url":format!("{DRIVE}synthetic{QUERY}")
        })
    }

    #[test]
    fn only_explicit_manifest_metadata_nominates_a_release() -> Result<()> {
        assert_eq!(p99_release(DEMO)?, None);
        let mut doc: Value = serde_json::from_slice(DEMO)?;
        doc["p99"] = example();
        assert_eq!(
            p99_release(&serde_json::to_vec(&doc)?)?,
            Some(serde_json::from_value(example())?)
        );
        doc["p99"]["version"] = json!(63);
        doc["p99"]["url"] = json!("https://www.project1999.com/files/P99FilesV63.zip");
        doc["p99"]["size"] = json!(64 << 20);
        assert_eq!(
            p99_release(&serde_json::to_vec(&doc)?)?.unwrap().version,
            63
        );
        doc["schema"] = json!(2);
        assert!(p99_release(&serde_json::to_vec(&doc)?).is_err());
        Ok(())
    }

    #[test]
    fn paused_p99_is_unavailable_without_removing_or_relaxing_pins() -> Result<()> {
        let mut doc: Value = serde_json::from_slice(DEMO)?;
        doc["p99"] = example();
        doc["p99"]["enabled"] = json!(false);
        assert!(p99_release(&serde_json::to_vec(&doc)?)?.is_none());
        doc["p99"]["enabled"] = json!(true);
        assert_eq!(
            p99_release(&serde_json::to_vec(&doc)?)?.unwrap().version,
            62
        );
        doc["p99"]["enabled"] = json!("true");
        assert!(p99_release(&serde_json::to_vec(&doc)?).is_err());
        doc["p99"]["enabled"] = json!(false);
        doc["p99"]["url"] = json!("http://example.invalid");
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
            doc["p99"] = example();
            doc["p99"][field] = bad;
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
    fn only_canonical_versioned_or_drive_download_urls() -> Result<()> {
        let mut release: P99Release = serde_json::from_value(example())?;
        for url in [
            "http://www.project1999.com/files/P99FilesV62.zip",
            "https://www.project1999.com/files/P99FilesV63.zip",
            "https://www.project1999.com/files/P99FilesV062.zip",
            "https://www.project1999.com/files/../files/P99FilesV62.zip",
            "https://www.project1999.com/files/P99FilesV62.zip?mirror=1",
            "https://www.project1999.com@other.example/files/P99FilesV62.zip",
            "https://drive.usercontent.google.com.other.example/download?id=abc&export=download&confirm=t",
            "https://drive.usercontent.google.com/download?id=&export=download&confirm=t",
            "https://drive.usercontent.google.com/download?id=abc%26&export=download&confirm=t",
            "https://drive.usercontent.google.com/download?id=abc&id=xyz&export=download&confirm=t",
            "https://drive.usercontent.google.com/download?id=abc&export=download",
            "https://drive.usercontent.google.com/download?id=abc&export=download&confirm=t#other",
        ] {
            release.url = url.into();
            assert!(release.validate().is_err(), "{url}");
        }
        Ok(())
    }
}
