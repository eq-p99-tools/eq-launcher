//! Offline publisher helper. See tools/DATA_RELEASES.md.
use anyhow::{Context, Result, ensure};
use eq_install::{
    manifest,
    repair::torrent::catalog,
    space::existing_directory,
    trust::{self, MAX_ARTIFACT_BYTES, MAX_INDEX_BYTES, Policy, TrustedKey},
};
use ring::digest;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const LIFETIME: u64 = 31 * 86400;
const USAGE: &str = "Expected prepare DIR KEY_ID VERSION ISSUED_AT EXPIRES_AT or verify DIR KEY_ID PUBLIC_KEY_HEX MIN_VERSION";

fn sha256(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut pin = String::with_capacity(64);
    for b in digest::digest(&digest::SHA256, data).as_ref() {
        write!(pin, "{b:02x}").expect("Writing into a String");
    }
    pin
}

fn read(root: &Path, name: &str, limit: usize) -> Result<Vec<u8>> {
    let path = root.join(name);
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("Missing {name}"))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x400 == 0, "Redirected {name}");
    }
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "Invalid {name}"
    );
    let mut bytes = Vec::new();
    File::open(&path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= limit,
        "Invalid {name} size"
    );
    Ok(bytes)
}

fn release(args: &[String], now: u64) -> Result<()> {
    if let [cmd, directory, zip, output] = args
        && cmd == "p99-files"
    {
        let root = existing_directory(Path::new(directory))?;
        let bytes = read(&root, "manifest.json", MAX_ARTIFACT_BYTES)?;
        let pin = manifest::p99_release(&bytes)?.context("Missing P99 ZIP pin")?;
        let files = eq_install::titanium::p99::Package::scan_entries(Path::new(zip), &pin)?;
        let mut doc: serde_json::Value = serde_json::from_slice(&bytes)?;
        let component = format!("p99-v{}", pin.version);
        let layer = doc["components"]
            .as_array_mut()
            .context("Missing components")?
            .iter_mut()
            .find(|c| c["type"] == "server_layer")
            .context("Missing server layer")?;
        ensure!(layer["id"] == component, "Unexpected P99 component");
        layer["ui_files"] = serde_json::json!(
            files
                .iter()
                .filter(|e| e.kind == eq_install::Kind::Skin)
                .map(|e| &e.path)
                .collect::<Vec<_>>()
        );
        let entries = doc["files"].as_array_mut().context("Missing file list")?;
        entries.retain(|e| e["component"] != component);
        entries.extend(
            files
                .iter()
                .map(manifest::v2::File::from)
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?,
        );
        let mut data = serde_json::to_vec(&doc)?;
        data.push(b'\n');
        manifest::release_revision(&data, &[])?;
        File::create_new(output)?.write_all(&data)?;
        println!("Generated {} eligible files for {component}", files.len());
        return Ok(());
    }
    let [command, directory, id, values @ ..] = args else {
        anyhow::bail!(USAGE)
    };
    let verify = command == "verify";
    ensure!(
        (verify && values.len() == 2) || (command == "prepare" && values.len() == 3),
        USAGE
    );
    let root = existing_directory(Path::new(directory))?;
    let manifest = read(&root, "manifest.json", MAX_ARTIFACT_BYTES)?;
    let raw = read(&root, "catalog.json", MAX_ARTIFACT_BYTES)?;
    let pin = sha256(&raw);
    let channel = "stable-v2";
    let parsed = manifest::Parsed::parse(&manifest)?;
    parsed.check_publication()?;
    let catalog = catalog::for_publication(&parsed, &raw)?;
    let revision = manifest::release_revision(&manifest, catalog.available())?;
    let mut names = BTreeSet::from(["catalog.json", "manifest.json"]);
    if verify {
        names.extend(["index.json", "index.sig"]);
    }
    let groups = catalog.group(catalog.available())?;
    for group in &groups {
        let name = group.layer.torrent();
        group
            .layer
            .verify(&read(&root, name, MAX_ARTIFACT_BYTES)?)?;
        names.insert(name);
    }
    // Require exact spelling even on case-insensitive filesystems. An old
    // signature, extra torrent or misplaced private file blocks preparation.
    for item in fs::read_dir(&root)? {
        let item = item?;
        let name = item.file_name();
        let name = name.to_str().context("Unexpected non-UTF-8 filename")?;
        if name == "catalog.json.sha256" {
            ensure!(
                read(&root, name, 128)? == format!("{pin}  catalog.json\n").as_bytes(),
                "Stale catalog sidecar"
            );
        } else {
            ensure!(names.remove(name), "Unexpected release file {name}");
        }
    }
    ensure!(names.is_empty(), "Missing files or incorrect filename case");
    if verify {
        let hex = &values[0];
        ensure!(
            hex.len() == 64 && hex.is_ascii(),
            "Expected 32-byte public key in hex"
        );
        let mut key = TrustedKey {
            id,
            public_key: [0; 32],
        };
        for (i, byte) in key.public_key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?;
        }
        let policy = Policy {
            keys: &[key],
            channel,
            now,
            max_lifetime: LIFETIME,
            previous: None,
        };
        let release = trust::verify(
            &policy,
            &read(&root, "index.json", MAX_INDEX_BYTES)?,
            &read(&root, "index.sig", 64)?,
            &manifest,
            &raw,
        )?;
        let floor: u64 = values[1].parse()?;
        ensure!(
            floor > 0 && release.version() >= floor,
            "Release below required version"
        );
        println!(
            "Verified signed stable index version {}.",
            release.version()
        );
    } else {
        let version: u64 = values[0].parse()?;
        let issued_at: u64 = values[1].parse()?;
        let expires_at: u64 = values[2].parse()?;
        ensure!(
            (1..=64).contains(&id.len())
                && id.starts_with(|c: char| c.is_ascii_alphanumeric())
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
            "Invalid key ID"
        );
        ensure!(
            version > 0
                && expires_at > now
                && expires_at > issued_at
                && expires_at - issued_at <= LIFETIME,
            "Invalid version or lifetime"
        );
        let index = serde_json::json!({
            "schema":1, "channel":channel, "key_id":id, "version":version,
            "issued_at":issued_at, "expires_at":expires_at,
            "manifest_sha256":sha256(&manifest), "catalog_sha256":pin,
        });
        let mut bytes = serde_json::to_vec(&index)?;
        bytes.push(b'\n');
        let mut file = File::create_new(root.join("index.json"))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        println!(
            "Prepared unsigned index.json. Sign these exact {} bytes offline.",
            bytes.len()
        );
    }
    println!(
        "Manifest {revision}, {} layers, catalog SHA-256 {pin}",
        groups.len()
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    release(
        &args,
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )
}

#[cfg(test)]
#[path = "data_release_tests.rs"]
mod tests;
