use super::*;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::atomic::AtomicBool;

fn explicit(
    root: &Path,
    plan: &Plan,
    control: &Control<'_>,
    data: impl Read,
    clock: impl Fn() -> Result<u64>,
) -> Result<PathBuf> {
    apply(Approval::Explicit, root, plan, control, data, clock)
}

#[test]
fn preview_requires_opt_in_and_two_current_signed_offers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let control = Control {
        cancel: &AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let pair = Ed25519KeyPair::from_seed_unchecked(&[67; 32]).unwrap();
    let keys = [TrustedKey {
        id: "test",
        public_key: pair.public_key().as_ref().try_into()?,
    }];
    let target = ma_store::host_target()?;
    let publish = |channel: &str, release: &str, version: u64, enabled: bool| {
        let doc = serde_json::to_vec(&json!({
            "schema":1, "key_id":"test", "channel":channel, "version":version,
            "issued_at":100, "expires_at":if channel == STABLE {200} else {300},
            "release":release, "notes":"Test", "enabled":enabled,
            "assets":[{"target":target, "name":filename(release, target), "size":3,
                       "sha256":digest(b"new")}]
        }))?;
        remember(
            root,
            &control,
            &keys,
            110,
            channel,
            (&doc, pair.sign(&doc).as_ref()),
            None,
        )
    };
    let stable = || cached_at(root, &keys, 110, None)?.context("No stable release");
    let preview = || cached_channel(root, &keys, 110, None, PREVIEW);
    let select = || select_offer(stable()?, previews_enabled(root)?, preview);
    let set = |enabled| {
        preferences::save(
            &root.join("include-prereleases.json"),
            &PreviewPreference { enabled },
        )
    };
    publish(STABLE, "0.2.0", 9, true)?;
    assert!(publish(STABLE, "0.3.0-rc.1", 10, true).is_err());
    assert!(publish(PREVIEW, "0.3.0", 1, true).is_err());
    publish(PREVIEW, "0.3.0-rc.1", 1, true)?;
    assert!(!previews_enabled(root)?);
    assert_eq!(
        select_offer(stable()?, false, || panic!("preview read while disabled"))?
            .index
            .release(),
        "0.2.0"
    );
    set(true)?;
    assert_eq!(
        select_offer(stable()?, true, || anyhow::bail!("no preview"))?
            .index
            .release(),
        "0.2.0"
    );
    let plan = plan_for(root, &control, select()?)?;
    assert_eq!(plan.release(), "0.3.0-rc.1");
    assert_eq!(plan.expires, 200);
    let install = |plan| explicit(root, plan, &control, &b"new"[..], || Ok(120));
    set(false)?;
    assert!(install(&plan).is_err());
    set(true)?;
    publish(PREVIEW, "0.3.0-rc.2", 2, false)?;
    assert!(install(&plan).is_err());
    assert_eq!(select()?.index.release(), "0.2.0");
    assert!(publish(PREVIEW, "0.3.0-rc.1", 1, true).is_err());
    publish(PREVIEW, "0.3.0-rc.2", 3, true)?;
    let plan = plan_for(root, &control, select()?)?;
    publish(STABLE, "0.2.0", 10, false)?;
    assert!(select()?.asset.is_none());
    assert!(install(&plan).is_err());
    publish(STABLE, "0.2.0", 11, true)?;
    install(&plan_for(root, &control, select()?)?)?;
    set(false)?;
    assert!(ma_store::below_version_floor(
        root,
        &select()?.asset.unwrap()
    )?);
    assert_eq!(
        managed_version(root, &control, || select()?
            .asset
            .context("No stable offer"))?,
        Some(("0.3.0-rc.2".into(), Some("0.3.0-rc.2".into())))
    );
    assert_eq!(
        ma_store::current(root, &control)?.unwrap().0.release,
        "0.3.0-rc.2"
    );
    set(true)?;
    publish(STABLE, "0.3.0", 12, true)?;
    assert_eq!(select()?.index.release(), "0.3.0");
    Ok(())
}

#[test]
#[ignore = "Contacts GitHub for signed MA Client metadata only, never downloads or runs a client"]
fn live_ma_client_index() -> Result<()> {
    // Isolate the production check's persisted checkpoint from the user profile.
    const CHILD: &str = "EQ_MA_INDEX_TEST_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        ensure!(crate::config_dir()? == PathBuf::from(root).join("eq-launcher"));
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let available = refresh_availability(&control)?;
        ensure!(cached_availability()? == Some(available));
        ensure!(current(&control)?.is_none());
        if available {
            let plan = check_cached(&control)?;
            ensure!(plan.is_first_install() && !plan.can_auto_update());
            eprintln!(
                "Verified signed MA Client {} ({} bytes).",
                plan.release(),
                plan.size()
            );
        } else {
            ensure!(check_cached(&control).is_err());
            eprintln!("Verified signed MA Client withdrawal for this platform.");
        }
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let status = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "ma_update::tests::live_ma_client_index",
            "--nocapture",
        ])
        .env(CHILD, dir.path())
        .env("LOCALAPPDATA", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .status()?;
    ensure!(
        status.success()
            && dir
                .path()
                .join("eq-launcher/ma-client/stable.json")
                .is_file()
    );
    Ok(())
}

#[test]
fn launch_checks_observe_the_most_recent_attempt_and_clock_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = &dir.path().join("ma-client");
    assert!(begin_check_at(root, true, 100)?);
    assert!(!begin_check_at(root, true, 101)?);
    assert!(begin_check_at(root, false, 103)?);
    assert!(!begin_check_at(root, true, 103 + 86399)?);
    assert!(begin_check_at(root, true, 103 + 86400)?);
    assert!(begin_check_at(root, true, 99)?);
    assert!(!begin_check_at(root, true, 100)?);
    Ok(())
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn version_checks_are_read_only_and_distinguish_offline_from_corruption() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("ma-client");
    let stop = AtomicBool::new(false);
    let control = Control {
        cancel: &stop,
        progress: &|_, _| {},
    };
    let unexpected = || panic!("unexpected metadata request");
    assert!(managed_version(&root, &control, unexpected)?.is_none());
    assert!(!root.exists());
    let installed = Asset {
        target: ma_store::host_target()?.into(),
        release: "1.2.3".into(),
        size: 3,
        sha256: digest(b"old"),
    };
    let exe = ma_store::install(&root, &installed, &b"old"[..], &control)?;
    let newer = Asset {
        release: "1.3.0".into(),
        sha256: digest(b"new"),
        ..installed.clone()
    };
    let pointer = std::fs::read(root.join("current.json"))?;
    assert_eq!(
        managed_version(&root, &control, || anyhow::bail!("offline"))?,
        Some(("1.2.3".into(), None))
    );
    assert_eq!(
        managed_version(&root, &control, || Ok(newer.clone()))?,
        Some(("1.2.3".into(), Some("1.3.0".into())))
    );
    assert_eq!(
        managed_version(&root, &control, || Ok(installed.clone()))?,
        Some(("1.2.3".into(), Some("1.2.3".into())))
    );
    assert!(
        managed_version(&root, &control, || Ok(Asset {
            release: installed.release.clone(),
            ..newer.clone()
        }))
        .is_err()
    );
    assert!(!root.join("stable.json").exists() && !root.join("last-check.json").exists());
    assert_eq!(std::fs::read(root.join("current.json"))?, pointer);
    assert_eq!(std::fs::read(&exe)?, b"old");
    assert!(
        managed_version(&root, &control, || {
            stop.store(true, Ordering::Relaxed);
            anyhow::bail!("cancelled")
        })
        .is_err()
    );
    stop.store(false, Ordering::Relaxed);
    assert!(
        managed_version(&root, &control, || {
            std::fs::write(&exe, b"changed")?;
            Ok(newer)
        })
        .is_err()
    );
    std::fs::write(&exe, b"bad")?;
    assert!(managed_version(&root, &control, unexpected).is_err());
    Ok(())
}

#[test]
fn scan_update_requires_the_reviewed_managed_upgrade() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = &dir.path().join("ma-client");
    let control = Control {
        cancel: &AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let pair = Ed25519KeyPair::from_seed_unchecked(&[43; 32]).unwrap();
    let keys = [TrustedKey {
        id: "test",
        public_key: pair.public_key().as_ref().try_into()?,
    }];
    let target = ma_store::host_target()?;
    let signed = |version: u64, release: &str, bytes: &[u8]| -> Result<Plan> {
        let doc = serde_json::to_vec(&json!({
            "schema":1, "key_id":"test", "channel":"stable", "version":version,
            "issued_at":100, "expires_at":200, "release":release, "notes":"Synthetic",
            "assets":[{"target":target, "name":filename(release, target),
                       "size":bytes.len(), "sha256":digest(bytes)}]
        }))?;
        authenticate(
            root,
            &control,
            &keys,
            101,
            &doc,
            pair.sign(&doc).as_ref(),
            None,
        )
    };
    let cached = || cached_at(root, &keys, 102, None);
    let refresh = || signed(1, "1.10.0", b"new");
    let unexpected = || panic!("unexpected metadata request");
    assert!(reviewed_upgrade("1.9.0", "1.10.0", cached()?, unexpected).is_err());
    refresh()?;
    assert!(reviewed_upgrade("1.9.0", "1.10.0", cached()?, refresh).is_err());
    assert!(ma_store::current(root, &control)?.is_none());

    let installed = Asset {
        target: target.into(),
        release: "1.9.0".into(),
        size: 3,
        sha256: digest(b"old"),
    };
    let old = ma_store::install(root, &installed, &b"old"[..], &control)?;
    for (from, to) in [
        ("1.10.0", "1.10.0"),
        ("2.0.0", "1.10.0"),
        ("1.9.0", "1.11.0"),
    ] {
        assert!(reviewed_upgrade(from, to, cached()?, unexpected).is_err());
    }
    assert!(reviewed_upgrade("1.8.0", "1.10.0", cached()?, refresh).is_err());
    let replaced = || signed(2, "1.10.0", b"bad");
    let newer = || signed(3, "1.11.0", b"new");
    assert!(reviewed_upgrade("1.9.0", "1.10.0", cached()?, replaced).is_err());
    assert!(reviewed_upgrade("1.9.0", "1.10.0", cached()?, newer).is_err());
    assert_eq!(ma_store::current(root, &control)?.unwrap().1, old);
    let plan = reviewed_upgrade("1.9.0", "1.11.0", cached()?, newer)?;
    let new = explicit(root, &plan, &control, &b"new"[..], || Ok(110))?;
    assert_eq!(ma_store::current(root, &control)?.unwrap().1, new);
    assert_eq!(std::fs::read(old)?, b"old");
    assert_eq!(std::fs::read(new)?, b"new");
    assert_eq!(read_mode(root)?, UpdateMode::Manual);
    Ok(())
}

#[test]
fn local_version_requires_known_bytes_even_with_a_convincing_filename() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let control = Control {
        cancel: &AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let target = ma_store::host_target()?;
    let exe = dir.path().join(filename("9.9.9", target));
    let pins = [Pin {
        target,
        release: "0.1.0",
        size: 3,
        digest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    }];
    let offline = || anyhow::bail!("offline");
    let signed = || {
        Ok(Asset {
            target: target.into(),
            release: "0.2.0".into(),
            size: 3,
            sha256: digest(b"new"),
        })
    };
    assert!(local_version(&exe, &control, &pins, || panic!("missing file")).is_err());
    std::fs::write(&exe, b"abc")?;
    assert_eq!(
        local_version(&exe, &control, &pins, offline)?,
        ("0.1.0".into(), None)
    );
    assert_eq!(
        local_version(&exe, &control, &pins, signed)?,
        ("0.1.0".into(), Some("0.2.0".into()))
    );
    std::fs::write(&exe, b"new")?;
    assert_eq!(
        local_version(&exe, &control, &pins, signed)?,
        ("0.2.0".into(), Some("0.2.0".into()))
    );
    assert!(local_version(&exe, &control, &pins, offline).is_err());
    std::fs::write(&exe, b"bad")?;
    assert!(local_version(&exe, &control, &pins, signed).is_err());
    Ok(())
}

#[test]
fn index_and_signature_share_budget_and_keep_independent_bounds() -> Result<()> {
    let stop = AtomicBool::new(false);
    let control = Control {
        cancel: &stop,
        progress: &|_, _| {},
    };
    let doc = [0; 4096];
    let signature = [1; 64];
    let start = std::time::Instant::now();
    let mut pace = Pace::new(Some(64_000))?;
    assert_eq!(
        read_metadata(&doc[..], doc.len(), &mut pace, &control)?,
        doc
    );
    assert_eq!(
        read_metadata(&signature[..], 64, &mut pace, &control)?,
        signature
    );
    assert!(start.elapsed() >= std::time::Duration::from_millis(65));
    assert!(read_metadata(&doc[..], 64, &mut pace, &control).is_err());
    stop.store(true, Ordering::Relaxed);
    assert!(read_metadata(&signature[..], 64, &mut pace, &control).is_err());
    Ok(())
}

#[test]
fn release_names_follow_the_package_target() {
    assert_eq!(
        filename("0.2.0", trust::LINUX_TARGET),
        "eq-client-v0.2.0-x86_64-unknown-linux-gnu.AppImage"
    );
    assert_eq!(
        filename("0.2.0", trust::WINDOWS_TARGET),
        "eq-client-v0.2.0-x86_64-pc-windows-msvc.exe"
    );
}

#[test]
fn signed_first_install_must_respect_the_pinned_release() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("ma-client");
    let control = Control {
        cancel: &AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let pair = Ed25519KeyPair::from_seed_unchecked(&[41; 32]).unwrap();
    let keys = [TrustedKey {
        id: "demo",
        public_key: pair.public_key().as_ref().try_into()?,
    }];
    let pin = Pin {
        target: ma_store::host_target()?,
        release: "0.1.0",
        size: 3,
        digest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    };
    let signed = |release: &str, size: u64, digest: &str| -> Result<Plan> {
        let doc = serde_json::to_vec(&json!({
            "schema":1, "key_id":"demo", "channel":"stable", "version":1,
            "issued_at":100, "expires_at":200, "release":release, "notes":"Synthetic",
            "assets":[{"target":pin.target, "name":filename(release, pin.target),
                       "size":size, "sha256":digest}]
        }))?;
        authenticate(
            &root,
            &control,
            &keys,
            101,
            &doc,
            pair.sign(&doc).as_ref(),
            Some(&pin),
        )
    };
    assert!(signed("0.0.9", 3, pin.digest).is_err());
    assert!(signed(pin.release, 4, pin.digest).is_err());
    assert!(signed(pin.release, 3, &"0".repeat(64)).is_err());
    assert!(!root.exists());
    let plan = signed(pin.release, 3, pin.digest)?;
    assert!(plan.is_first_install() && !plan.can_auto_update());
    assert_eq!(plan.notes(), "Synthetic");
    preferences::save(&root.join("automatic.json"), &Automatic::Legacy(true))?;
    assert!(
        apply(
            Approval::Automatic,
            &root,
            &plan,
            &control,
            &b"abc"[..],
            || Ok(110)
        )
        .is_err()
    );
    // Even exact historical bytes cannot authorize an install if the
    // authenticated checkpoint disappeared after review.
    std::fs::remove_file(root.join("stable.json"))?;
    assert!(explicit(&root, &plan, &control, &b"abc"[..], || Ok(110)).is_err());
    assert!(ma_store::current(&root, &control)?.is_none());
    Ok(())
}

#[test]
fn signed_check_review_install_update_offline_and_rollback() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path().join("ma-client");
    let pair = Ed25519KeyPair::from_seed_unchecked(&[74; 32]).unwrap();
    let keys = [TrustedKey {
        id: "test",
        public_key: pair.public_key().as_ref().try_into()?,
    }];
    let cancelled = AtomicBool::new(false);
    let control = Control {
        cancel: &cancelled,
        progress: &|_, _| {},
    };
    let target = ma_store::host_target()?;
    let check = |version: u64, release: &str, bytes: &[u8], name: &str, valid: bool| {
        let doc = serde_json::to_vec(&json!({"schema":1,"key_id":"test","channel":"stable",
    "version":version,"issued_at":100,"expires_at":200,"release":release,"notes":"Synthetic build",
    "assets":[{"target":target,"name":name,"size":bytes.len(),"sha256":Sha256::digest(bytes).iter().map(|b|format!("{b:02x}")).collect::<String>()}]}))?;
        let mut sig = pair.sign(&doc).as_ref().to_vec();
        if !valid {
            sig[0] ^= 1
        }
        authenticate(&root, &control, &keys, 101, &doc, &sig, None)
    };
    let wrong_cpu = serde_json::to_vec(&json!({
        "schema":1, "key_id":"test", "channel":"stable", "version":1,
        "issued_at":100,"expires_at":200,"release":"0.1.0","notes":"Wrong architecture",
        "assets":[{"target":"aarch64-pc-windows-msvc",
            "name":"eq-client-v0.1.0-aarch64-pc-windows-msvc.exe",
            "size":3, "sha256":"0".repeat(64)}]
    }))?;
    assert!(
        authenticate(
            &root,
            &control,
            &keys,
            101,
            &wrong_cpu,
            pair.sign(&wrong_cpu).as_ref(),
            None,
        )
        .is_err()
    );
    let first = filename("0.1.0", target);
    let second = filename("0.2.0", target);
    let initial = b"old";
    let update = b"new";
    assert!(check(1, "0.1.0", initial, &first, false).is_err());
    assert!(check(1, "0.1.0", initial, &second, true).is_err());
    assert!(!root.exists());
    let plan = check(1, "0.1.0", initial, &first, true)?;
    assert!(!plan.can_auto_update());
    assert!(plan.is_first_install());
    assert_eq!(plan.url(), format!("{REPO}/download/v0.1.0/{first}"));
    assert!(explicit(&root, &plan, &control, &initial[..], || Ok(200)).is_err());
    assert!(explicit(&root, &plan, &control, &initial[..1], || Ok(110)).is_err());
    let old = explicit(&root, &plan, &control, &initial[..], || Ok(110))?;
    assert!(check(1, "0.1.0", initial, &first, true)?.is_current());
    let next = check(2, "0.2.0", update, &second, true)?;
    assert_eq!(next.url(), format!("{REPO}/download/v0.2.0/{second}"));
    assert!(next.can_auto_update());
    assert!(!next.is_first_install());
    assert!(check(1, "0.1.0", initial, &first, true).is_err());
    assert!(explicit(&root, &plan, &control, &initial[..], || Ok(110)).is_err());
    assert!(explicit(&root, &next, &control, &initial[..], || Ok(110)).is_err());
    assert_eq!(ma_store::current(&root, &control)?.unwrap().1, old);
    cancelled.store(true, Ordering::Relaxed);
    assert!(explicit(&root, &next, &control, &update[..], || Ok(110)).is_err());
    cancelled.store(false, Ordering::Relaxed);
    let unattended = || {
        apply(
            Approval::Automatic,
            &root,
            &next,
            &control,
            &update[..],
            || Ok(110),
        )
    };
    assert_eq!(read_mode(&root)?, UpdateMode::Manual);
    assert!(unattended().is_err());
    let preference = root.join("automatic.json");
    preferences::save(&preference, &Automatic::Mode(UpdateMode::Notify))?;
    assert_eq!(read_mode(&root)?, UpdateMode::Notify);
    assert!(unattended().is_err());
    assert_eq!(ma_store::current(&root, &control)?.unwrap().1, old);
    preferences::save(&preference, &Automatic::Legacy(true))?;
    let revoke = Control {
        cancel: &cancelled,
        progress: &|_, _| {
            preferences::save(&preference, &Automatic::Legacy(false)).unwrap();
        },
    };
    assert!(
        apply(
            Approval::Automatic,
            &root,
            &next,
            &revoke,
            &update[..],
            || Ok(110)
        )
        .is_err()
    );
    assert_eq!(read_mode(&root)?, UpdateMode::Manual);
    assert_eq!(ma_store::current(&root, &control)?.unwrap().1, old);
    preferences::save(&preference, &Automatic::Mode(UpdateMode::Automatic))?;
    let new = unattended()?;
    assert_eq!(ma_store::current(&root, &control)?.unwrap().1, new);
    // Even a freshly signed higher index cannot downgrade an installed
    // release or relabel different bytes as the same release.
    assert!(check(3, "0.1.0", initial, &first, true).is_err());
    assert!(check(3, "0.2.0", initial, &second, true).is_err());
    assert_eq!(ma_store::rollback(&root, &control)?, old);
    assert_eq!(ma_store::current(&root, &control)?.unwrap().1, old);
    Ok(())
}

#[test]
fn missing_or_invalid_index_cannot_offer_a_first_download() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("ma-client");
    let control = Control {
        cancel: &AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let error = check_with(&root, &control, || Ok(None)).unwrap_err();
    assert!(error.to_string().contains("No signed MA Client index"));
    assert!(check_with(&root, &control, || anyhow::bail!("offline")).is_err());
    let invalid = SignedIndex {
        doc: b"{}".to_vec(),
        sig: vec![0; 64],
    };
    assert!(check_with(&root, &control, || Ok(Some(invalid))).is_err());
    assert!(!root.exists());
    Ok(())
}

#[test]
fn signed_availability_survives_restart_and_invalidates_earlier_plans() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = &dir.path().join("ma-client");
    let path = root.join("stable.json");
    let control = Control {
        cancel: &AtomicBool::new(false),
        progress: &|_, _| {},
    };
    let pair = Ed25519KeyPair::from_seed_unchecked(&[68; 32]).unwrap();
    let keys = [TrustedKey {
        id: "test",
        public_key: pair.public_key().as_ref().try_into()?,
    }];
    let target = ma_store::host_target()?;
    let other = if target == trust::WINDOWS_TARGET {
        trust::LINUX_TARGET
    } else {
        trust::WINDOWS_TARGET
    };
    let packages = |host: &str| json!([{"target":host, "name":filename("0.2.0", host), "size":3, "sha256":digest(b"new")}]);
    let sign = |version: u64, enabled: Option<bool>, assets: Option<serde_json::Value>| {
        let mut doc = json!({"schema":1, "key_id":"test", "channel":"stable",
            "version":version, "issued_at":100, "expires_at":200,
            "release":"0.2.0", "notes":"Test"});
        if let Some(enabled) = enabled {
            doc["enabled"] = json!(enabled);
        }
        if let Some(assets) = assets {
            doc["assets"] = assets;
        }
        let doc = serde_json::to_vec(&doc).unwrap();
        SignedIndex {
            sig: pair.sign(&doc).as_ref().to_vec(),
            doc,
        }
    };
    let refresh = |response| availability_with(root, &control, &keys, 101, None, response);
    let cached = || cached_at(root, &keys, 101, None)?.context("Missing test cache");
    let plan = || plan_for(root, &control, cached()?);
    assert!(cached_at(root, &keys, 101, None)?.is_none());
    assert!(refresh(None).is_err());
    assert!(refresh(Some(sign(1, None, Some(packages(target)))))?);
    assert!(refresh(None)?);
    let initial = plan()?;
    assert_eq!(initial.release(), "0.2.0");
    // A pre-cache checkpoint enforces its floor but supplies no availability.
    std::fs::write(&path, serde_json::to_vec(&initial.checkpoint)?)?;
    assert!(cached_at(root, &keys, 101, None)?.is_none());
    assert!(refresh(Some(sign(1, Some(false), None))).is_err());
    assert!(refresh(Some(sign(1, None, Some(packages(target)))))?);
    let mut invalid = sign(2, Some(false), Some(packages(target)));
    invalid.sig[0] ^= 1;
    assert!(refresh(Some(invalid)).is_err());
    assert!(refresh(None)?);

    // A direct check must commit the withdrawal even though it cannot return a plan.
    let off = sign(2, Some(false), Some(packages(target)));
    assert!(authenticate(root, &control, &keys, 101, &off.doc, &off.sig, None).is_err());
    assert!(!refresh(None)?);
    assert!(plan().is_err());
    assert!(explicit(root, &initial, &control, &b"new"[..], || Ok(110)).is_err());
    assert!(ma_store::current(root, &control)?.is_none());
    assert!(refresh(Some(sign(1, None, Some(packages(target))))).is_err());
    assert!(refresh(Some(sign(2, Some(true), Some(packages(target))))).is_err());
    for withdrawn in [
        sign(3, None, None),
        sign(4, None, Some(json!([]))),
        sign(5, Some(true), Some(packages(other))),
    ] {
        assert!(!refresh(Some(withdrawn))?);
        assert!(!refresh(None)?);
        assert!(plan().is_err());
    }
    assert!(refresh(Some(sign(6, Some(true), Some(packages(target)))))?);
    let restored = plan()?;
    assert_eq!(restored.release(), initial.release());
    assert!(explicit(root, &initial, &control, &b"new"[..], || Ok(110)).is_err());
    explicit(root, &restored, &control, &b"new"[..], || Ok(110))?;
    assert!(!refresh(Some(sign(7, None, None)))?);
    assert_eq!(
        managed_version(root, &control, || cached()?.asset.context("Unavailable"))?,
        Some(("0.2.0".into(), None))
    );
    assert!(!root.join("last-check.json").exists());
    assert!(cached_at(root, &keys, 200, None).is_err());
    assert!(cached_at(root, &[], 101, None).is_err());
    let mut record = preferences::load::<SavedIndex>(&path)?.unwrap();
    if let SavedIndex::Signed { sig, .. } = &mut record {
        sig[0] ^= 1;
    }
    preferences::save(&path, &record)?;
    assert!(refresh(None).is_err());
    assert!(refresh(Some(sign(6, Some(true), Some(packages(target))))).is_err());
    Ok(())
}
