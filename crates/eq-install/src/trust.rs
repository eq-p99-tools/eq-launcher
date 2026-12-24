//! Authenticate a release offline using a dedicated, caller-supplied Ed25519
//! key allowlist. The detached signature covers the exact UTF-8 JSON bytes,
//! including whitespace. The index contains no keys or download locations.
//!
//! Limit reads before calling this API. Supply a trusted clock and the last
//! accepted checkpoint for this channel. Persist the new checkpoint only
//! after validating the manifest and catalog schemas and their relationship.
//! Reverify cached releases on reuse so expiry and key removal still apply.
use anyhow::{Context, Result, ensure};
use ring::{digest, signature};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

pub mod data;
pub(crate) mod launcher;

pub const MAX_INDEX_BYTES: usize = 4096;
pub const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct TrustedKey<'a> {
    pub id: &'a str,
    pub public_key: [u8; 32],
}

/// Trusted inputs, kept independent of the release and its transport.
/// All timestamps and lifetimes are in seconds. The Unix epoch is the origin.
pub struct Policy<'a> {
    pub keys: &'a [TrustedKey<'a>],
    pub channel: &'a str,
    pub now: u64,
    pub max_lifetime: u64,
    /// None only on first use. A missing/corrupt established checkpoint
    /// must be handled by the caller before invoking verification.
    pub previous: Option<&'a Checkpoint>,
}

/// High-water mark for one channel, independent of signing-key rotation.
/// Keep in trusted storage. This record does not authenticate a release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    purpose: Purpose,
    channel: String,
    version: u64,
    index_sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Purpose {
    Data,
    Client,
    Launcher,
    Resources,
}

pub(crate) fn verify_resources(
    policy: &Policy<'_>,
    doc: &[u8],
    sig: &[u8],
) -> Result<(crate::resources::Resources, Checkpoint)> {
    let (index, checkpoint) = authenticate(policy, doc, sig, Purpose::Resources)?;
    Ok((index.content, checkpoint))
}

#[derive(Debug, Deserialize)]
struct Index<T> {
    schema: u32,
    key_id: String,
    channel: String,
    version: u64,
    issued_at: u64,
    expires_at: u64,
    #[serde(flatten)]
    content: T,
    // Flattened payloads consume their own fields. Capture everything left
    // explicitly so a mixed data/client envelope cannot be accepted.
    #[serde(flatten)]
    unknown: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
}

// Each payload type accepts exactly its own fields. Mixing client and data
// fields, or adding unrecognized fields, must fail before authentication.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pins {
    manifest_sha256: String,
    catalog_sha256: String,
}

/// Untrusted download hints only. A match skips a transfer, never the
/// signature, checkpoint, expiry or payload checks in [verify].
pub(crate) fn data_reuse_hints<'a>(
    index: &[u8],
    manifest: &'a [u8],
    catalog: &'a [u8],
) -> [Option<&'a [u8]>; 2] {
    let Ok(index) = serde_json::from_slice::<Index<Pins>>(index) else {
        return [None; 2];
    };
    [
        (sha256(manifest) == index.content.manifest_sha256).then_some(manifest),
        (sha256(catalog) == index.content.catalog_sha256).then_some(catalog),
    ]
}

/// The precise authenticated byte slices. Parse these directly instead of
/// reopening files that could have changed after verification.
#[derive(Debug)]
pub struct VerifiedRelease<'a> {
    index: Index<Pins>,
    checkpoint: Checkpoint,
    manifest: &'a [u8],
    catalog: &'a [u8],
}

impl<'a> VerifiedRelease<'a> {
    pub fn version(&self) -> u64 {
        self.index.version
    }

    pub fn channel(&self) -> &str {
        &self.index.channel
    }

    pub fn key_id(&self) -> &str {
        &self.index.key_id
    }

    pub fn expires_at(&self) -> u64 {
        self.index.expires_at
    }

    pub fn manifest(&self) -> &'a [u8] {
        self.manifest
    }

    pub fn catalog(&self) -> &'a [u8] {
        self.catalog
    }

    pub fn manifest_sha256(&self) -> &str {
        &self.index.content.manifest_sha256
    }

    pub fn catalog_sha256(&self) -> &str {
        &self.index.content.catalog_sha256
    }

    pub fn checkpoint(&self) -> &Checkpoint {
        &self.checkpoint
    }
}

fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

pub(crate) fn hex(digest: &[u8]) -> String {
    let mut hex = String::with_capacity(2 * digest.len());
    for byte in digest {
        write!(hex, "{byte:02x}").expect("writing to a String");
    }
    hex
}

/// Whether this is a SHA-256 checksum as [hex] writes it.
pub(crate) fn valid_pin(pin: &str) -> bool {
    pin.len() == 64
        && pin
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn authenticate<T: serde::de::DeserializeOwned>(
    policy: &Policy<'_>,
    index_bytes: &[u8],
    signature_bytes: &[u8],
    purpose: Purpose,
) -> Result<(Index<T>, Checkpoint)> {
    ensure!(
        (1..=MAX_INDEX_BYTES).contains(&index_bytes.len()),
        "Invalid release index size"
    );
    ensure!(
        signature_bytes.len() == 64,
        "Expected a raw Ed25519 signature"
    );
    ensure!(identifier(policy.channel), "Invalid release channel");
    ensure!(
        (1..=64).contains(&policy.keys.len()),
        "Invalid trusted release key count"
    );
    for (i, key) in policy.keys.iter().enumerate() {
        ensure!(
            identifier(key.id)
                && policy.keys[..i]
                    .iter()
                    .all(|other| other.id != key.id && other.public_key != key.public_key),
            "Invalid or ambiguous release key allowlist"
        );
    }

    // Only use the untrusted key ID to look up a preconfigured key.
    let index: Index<T> = serde_json::from_slice(index_bytes).context("Invalid release index")?;
    ensure!(index.unknown.is_empty(), "Unexpected release index fields");
    let key = policy
        .keys
        .iter()
        .find(|k| k.id == index.key_id)
        .context("Release signing key is not trusted")?;
    signature::UnparsedPublicKey::new(&signature::ED25519, key.public_key)
        .verify(index_bytes, signature_bytes)
        .map_err(|_| anyhow::anyhow!("Invalid release signature"))?;
    ensure!(
        index.schema == 1 && index.version > 0,
        "Unsupported release schema or version"
    );
    ensure!(index.channel == policy.channel, "Wrong release channel");
    ensure!(
        index.issued_at <= policy.now && policy.now < index.expires_at,
        "Release is not yet valid or has expired"
    );
    ensure!(
        index.expires_at - index.issued_at <= policy.max_lifetime,
        "Release validity period exceeds policy"
    );

    let checkpoint = Checkpoint {
        purpose,
        channel: index.channel.clone(),
        version: index.version,
        index_sha256: sha256(index_bytes),
    };
    if let Some(prior) = policy.previous {
        ensure!(
            prior.purpose == purpose
                && prior.channel == index.channel
                && prior.version > 0
                && valid_pin(&prior.index_sha256),
            "Invalid release checkpoint for this channel"
        );
        ensure!(
            index.version > prior.version || checkpoint == *prior,
            "Release rollback or conflicting version"
        );
    }
    Ok((index, checkpoint))
}

/// Verify a schema 1 release and both SHA-256 pins. Versions are positive.
/// A same-version retry must use the identical signed index. The validity
/// interval includes issued_at and excludes expires_at.
pub fn verify<'a>(
    policy: &Policy<'_>,
    index_bytes: &[u8],
    signature_bytes: &[u8],
    manifest: &'a [u8],
    catalog: &'a [u8],
) -> Result<VerifiedRelease<'a>> {
    for bytes in [manifest, catalog] {
        ensure!(
            (1..=MAX_ARTIFACT_BYTES).contains(&bytes.len()),
            "Invalid release artifact size"
        );
    }
    let (index, checkpoint) =
        authenticate::<Pins>(policy, index_bytes, signature_bytes, Purpose::Data)?;
    ensure!(
        sha256(manifest) == index.content.manifest_sha256,
        "Manifest SHA-256 mismatch"
    );
    ensure!(
        sha256(catalog) == index.content.catalog_sha256,
        "Layer catalog SHA-256 mismatch"
    );
    Ok(VerifiedRelease {
        index,
        checkpoint,
        manifest,
        catalog,
    })
}

pub const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";
pub const LINUX_TARGET: &str = "x86_64-unknown-linux-gnu";
pub const MAC_INTEL_TARGET: &str = "x86_64-apple-darwin";
pub const MAC_ARM_TARGET: &str = "aarch64-apple-darwin";
pub const MAX_CLIENT_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Client {
    release: String,
    notes: String,
    #[serde(default = "client_enabled")]
    enabled: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

fn client_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    target: String,
    name: String,
    size: u64,
    sha256: String,
}

/// A signed asset description. Only the trusted transport decides the host
/// and storage location. Verify both size and SHA-256 before publication.
#[derive(Clone, Debug)]
pub struct ClientAsset(Asset);

impl ClientAsset {
    pub fn target(&self) -> &str {
        &self.0.target
    }
    pub fn name(&self) -> &str {
        &self.0.name
    }
    pub fn size(&self) -> u64 {
        self.0.size
    }
    pub fn sha256(&self) -> &str {
        &self.0.sha256
    }
}

#[derive(Clone, Debug)]
pub struct VerifiedClient {
    checkpoint: Checkpoint,
    key_id: String,
    expires_at: u64,
    release: String,
    notes: String,
    assets: Vec<ClientAsset>,
}

impl VerifiedClient {
    pub fn checkpoint(&self) -> &Checkpoint {
        &self.checkpoint
    }
    pub fn version(&self) -> u64 {
        self.checkpoint.version
    }
    pub fn channel(&self) -> &str {
        &self.checkpoint.channel
    }
    pub fn key_id(&self) -> &str {
        &self.key_id
    }
    pub fn expires_at(&self) -> u64 {
        self.expires_at
    }
    pub fn release(&self) -> &str {
        &self.release
    }
    pub fn notes(&self) -> &str {
        &self.notes
    }
    pub fn asset(&self, target: &str) -> Option<&ClientAsset> {
        self.assets.iter().find(|asset| asset.target() == target)
    }
}

/// Bare SemVer without a leading "v" or build metadata. Release names are
/// display/transport identifiers. The signed index version orders updates.
pub fn validate_release(release: &str, channel: &str) -> Result<()> {
    ensure!(
        identifier(channel) && release.len() <= 64,
        "Invalid channel or release name"
    );
    let version = semver::Version::parse(release).context("Invalid client release version")?;
    ensure!(version.build.is_empty(), "Build metadata is not supported");
    ensure!(
        !channel.eq_ignore_ascii_case("stable") || version.pre.is_empty(),
        "Prerelease client on stable channel"
    );
    Ok(())
}

fn valid_name(asset: &Asset, release: &str) -> bool {
    let name = &asset.name;
    if name.len() > 128
        || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || crate::manifest::validate_path(name).is_err()
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if lower.split(['.', '-', '_']).any(|part| {
        matches!(
            part,
            "setup"
                | "install"
                | "installer"
                | "uninstall"
                | "bootstrapper"
                | "msi"
                | "msix"
                | "zip"
                | "rar"
                | "tar"
                | "gz"
                | "7z"
                | "xz"
                | "bz2"
                | "zst"
        )
    }) {
        return false;
    }
    match asset.target.as_str() {
        WINDOWS_TARGET => lower.ends_with(".exe"),
        LINUX_TARGET => {
            !name.contains('.')
                || name.ends_with(".AppImage")
                || *name == format!("eq-client-v{release}-{LINUX_TARGET}")
        }
        // The signed index can describe future Mac builds before desktop
        // installation is supported. No bundle or archive is executable.
        MAC_INTEL_TARGET | MAC_ARM_TARGET => {
            *name == format!("eq-client-v{release}-{}", asset.target)
        }
        _ => false,
    }
}

/// Authenticate a signed schema 1 MA Client index. A release may cover a
/// subset of platforms, or none while downloads are disabled. Always look up
/// the exact platform before downloading.
pub fn verify_client(
    policy: &Policy<'_>,
    index_bytes: &[u8],
    signature_bytes: &[u8],
) -> Result<VerifiedClient> {
    let (index, checkpoint) =
        authenticate::<Client>(policy, index_bytes, signature_bytes, Purpose::Client)?;
    let Client {
        release,
        notes,
        enabled,
        assets,
    } = index.content;
    validate_release(&release, &index.channel)?;
    ensure!(
        notes.len() <= 2048
            && notes
                .chars()
                .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t')),
        "Invalid client release notes"
    );
    ensure!(assets.len() <= 4, "Expected at most four client assets");
    for (i, asset) in assets.iter().enumerate() {
        ensure!(
            valid_name(asset, &release),
            "Invalid client platform or asset filename"
        );
        ensure!(
            (1..=MAX_CLIENT_BYTES).contains(&asset.size) && valid_pin(&asset.sha256),
            "Invalid client asset size or digest"
        );
        ensure!(
            assets[..i]
                .iter()
                .all(|earlier| earlier.target != asset.target
                    && !earlier.name.eq_ignore_ascii_case(&asset.name)),
            "Duplicate client asset or platform"
        );
    }
    Ok(VerifiedClient {
        checkpoint,
        key_id: index.key_id,
        expires_at: index.expires_at,
        release,
        notes,
        // Retained package records must still be valid, but cannot authorize
        // a download while this signed release is disabled.
        assets: if enabled {
            assets.into_iter().map(ClientAsset).collect()
        } else {
            Vec::new()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{
        rand::SystemRandom,
        signature::{Ed25519KeyPair, KeyPair},
    };
    use serde_json::{Value, json};

    const MANIFEST: &[u8] = br#"{"schema":1,"files":[]}"#;
    const CATALOG: &[u8] = br#"{"schema":1,"layers":[]}"#;

    fn signer() -> Ed25519KeyPair {
        let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(secret.as_ref()).unwrap()
    }

    fn key<'a>(id: &'a str, pair: &Ed25519KeyPair) -> TrustedKey<'a> {
        TrustedKey {
            id,
            public_key: pair.public_key().as_ref().try_into().unwrap(),
        }
    }

    fn policy<'a>(keys: &'a [TrustedKey<'a>]) -> Policy<'a> {
        Policy {
            keys,
            channel: "stable",
            now: 1000,
            max_lifetime: 60,
            previous: None,
        }
    }

    fn index() -> Value {
        json!({
            "schema": 1, "key_id": "first", "channel": "stable", "version": 2,
            "issued_at": 1000, "expires_at": 1060,
            "manifest_sha256": sha256(MANIFEST), "catalog_sha256": sha256(CATALOG)
        })
    }

    fn signed(
        pair: &Ed25519KeyPair,
        policy: &Policy<'_>,
        index: &Value,
    ) -> Result<VerifiedRelease<'static>> {
        let bytes = serde_json::to_vec(index)?;
        verify(
            policy,
            &bytes,
            pair.sign(&bytes).as_ref(),
            MANIFEST,
            CATALOG,
        )
    }

    #[test]
    fn signature_and_pins_cover_exact_bytes() -> Result<()> {
        let pair = signer();
        let keys = [key("first", &pair)];
        let p = policy(&keys);
        let mut bytes = serde_json::to_vec(&index())?;
        let sig = pair.sign(&bytes);
        let sig = sig.as_ref();
        let release = verify(&p, &bytes, sig, MANIFEST, CATALOG)?;
        assert_eq!(release.key_id(), "first");
        assert_eq!(release.channel(), "stable");
        assert_eq!(release.version(), 2);
        assert_eq!(release.expires_at(), 1060);
        assert_eq!(release.manifest(), MANIFEST);
        assert_eq!(release.catalog(), CATALOG);
        assert!(verify(&p, &bytes, sig, CATALOG, CATALOG).is_err());
        assert!(verify(&p, &bytes, sig, MANIFEST, b"{}").is_err());
        assert!(verify(&p, &bytes, &sig[..63], MANIFEST, CATALOG).is_err());
        assert!(verify(&p, &bytes, &[0; 64], MANIFEST, CATALOG).is_err());
        bytes.push(b'\n');
        assert!(verify(&p, &bytes, sig, MANIFEST, CATALOG).is_err());
        Ok(())
    }

    #[test]
    fn key_rotation_preserves_rollback_protection() -> Result<()> {
        let first = signer();
        let next = signer();
        let keys = [key("first", &first), key("next", &next)];
        let mut p = policy(&keys);
        let release = signed(&first, &p, &index())?;
        let checkpoint = serde_json::from_slice(&serde_json::to_vec(release.checkpoint())?)?;
        p.previous = Some(&checkpoint);
        signed(&first, &p, &index())?;
        assert!(signed(&next, &p, &index()).is_err());
        p.keys = &keys[1..];
        assert!(signed(&first, &p, &index()).is_err());
        let mut rotated = index();
        rotated["key_id"] = "next".into();
        for version in [1, 2] {
            rotated["version"] = version.into();
            assert!(signed(&next, &p, &rotated).is_err());
        }
        rotated["version"] = 3.into();
        signed(&next, &p, &rotated)?;
        let duplicate = [keys[0], key("first", &next)];
        assert!(signed(&first, &policy(&duplicate), &index()).is_err());
        assert!(signed(&first, &policy(&[]), &index()).is_err());
        Ok(())
    }

    #[test]
    fn invalid_signed_fields_and_bounds_are_rejected() {
        let pair = signer();
        let keys = [key("first", &pair)];
        let p = policy(&keys);
        for (field, value) in [
            ("schema", json!(2)),
            ("version", json!(0)),
            ("channel", json!("beta")),
            ("issued_at", json!(1001)),
            ("expires_at", json!(1000)),
            ("expires_at", json!(1061)),
            ("expires_at", json!(0)),
            ("catalog_sha256", json!("invalid")),
            ("unexpected", json!(true)),
        ] {
            let mut changed = index();
            changed[field] = value;
            assert!(signed(&pair, &p, &changed).is_err(), "{field}");
        }
        let mut bytes = serde_json::to_vec(&index()).unwrap();
        let sig = pair.sign(&bytes);
        assert!(verify(&p, &bytes, sig.as_ref(), &[0; 0], CATALOG).is_err());
        let huge = vec![0; MAX_ARTIFACT_BYTES + 1];
        assert!(verify(&p, &bytes, sig.as_ref(), MANIFEST, &huge).is_err());
        bytes.resize(MAX_INDEX_BYTES + 1, b' ');
        assert!(verify(&p, &bytes, pair.sign(&bytes).as_ref(), MANIFEST, CATALOG).is_err());
        let duplicate = index().to_string().replacen('{', "{\"schema\":1,", 1);
        let bytes = duplicate.as_bytes();
        assert!(verify(&p, bytes, pair.sign(bytes).as_ref(), MANIFEST, CATALOG).is_err());
    }

    fn client() -> Value {
        let mut doc = index();
        let object = doc.as_object_mut().unwrap();
        object.remove("manifest_sha256");
        object.remove("catalog_sha256");
        doc["release"] = "0.1.0".into();
        doc["notes"] = "Synthetic client.\nSecond line.".into();
        doc["assets"] = json!([
            {"target":WINDOWS_TARGET, "name":"MA-Client.exe", "size":10, "sha256":sha256(b"client-win")},
            {"target":LINUX_TARGET, "name":"ma-client.AppImage", "size":12, "sha256":sha256(b"client-linux")}
        ]);
        doc
    }

    fn signed_client(
        pair: &Ed25519KeyPair,
        policy: &Policy<'_>,
        doc: &Value,
    ) -> Result<VerifiedClient> {
        let bytes = serde_json::to_vec(doc)?;
        verify_client(policy, &bytes, pair.sign(&bytes).as_ref())
    }

    #[test]
    fn authenticates_precise_client_targets_and_rejects_cross_use() -> Result<()> {
        let pair = signer();
        let keys = [key("first", &pair)];
        let mut p = policy(&keys);
        let verified = signed_client(&pair, &p, &client())?;
        assert_eq!(verified.release(), "0.1.0");
        assert_eq!(verified.notes(), "Synthetic client.\nSecond line.");
        assert_eq!(
            verified.asset(WINDOWS_TARGET).unwrap().name(),
            "MA-Client.exe"
        );
        let linux = verified.asset(LINUX_TARGET).unwrap();
        assert_eq!(linux.sha256(), sha256(b"client-linux"));
        assert_eq!(linux.size(), 12);
        assert!(verified.asset("aarch64-unknown-linux-gnu").is_none());
        assert!(signed_client(&pair, &p, &index()).is_err());
        assert!(signed(&pair, &p, &client()).is_err());
        let mut mixed = client();
        mixed["catalog_sha256"] = sha256(CATALOG).into();
        assert!(signed_client(&pair, &p, &mixed).is_err());
        let mut production_shape = client();
        production_shape["assets"][0]["name"] =
            format!("eq-client-v0.1.0-{WINDOWS_TARGET}.exe").into();
        production_shape["assets"][1]["name"] = format!("eq-client-v0.1.0-{LINUX_TARGET}").into();
        signed_client(&pair, &p, &production_shape)?;
        for target in [MAC_INTEL_TARGET, MAC_ARM_TARGET] {
            production_shape["assets"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "target":target,
                    "name":format!("eq-client-v0.1.0-{target}"),
                    "size":target.len(),
                    "sha256":sha256(target.as_bytes())
                }));
        }
        let platforms = signed_client(&pair, &p, &production_shape)?;
        for target in [MAC_INTEL_TARGET, MAC_ARM_TARGET] {
            assert_eq!(
                platforms.asset(target).unwrap().sha256(),
                sha256(target.as_bytes())
            );
        }
        production_shape["assets"][2]["name"] = format!("eq-client-v0.1.0-{MAC_ARM_TARGET}").into();
        assert!(signed_client(&pair, &p, &production_shape).is_err());
        p.previous = Some(verified.checkpoint());
        signed_client(&pair, &p, &client())?;
        let mut stale = client();
        stale["version"] = 1.into();
        assert!(signed_client(&pair, &p, &stale).is_err());
        let mut data = index();
        data["version"] = 3.into();
        assert!(signed(&pair, &p, &data).is_err());
        Ok(())
    }

    #[test]
    fn requires_valid_tags_and_plain_noninstaller_binaries() -> Result<()> {
        let pair = signer();
        let keys = [key("first", &pair)];
        let mut p = policy(&keys);
        for name in [
            "../client.exe",
            "setup.exe",
            "client-installer.exe",
            "client.zip.exe",
            "bad..file.exe",
            "client.zip",
            "https://example.org/client.exe",
            "NUL.exe",
            "-client.exe",
            "file:stream.exe",
            "app.AppImage",
            "a b.exe",
        ] {
            let mut doc = client();
            doc["assets"][0]["name"] = name.into();
            assert!(signed_client(&pair, &p, &doc).is_err(), "{name}");
        }
        for (field, value) in [
            ("target", json!("unknown")),
            ("target", json!(WINDOWS_TARGET)),
            ("size", json!(MAX_CLIENT_BYTES + 1)),
            ("size", json!(0)),
            ("sha256", json!("F".repeat(64))),
            ("name", json!("client.exe")),
            ("name", json!("client.tar.gz")),
            ("name", json!("a".repeat(129))),
            ("url", json!("https://example.org/")),
        ] {
            let mut doc = client();
            doc["assets"][1][field] = value;
            assert!(signed_client(&pair, &p, &doc).is_err(), "{field}");
        }
        let mut doc = client();
        doc["assets"][1] = doc["assets"][0].clone();
        doc["assets"][1]["name"] = "second.exe".into();
        assert!(signed_client(&pair, &p, &doc).is_err());
        for value in [json!(null), json!({}), json!(false)] {
            doc["assets"] = value;
            assert!(signed_client(&pair, &p, &doc).is_err());
        }
        doc["enabled"] = json!(false);
        doc["assets"] = json!([{"target":"untrusted"}]);
        assert!(signed_client(&pair, &p, &doc).is_err());
        for value in [json!(null), json!(1), json!("false")] {
            let mut doc = client();
            doc["enabled"] = value;
            assert!(signed_client(&pair, &p, &doc).is_err());
        }
        for tag in [
            "v1.0.0",
            "1.0",
            "1.0.0+test",
            "1.0.0-beta.1",
            "1.0.0-../",
            "01.2.3",
        ] {
            assert!(validate_release(tag, "stable").is_err(), "{tag}");
        }
        let mut beta = client();
        beta["channel"] = "beta".into();
        beta["release"] = "1.0.0-beta.1".into();
        beta["assets"][1]["name"] = "ma-client".into();
        p.channel = "beta";
        signed_client(&pair, &p, &beta)?;
        Ok(())
    }
}
