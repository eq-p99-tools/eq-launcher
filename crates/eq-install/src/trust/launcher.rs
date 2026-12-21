//! Metadata for the launcher's own artifacts. No URLs, user-controlled
//! destination names or MA Client signing keys are accepted here.
use super::{Checkpoint, Policy, Purpose, authenticate, valid_pin, validate_release};
use anyhow::{Result, ensure};
use serde::Deserialize;

pub const WINDOWS: &str = "windows-x64.zip";
pub const LINUX: &str = "linux-x64.AppImage";
pub const MAC: &str = "macos-universal.dmg";
pub const MAX_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub executable_sha256: String,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub release: String,
    pub commit: String,
    pub assets: Vec<Package>,
}

pub fn verify(policy: &Policy<'_>, doc: &[u8], sig: &[u8]) -> Result<(Release, u64, Checkpoint)> {
    let (index, checkpoint) = authenticate::<Release>(policy, doc, sig, Purpose::Launcher)?;
    let release = index.content;
    validate_release(&release.release, policy.channel)?;
    ensure!(
        release.commit.len() == 40
            && release
                .commit
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "Invalid launcher source revision"
    );
    // The DMG is optional. Require each expected package exactly once.
    let required: &[&str] = match release.assets.len() {
        2 => &[WINDOWS, LINUX],
        3 => &[WINDOWS, LINUX, MAC],
        _ => anyhow::bail!("Unexpected launcher package count"),
    };
    for &suffix in required {
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == format!("eq-launcher-v{}-{suffix}", release.release))
            .ok_or_else(|| anyhow::anyhow!("Missing or incorrect launcher package"))?;
        ensure!(
            (1..=MAX_BYTES).contains(&asset.size)
                && valid_pin(&asset.sha256)
                && valid_pin(&asset.executable_sha256)
                && (suffix != LINUX || asset.executable_sha256 == asset.sha256),
            "Invalid launcher package metadata"
        );
    }
    Ok((release, index.expires_at, checkpoint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::{TrustedKey, sha256};
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;
    #[test]
    fn launcher_checks_the_entire_signed_release() -> Result<()> {
        let key = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
        let keys = [TrustedKey {
            id: "fixture",
            public_key: key.public_key().as_ref().try_into()?,
        }];
        let mut policy = Policy {
            keys: &keys,
            channel: "stable",
            now: 20,
            max_lifetime: 100,
            previous: None,
        };
        let doc = json!({"key_id":"fixture","channel":"stable","issued_at":10,"expires_at":90,
            "schema":1,"version":2,"commit":"b".repeat(40),"release":"1.0.0",
            "assets":([WINDOWS,LINUX,MAC].map(|suffix|json!({"name":format!("eq-launcher-v1.0.0-{suffix}"),
                "size":42,"sha256":sha256(b"test"),"executable_sha256":sha256(b"test")})))});
        let original = serde_json::to_vec(&doc)?;
        let sig = key.sign(&original);
        let (_, _, prior) = verify(&policy, &original, sig.as_ref())?;
        policy.previous = Some(&prior);
        let [win, linux, mac] = [&doc["assets"][0], &doc["assets"][1], &doc["assets"][2]];
        let mut desktop = doc.clone();
        desktop["version"] = json!(3);
        desktop["assets"] = json!([win, linux]);
        let bytes = serde_json::to_vec(&desktop)?;
        let (release, _, _) = verify(&policy, &bytes, key.sign(&bytes).as_ref())?;
        assert_eq!(release.assets.len(), 2);
        for assets in [
            json!([win]),
            json!([win, win]),
            json!([win, mac]),
            json!([linux, mac]),
            json!([win, linux, linux]),
            json!([win, linux, mac, mac]),
        ] {
            desktop["assets"] = assets;
            let invalid = serde_json::to_vec(&desktop)?;
            assert!(verify(&policy, &invalid, key.sign(&invalid).as_ref()).is_err());
        }
        for (path, value) in [
            ("/version", json!(1)),
            ("/commit", json!("bad")),
            ("/assets/2/name", json!("evil.zip")),
            ("/assets/1/sha256", json!(sha256(b"other"))),
            ("/release", json!("1.0.0-rc.1")),
        ] {
            let mut changed = doc.clone();
            *changed.pointer_mut(path).unwrap() = value;
            if path != "/version" {
                changed["version"] = json!(3);
            }
            let bytes = serde_json::to_vec(&changed)?;
            assert!(verify(&policy, &bytes, sig.as_ref()).is_err());
            assert!(verify(&policy, &bytes, key.sign(&bytes).as_ref()).is_err());
        }
        policy.now = 90;
        assert!(verify(&policy, &original, sig.as_ref()).is_err());
        Ok(())
    }
}
