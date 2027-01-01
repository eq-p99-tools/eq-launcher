//! Disposable local repositories. No production keys or network requests.
use super::*;
use crate::trust::sha256;
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;

fn control() -> Control<'static> {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &CANCEL,
        progress: &|_, _| {},
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    signer: Ed25519KeyPair,
    key: TrustedKey<'static>,
}

impl Fixture {
    fn new(id: &'static str) -> Result<Self> {
        let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let signer = Ed25519KeyPair::from_pkcs8(private.as_ref()).unwrap();
        let key = TrustedKey {
            id,
            public_key: signer.public_key().as_ref().try_into()?,
        };
        let dir = tempfile::tempdir()?;
        fs::create_dir(dir.path().join("remote"))?;
        Ok(Self { dir, signer, key })
    }
    fn repo(&self) -> Repository<'_> {
        Repository {
            channel: "stable",
            directory: self.dir.path().join("cache"),
            source: Source::Local(self.dir.path().join("remote")),
            bootstrap: None,
            keys: std::slice::from_ref(&self.key),
            minimum: 1,
            now: || Ok(1000),
        }
    }

    fn write(
        &self,
        version: u64,
        modify: impl FnOnce(&mut Value, &mut Value, &mut Value),
    ) -> Result<()> {
        let file = json!({"path":"example.s3d","component":"base","kind":"required","size":4,"sha256":sha256(b"demo")});
        let mut manifest = json!({"schema":1,"revision":format!("test-{version}"),"generation":"titanium",
            "profiles":[{"id":"classic","server":"eqemu","executable":"native","components":["base"]}],
            "components":[{"id":"base"}],"files":[file]});
        let mut catalog = json!({"schema":1,"layers":[{
            "id":"base","version":"r1","torrent":"base.torrent","sha256":sha256(b"mock"),
            "infohash":"a".repeat(40),"files":[file]}]});
        let mut index = json!({"schema":1,"version":version,"key_id":self.key.id,
            "channel":"stable","issued_at":900,"expires_at":1100});
        modify(&mut index, &mut manifest, &mut catalog);
        // Include noncanonical formatting: cache reuse must preserve exact bytes.
        let manifest = format!("{}\r\n", serde_json::to_string_pretty(&manifest)?);
        let catalog = serde_json::to_vec(&catalog)?;
        index["manifest_sha256"] = sha256(manifest.as_bytes()).into();
        index["catalog_sha256"] = sha256(&catalog).into();
        let index = serde_json::to_vec(&index)?;
        let root = self.dir.path().join("remote");
        fs::write(root.join("index.json"), &index)?;
        fs::write(root.join("index.sig"), self.signer.sign(&index).as_ref())?;
        fs::write(root.join("manifest.json"), manifest)?;
        fs::write(root.join("catalog.json"), catalog)?;
        Ok(())
    }

    fn publish(&self, version: u64) -> Result<()> {
        self.write(version, |_, _, _| {})
    }
}

fn refresh(repo: &Repository<'_>) -> Result<Release> {
    repo.refresh(&control(), || Ok(Settings::default()))
}

#[test]
fn signed_https_overlay_members_cannot_be_substituted_or_turned_into_torrents() -> Result<()> {
    use crate::repair::torrent::{catalog, signed_overlay_paths};
    let f = Fixture::new("overlay")?;
    let repo = f.repo();
    let path = "graphics/packs/detail/example.s3d/face.bmp";
    f.write(1, |_, m, _| {
        m["profiles"][0]["optional"] = json!(["detail"]);
        m["components"].as_array_mut().unwrap().push(json!({
            "id":"detail", "graphics":true, "overlay":true,
            "publisher":{"page":"https://www.project1999.com/forums/", "archives":[{
                "url":"https://www.eqinterface.com/example.zip", "size":123,
                "sha256":sha256(b"zip"), "strip_prefix":"",
                "destination":"graphics/packs/detail/example.s3d"
            }]}
        }));
        m["files"].as_array_mut().unwrap().push(json!({
            "path":path, "component":"detail", "kind":"skin", "size":3, "sha256":sha256(b"abc")
        }));
    })?;
    let release = refresh(&repo)?;
    repo.recheck(&release, &control())?;
    let mut members = crate::manifest::overlay_files(release.manifest())?;
    assert_eq!(members.len(), 1);
    assert!(signed_overlay_paths(&release, &members)?.contains(path));
    assert!(catalog::parse(release.catalog())?.group(&members).is_err());
    members[0].sha256 = sha256(b"bad");
    assert!(signed_overlay_paths(&release, &members)?.is_empty());
    members[0].sha256 = sha256(b"abc");
    members[0].path = "example.s3d".into();
    assert!(signed_overlay_paths(&release, &members)?.is_empty());
    Ok(())
}

#[test]
fn manifest_cannot_override_a_torrent_tracker() -> Result<()> {
    let f = Fixture::new("tracker")?;
    let repo = f.repo();
    f.write(1, |_, m, _| {
        m["tracker"] = json!("https://alternate.example.org/announce")
    })?;
    assert!(repo.update(Settings::default(), &control()).is_err());
    assert!(!repo.path().exists());
    f.publish(2)?;
    assert_eq!(refresh(&repo)?.version(), 2);
    Ok(())
}

#[test]
fn stable_v1_uses_an_independent_cache_and_rejects_pre_v1_releases() -> Result<()> {
    let configured = production()?;
    assert!(matches!(configured.source, Source::Https(ref url) if url.ends_with("/stable/v2")));
    let config = crate::config_dir()?;
    let relative = configured.directory.strip_prefix(config)?;
    assert_eq!(relative, Path::new("data-releases/stable/v2"));

    let f = Fixture::new("v1")?;
    let mut legacy = f.repo();
    legacy.directory = f.dir.path().join("data-releases");
    f.publish(9)?;
    refresh(&legacy)?;
    let before = fs::read(legacy.path())?;
    let mut repo = f.repo();
    repo.directory = f.dir.path().join(relative);
    repo.minimum = configured.minimum;
    assert!(repo.offline(&control()).is_err());
    assert!(refresh(&repo).is_err());
    assert!(!repo.path().exists());
    f.publish(10)?;
    assert_eq!(refresh(&repo)?.version(), 10);
    assert_eq!(repo.offline(&control())?.version(), 10);
    assert_eq!(fs::read(legacy.path())?, before);
    Ok(())
}

#[test]
fn build_snapshot_is_optional_and_contains_only_signed_metadata() {
    assert_eq!(BOOTSTRAP.is_some(), cfg!(eq_data_bootstrap));
    let Some(source) = BOOTSTRAP else {
        return;
    };
    let Source::Bundled(files) = source else {
        panic!("Expected an embedded first-use snapshot");
    };
    assert_eq!(
        files.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        ["index.json", "index.sig", "manifest.json", "catalog.json"]
    );
    assert_eq!(files[1].1.len(), 64);
}

#[test]
fn first_refresh_can_cache_a_signed_snapshot_without_changing_torrent_source() -> Result<()> {
    let f = Fixture::new("snapshot")?;
    f.publish(2)?;
    let mut repo = f.repo();
    let remote = f.dir.path().join("remote");
    let snapshot = f.dir.path().join("snapshot");
    fs::rename(&remote, &snapshot)?;
    repo.bootstrap = Some(Source::Local(snapshot));
    let first = refresh(&repo)?;
    assert!(first.is_cached());
    assert!(first.warning().unwrap().contains("included"));
    assert!(matches!(first.source(), Source::Local(path) if path == &remote));
    repo.recheck(&first, &control())?;
    assert_eq!(repo.offline(&control())?.version(), 2);

    fs::create_dir(&remote)?;
    f.publish(3)?;
    let updated = refresh(&repo)?;
    assert!(!updated.is_cached());
    assert!(repo.recheck(&first, &control()).is_err());
    fs::remove_file(remote.join("index.json"))?;
    assert_eq!(refresh(&repo)?.version(), 3);
    repo.recheck(&updated, &control())?;

    // Even an unusable existing cache cannot be reset by the fallback.
    let mut raw: Value = serde_json::from_slice(&fs::read(repo.path())?)?;
    raw["manifest"] = "{}".into();
    let damaged = serde_json::to_vec(&raw)?;
    fs::write(repo.path(), &damaged)?;
    assert!(refresh(&repo).is_err());
    assert_eq!(fs::read(repo.path())?, damaged);
    Ok(())
}

#[test]
fn snapshot_enforces_the_same_version_time_and_signature_policy() -> Result<()> {
    let f = Fixture::new("snapshot")?;
    f.publish(2)?;
    let mut repo = f.repo();
    let snapshot = f.dir.path().join("snapshot");
    fs::rename(f.dir.path().join("remote"), &snapshot)?;
    repo.bootstrap = Some(Source::Local(snapshot.clone()));
    repo.minimum = 3;
    assert!(refresh(&repo).is_err());
    assert!(!repo.path().exists());
    repo.minimum = 2;
    repo.now = || Ok(1100);
    assert!(refresh(&repo).is_err());
    assert!(!repo.path().exists());
    repo.now = || Ok(1000);
    fs::write(snapshot.join("index.sig"), [0; 64])?;
    assert!(refresh(&repo).is_err());
    assert!(!repo.path().exists());
    Ok(())
}

#[test]
fn historical_catalog_identifies_old_maps_but_cannot_supply_downloads() -> Result<()> {
    let f = Fixture::new("test")?;
    let repo = f.repo();
    f.write(1, |_, m, c| {
        let mut file = m["files"][0].clone();
        file["path"] = "maps/example.txt".into();
        file["kind"] = "map".into();
        m["files"].as_array_mut().unwrap().push(file.clone());
        c["layers"][0]["files"].as_array_mut().unwrap().push(file);
    })?;
    let old = refresh(&repo)?;
    f.publish(2)?;
    let new = refresh(&repo)?;
    assert_eq!(repo.previous_packs(&new)?[0].path, "maps/example.txt");
    assert!(repo.recheck(&old, &control()).is_err());
    f.publish(3)?;
    let renewal = refresh(&repo)?;
    assert_eq!(repo.previous_packs(&renewal)?.len(), 1);
    let path = repo.directory.join("previous.json");
    let mut record = preferences::load::<Record>(&path)?.unwrap();
    record.signature[0] ^= 1;
    preferences::save(&path, &record)?;
    assert!(repo.previous_packs(&renewal).is_err());
    Ok(())
}

fn publish_map(f: &Fixture, version: u64, content: u8) -> Result<Release> {
    f.write(version, |_, m, c| {
        let file = json!({"path":"maps/example.txt","kind":"map","component":"base",
            "size":1,"sha256":sha256(&[content])});
        m["files"].as_array_mut().unwrap().push(file.clone());
        c["layers"][0]["files"].as_array_mut().unwrap().push(file);
    })?;
    refresh(&f.repo())
}

#[test]
fn skipped_pack_release_preserves_older_evidence_and_isolates_bad_signatures() -> Result<()> {
    let f = Fixture::new("test")?;
    let mut repo = f.repo();
    let a = publish_map(&f, 1, b'A')?;
    let b = publish_map(&f, 2, b'B')?;
    let c = publish_map(&f, 3, b'C')?;
    assert!(repo.recheck(&a, &control()).is_err());
    assert!(repo.recheck(&b, &control()).is_err());
    let history = repo.previous_packs(&c)?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].sha256, sha256(b"A"));
    assert_eq!(history[1].sha256, sha256(b"B"));
    repo.minimum = 2;
    assert_eq!(repo.previous_packs(&c)?, history[1..]);
    repo.minimum = 1;
    let path = repo.directory.join(HISTORY[1]);
    let mut old = preferences::load::<Record>(&path)?.unwrap();
    old.signature[0] ^= 1;
    preferences::save(&path, &old)?;
    assert_eq!(repo.previous_packs(&c)?, history[..1]);
    repo.recheck(&c, &control())?;
    Ok(())
}

#[test]
fn pack_history_bounds_distinct_catalogs_and_ignores_renewals() -> Result<()> {
    let f = Fixture::new("test")?;
    let repo = f.repo();
    for (i, content) in b"ABACDEFGG".iter().enumerate() {
        let current = publish_map(&f, (i + 1) as u64, *content)?;
        let files = repo.previous_packs(&current)?;
        assert!(files.len() <= 4);
        assert!(files.iter().all(|e| e.sha256 != sha256(&[*content])));
        let unique: HashSet<_> = files.iter().map(|e| e.sha256.as_str()).collect();
        assert_eq!(files.len(), unique.len());
        if i >= 7 {
            assert_eq!(files.len(), 4);
            for c in b"CDEF" {
                assert!(unique.contains(sha256(&[*c]).as_str()));
            }
        }
    }
    assert!(repo.directory.read_dir()?.all(|row| {
        let name = row.unwrap().file_name();
        let name = name.to_str().unwrap();
        matches!(name, "stable.json" | "stable.lock") || HISTORY.contains(&name)
    }));
    Ok(())
}

#[test]
fn same_signed_index_reuses_only_verified_payloads() -> Result<()> {
    let f = Fixture::new("signer")?;
    let repo = f.repo();
    f.publish(4)?;
    let first = refresh(&repo)?;
    fs::remove_file(f.dir.path().join("remote/manifest.json"))?;
    fs::remove_file(f.dir.path().join("remote/catalog.json"))?;
    assert!(!refresh(&repo)?.is_cached());
    let mut raw: Value = serde_json::from_slice(&fs::read(repo.path())?)?;
    raw["catalog"] = "{}".into();
    fs::write(repo.path(), serde_json::to_vec(&raw)?)?;
    assert!(refresh(&repo).is_err());
    f.publish(4)?;
    assert!(!refresh(&repo)?.is_cached());
    repo.recheck(&first, &control())
}

#[test]
fn changed_signed_index_reuses_each_unchanged_document_independently() -> Result<()> {
    let f = Fixture::new("signer")?;
    let repo = f.repo();
    let remote = f.dir.path().join("remote");
    f.publish(1)?;
    let first = refresh(&repo)?;

    f.publish(2)?;
    fs::remove_file(remote.join("catalog.json"))?;
    let second = repo.update(Settings::default(), &control())?;
    assert_eq!(second.version(), 2);
    assert_ne!(second.manifest(), first.manifest());
    assert_eq!(second.catalog(), first.catalog());

    for version in 3..=4 {
        f.write(version, |_, manifest, catalog| {
            manifest["revision"] = json!("test-2");
            catalog["layers"][0]["version"] = json!("r2");
        })?;
        fs::remove_file(remote.join("manifest.json"))?;
        if version == 4 {
            // Only the index changed. Reuse both exact byte strings.
            fs::remove_file(remote.join("catalog.json"))?;
        }
        let next = repo.update(Settings::default(), &control())?;
        assert_eq!(next.version(), version);
        assert_eq!(next.manifest(), second.manifest());
        assert_ne!(next.catalog(), second.catalog());
    }
    // A matching pair of pins cannot authorize an invalid signature.
    fs::write(remote.join("index.sig"), [0; 64])?;
    assert!(repo.update(Settings::default(), &control()).is_err());
    assert_eq!(repo.offline(&control())?.version(), 4);
    Ok(())
}

#[test]
fn fresh_offline_and_superseded_scans_are_distinct() -> Result<()> {
    let f = Fixture::new("old")?;
    let repo = f.repo();
    assert!(
        repo.offline(&control())
            .unwrap_err()
            .to_string()
            .contains("first scan")
    );
    assert!(refresh(&repo).unwrap_err().to_string().contains("retry"));
    assert!(!repo.directory.exists());
    f.publish(1)?;
    let first = refresh(&repo)?;
    assert!(!first.is_cached());
    assert_eq!(first.revision(), "test-1");
    assert_eq!(first.catalog_sha256(), sha256(first.catalog()));
    let selected = manifest::resolve(first.manifest(), "classic", &[])?;
    let offline = repo.offline(&control())?;
    assert!(offline.is_cached() && offline.warning().unwrap().contains("Offline"));
    assert_eq!(first.manifest(), offline.manifest());
    assert!(first.manifest().ends_with(b"\r\n"));
    repo.recheck(&first, &control())?;
    f.publish(2)?;
    let next = refresh(&repo)?;
    assert_eq!(next.version(), 2);
    assert_eq!(selected.revision, "test-1");
    assert!(repo.recheck(&first, &control()).is_err());
    repo.recheck(&next, &control())?;
    fs::remove_file(f.dir.path().join("remote/index.json"))?;
    assert!(refresh(&repo)?.is_cached());
    Ok(())
}

#[test]
fn bad_updates_leave_the_verified_record_unchanged() -> Result<()> {
    let f = Fixture::new("signer")?;
    let repo = f.repo();
    f.publish(3)?;
    let current = refresh(&repo)?;
    let saved = fs::read(repo.path())?;
    let rejected = || -> Result<()> {
        assert!(repo.update(Settings::default(), &control()).is_err());
        let fallback = refresh(&repo)?;
        assert!(fallback.is_cached());
        assert!(fallback.warning().unwrap().contains("failed"));
        assert_eq!(fallback.manifest(), current.manifest());
        assert_eq!(fs::read(repo.path())?, saved);
        repo.recheck(&current, &control())
    };
    for (name, bytes) in [
        ("index.sig", vec![0; 64]),
        ("index.json", b"{".to_vec()),
        ("manifest.json", b"{}".to_vec()),
        ("catalog.json", b"{}".to_vec()),
        ("index.json", vec![0; MAX_INDEX_BYTES + 1]),
    ] {
        // Change both pins so corruption in either remote payload is read.
        f.write(4, |_, _, catalog| {
            catalog["layers"][0]["version"] = json!("r2");
        })?;
        fs::write(f.dir.path().join("remote").join(name), bytes)?;
        rejected()?;
    }
    f.publish(2)?;
    rejected()?;
    f.write(3, |i, _, _| i["expires_at"] = 1200.into())?;
    rejected()?;
    for field in ["schema", "expires_at", "issued_at"] {
        f.write(4, |i, _, _| {
            i[field] = if field == "issued_at" {
                1001.into()
            } else {
                2.into()
            }
        })?;
        rejected()?;
    }
    f.write(4, |_, m, _| m["schema"] = 2.into())?;
    rejected()?;
    f.write(4, |_, m, _| m["profiles"][0]["server"] = "takp".into())?;
    rejected()?;
    f.write(4, |_, _, c| c["schema"] = 0.into())?;
    rejected()?;
    f.write(4, |_, _, c| {
        c["layers"][0]["files"][0]["sha256"] = sha256(b"evil").into()
    })?;
    rejected()?;
    f.write(4, |_, m, c| {
        m["files"][0]["path"] = "launcher.exe".into();
        c["layers"][0]["files"][0]["path"] = "launcher.exe".into();
    })?;
    rejected()?;
    Ok(())
}

#[test]
fn retired_keys_and_version_floor_do_not_reset_rollback_protection() -> Result<()> {
    let old = Fixture::new("old")?;
    let next = Fixture::new("next")?;
    old.publish(4)?;
    let first = refresh(&old.repo())?;
    let mut rotated = next.repo();
    rotated.directory = old.repo().directory;
    assert!(rotated.offline(&control()).is_err());
    assert!(rotated.recheck(&first, &control()).is_err());
    next.publish(3)?;
    assert!(refresh(&rotated).is_err());
    let overlap = [old.key, next.key];
    rotated.keys = &overlap;
    assert!(rotated.offline(&control())?.is_cached());
    next.publish(5)?;
    let fresh = refresh(&rotated)?;
    assert_eq!(fresh.version(), 5);
    rotated.keys = std::slice::from_ref(&next.key);
    rotated.recheck(&fresh, &control())?;
    rotated.minimum = 6;
    assert!(refresh(&rotated).is_err());
    assert!(rotated.recheck(&fresh, &control()).is_err());
    next.publish(6)?;
    assert_eq!(refresh(&rotated)?.version(), 6);
    rotated.now = || Ok(1100);
    assert!(rotated.offline(&control()).is_err());
    assert!(refresh(&rotated).is_err());
    Ok(())
}

#[test]
fn cancellation_space_loss_and_concurrent_writer_preserve_checkpoint() -> Result<()> {
    let f = Fixture::new("first")?;
    let repo = f.repo();
    f.publish(1)?;
    refresh(&repo)?;
    let saved = fs::read(repo.path())?;
    f.publish(2)?;
    let stop = AtomicBool::new(false);
    let c = Control {
        cancel: &stop,
        progress: &|done, _| {
            if done == 4 {
                stop.store(true, Ordering::Relaxed)
            }
        },
    };
    assert!(repo.refresh(&c, || Ok(Settings::default())).is_err());
    assert!(stop.load(Ordering::Relaxed));
    let blocked = space::with_available(&[u64::MAX, 0], || refresh(&repo))?;
    assert!(blocked.is_cached());
    assert!(blocked.warning().unwrap().contains("shortfall"));
    let _lock = writer_lock(&repo.directory)?;
    assert!(refresh(&repo)?.is_cached());
    assert_eq!(fs::read(repo.path())?, saved);
    Ok(())
}

#[test]
fn a_broken_or_linked_cache_is_never_accepted_as_first_use() -> Result<()> {
    let f = Fixture::new("signer")?;
    let repo = f.repo();
    f.publish(7)?;
    refresh(&repo)?;
    let alias = f.dir.path().join("alias");
    fs::hard_link(repo.path(), &alias)?;
    assert!(refresh(&repo).is_err());
    fs::remove_file(alias)?;
    let mut raw: Value = serde_json::from_slice(&fs::read(repo.path())?)?;
    raw["signature"][0] = ((raw["signature"][0].as_u64().unwrap() + 1) % 256).into();
    fs::write(repo.path(), serde_json::to_vec(&raw)?)?;
    assert!(repo.offline(&control()).is_err());
    f.publish(6)?;
    assert!(refresh(&repo).is_err());
    raw["checkpoint"]["version"] = 1.into();
    fs::write(repo.path(), serde_json::to_vec(&raw)?)?;
    assert!(refresh(&repo).is_err());
    Ok(())
}

#[test]
fn v1_cache_and_history_are_evidence_only() -> Result<()> {
    let f = Fixture::new("data")?;
    let mut old = f.repo();
    old.directory = f.dir.path().join("v1");
    for version in [16, 17] {
        f.write(version,|_,m,c|{
        let map=json!({"path":"maps/example.txt","kind":"map","component":"base","size":1,"sha256":sha256(&[version as u8])});
        m["files"].as_array_mut().unwrap().push(map.clone());
        c["layers"][0]["files"].as_array_mut().unwrap().push(map);
    })?;
        refresh(&old)?;
    }
    let mut new = f.repo();
    new.directory = f.dir.path().join("v2");
    new.channel = CHANNEL;
    assert!(refresh(&new).is_err());
    assert!(new.offline(&control()).is_err());
    f.write(10, |idx, m, c| {
        idx["channel"] = CHANNEL.into();
        m["schema"] = 2.into();
        m["components"][0]["type"] = "content".into();
        c["schema"] = 2.into();
        c["layers"][0]["files"][0]
            .as_object_mut()
            .unwrap()
            .remove("kind");
        m["files"][0].as_object_mut().unwrap().remove("kind");
    })?;
    let current = refresh(&new)?;
    let evidence = new.previous_packs(&current)?;
    for version in [16, 17] {
        assert!(evidence.iter().any(|f| f.sha256 == sha256(&[version])));
    }
    assert!(
        catalog::parse(current.catalog())?
            .available()
            .iter()
            .all(|e| e.kind != crate::Kind::Map)
    );
    Ok(())
}

#[test]
fn identical_v2_history_uses_the_signed_catalog_digest() -> Result<()> {
    let f = Fixture::new("data")?;
    let mut repo = f.repo();
    repo.channel = CHANNEL;
    let publish = |version| -> Result<Release> {
        f.write(version, |idx, m, c| {
            idx["channel"] = CHANNEL.into();
            m["schema"] = 2.into();
            m["components"][0]["type"] = "content".into();
            c["schema"] = 2.into();
            m["files"][0].as_object_mut().unwrap().remove("kind");
            m["files"].as_array_mut().unwrap().push(json!({
                "path":"maps/example.txt", "component":"stock", "size":1, "sha256":sha256(b"x")
            }));
            m["components"].as_array_mut().unwrap().push(json!({
                "id":"stock", "type":"map_pack", "stock":true
            }));
            m["profiles"][0]["components"] = json!(["base", "stock"]);
            c["layers"][0]["files"] = m["files"].clone();
        })?;
        refresh(&repo)
    };
    let old = publish(10)?;
    let current = publish(11)?;
    preferences::save(&repo.directory.join(HISTORY[0]), old.record.as_ref())?;
    assert_ne!(
        current.catalog_sha256(),
        sha256(current.record.catalog.as_bytes())
    );
    assert!(repo.previous_packs(&current)?.is_empty());
    Ok(())
}
