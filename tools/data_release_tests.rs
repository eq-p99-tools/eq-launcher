use super::*;
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::json;
use std::fmt::Write;

fn fixture() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let file = json!({"path":"example.s3d","component":"core","size":4,"sha256":sha256(b"demo")});
    let manifest = json!({"schema":2,"revision":"sample","generation":"titanium",
        "profiles":[{"id":"classic","server":"eqemu","executable":"native","components":["core"]}],
        "components":[{"id":"core","type":"content"}],"files":[file]});
    // Opaque metadata bytes for the pin check. The engine's check_catalog
    // example separately validates peer visibility and bencoded contents.
    let metadata = b"synthetic";
    let catalog = json!({"schema":2,"layers":[{"id":"base","version":"1","torrent":"base.torrent",
        "sha256":sha256(metadata),"infohash":"0".repeat(40),"files":[file]}]});
    fs::write(root.join("base.torrent"), metadata)?;
    fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    fs::write(root.join("catalog.json"), serde_json::to_vec(&catalog)?)?;
    Ok(dir)
}

fn call(root: &Path, command: &str, args: &[&str]) -> Result<()> {
    let mut values = vec![
        command.to_owned(),
        root.to_str().unwrap().to_owned(),
        "fixture".into(),
    ];
    values.extend(args.iter().map(|s| s.to_string()));
    release(&values, 1000)
}

fn prepare(root: &Path) -> Result<()> {
    call(root, "prepare", &["2", "900", "1100"])
}

#[test]
fn exact_signed_bytes_and_independent_public_key_are_required() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    let pin = sha256(&fs::read(root.join("catalog.json"))?);
    fs::write(
        root.join("catalog.json.sha256"),
        format!("{pin}  catalog.json\n"),
    )?;
    prepare(root)?;
    let index = fs::read(root.join("index.json"))?;
    assert!(index.ends_with(b"\n"));
    assert!(prepare(root).is_err());
    assert_eq!(index, fs::read(root.join("index.json"))?);
    let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(secret.as_ref()).unwrap();
    let mut key = String::new();
    for b in pair.public_key().as_ref() {
        write!(key, "{b:02x}")?;
    }
    let verify = || call(root, "verify", &[&key, "2"]);
    assert!(verify().is_err());
    fs::write(root.join("index.sig"), pair.sign(&index).as_ref())?;
    verify()?;
    assert!(call(root, "verify", &[&key, "3"]).is_err());
    assert!(call(root, "verify", &[&"00".repeat(32), "2"]).is_err());
    for name in [
        "index.json",
        "index.sig",
        "manifest.json",
        "catalog.json",
        "base.torrent",
    ] {
        let path = root.join(name);
        let old = fs::read(&path)?;
        fs::write(&path, [old.as_slice(), b" "].concat())?;
        assert!(verify().is_err(), "{name}");
        fs::write(&path, old)?;
    }
    verify()
}

#[test]
fn preparation_rejects_stale_incomplete_or_unreviewed_files() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    for name in [
        "index.sig",
        "extra.torrent",
        "catalog.json.sha256",
        "other.txt",
    ] {
        let path = root.join(name);
        fs::write(&path, b"extra")?;
        assert!(prepare(root).is_err());
        fs::remove_file(path)?;
    }
    fs::write(root.join("base.torrent"), b"modified")?;
    assert!(prepare(root).is_err());
    fs::remove_file(root.join("base.torrent"))?;
    assert!(prepare(root).is_err());
    assert!(!root.join("index.json").exists());
    Ok(())
}

#[test]
fn invalid_lifetime_and_mismatched_membership_do_not_produce_indexes() -> Result<()> {
    let dir = fixture()?;
    let root = dir.path();
    for fields in [
        ["0", "900", "1100"],
        ["1", "900", "1000"],
        ["1", "1000", "3000000"],
    ] {
        assert!(call(root, "prepare", &fields).is_err());
    }
    let path = root.join("manifest.json");
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    doc["files"][0]["size"] = 55.into();
    fs::write(path, serde_json::to_vec(&doc)?)?;
    assert!(prepare(root).is_err());
    assert!(!root.join("index.json").exists());
    Ok(())
}
