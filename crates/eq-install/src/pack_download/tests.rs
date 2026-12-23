use super::*;
use crate::Kind;
use std::{fs, io::Cursor, sync::atomic::AtomicBool};
use zip::{ZipWriter, write::SimpleFileOptions};

const DATA: &[u8] = b"ui content";

const DRIVE: &str = "https://drive.usercontent.google.com/download?id=123456789012345678901234567890123&export=download&confirm=t";

fn graphics() -> Entry {
    Entry {
        path: "graphics/packs/classic/demo.S3D".into(),
        component: "classic".into(),
        ..target()
    }
}

fn graphics_local(root: &Path, data: &[u8], control: &Control<'_>) -> Result<()> {
    run_file(
        DRIVE,
        &graphics(),
        root,
        Settings::default(),
        control,
        || Ok(data),
    )
}

#[test]
fn direct_cursor_checks_pinned_bytes_before_install() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let url = "https://cursors.example.org/files/Normal%20Select.cur";
    let arrow = Entry {
        path: "cursors/classic/arrow.cur".into(),
        ..graphics()
    };
    let stage = |bytes: &'static [u8]| {
        run_file(url, &arrow, &root, Settings::default(), &control(), || {
            Ok(bytes)
        })
    };
    assert!(stage(b"bad bytes!").is_err());
    assert!(!root.join(&arrow.path).exists());
    stage(DATA)?;
    assert_eq!(fs::read(root.join(&arrow.path))?, DATA);
    Ok(())
}

#[test]
fn direct_graphics_stages_the_single_signed_member_and_refuses_changes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let dest = root.join(graphics().path);
    for input in [
        &DATA[..DATA.len() - 1],
        &[DATA, b"x"].concat(),
        &[0; DATA.len()],
    ] {
        assert!(graphics_local(&root, input, &control()).is_err());
        assert_eq!(root.read_dir()?.count(), 0);
    }
    graphics_local(&root, DATA, &control())?;
    assert_eq!(fs::read(&dest)?, DATA);
    assert_eq!(dest.parent().unwrap().read_dir()?.count(), 1);
    fs::write(&dest, b"preserve")?;
    refuse_graphics(&root, DRIVE, &graphics(), &control());
    assert_eq!(fs::read(&dest)?, b"preserve");
    Ok(())
}

fn refuse_graphics(root: &Path, url: &str, entry: &Entry, control: &Control<'_>) {
    let result = run_file(
        url,
        entry,
        root,
        Settings::default(),
        control,
        || -> Result<std::io::Empty> { panic!("unexpected publisher request") },
    );
    assert!(result.is_err());
}

#[test]
fn direct_graphics_checks_url_selection_settings_and_space_before_download() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    for url in [
        "https://localhost/demo.s3d",
        "https://user:password@example.org/file",
        &DRIVE.replace("https:", "http:"),
        &format!("{DRIVE}#fragment"),
    ] {
        refuse_graphics(&root, url, &graphics(), &control());
    }
    for path in [
        "graphics/packs/other/demo.s3d",
        "graphics/packs/classic/../demo.s3d",
        "graphics/packs/classic/nested/demo.s3d",
        "graphics/packs/classic/.hidden.s3d",
        "graphics/packs/classic/demo.s3d.exe",
        "graphics/packs/classic/demo.png",
        "graphics/packs/classic/CON.s3d",
        "demo.s3d",
    ] {
        refuse_graphics(
            &root,
            DRIVE,
            &Entry {
                path: path.into(),
                ..graphics()
            },
            &control(),
        );
    }
    for entry in [
        Entry {
            kind: Kind::Required,
            ..graphics()
        },
        Entry {
            size: 0,
            ..graphics()
        },
        Entry {
            size: (512 << 20) + 1,
            ..graphics()
        },
        Entry {
            sha256: "F".repeat(64),
            ..graphics()
        },
    ] {
        refuse_graphics(&root, DRIVE, &entry, &control());
    }
    let cancelled = Control {
        cancel: &true.into(),
        ..control()
    };
    refuse_graphics(&root, DRIVE, &graphics(), &cancelled);
    let settings = Settings {
        max_torrent_connections: 0,
        ..Settings::default()
    };
    assert!(
        run_file(
            DRIVE,
            &graphics(),
            &root,
            settings,
            &control(),
            || -> Result<std::io::Empty> { panic!("invalid settings must block transfer") }
        )
        .is_err()
    );
    space::with_available(&[0], || {
        refuse_graphics(&root, DRIVE, &graphics(), &control())
    });
    assert_eq!(root.read_dir()?.count(), 0);
    Ok(())
}

#[test]
fn direct_graphics_cancellation_space_loss_and_destination_race_preserve_neighbors() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let dest = root.join(graphics().path);
    let stop = AtomicBool::new(false);
    let progress = |done, total| {
        if done == total {
            stop.store(true, Ordering::Relaxed);
        }
    };
    let ctl = Control {
        cancel: &stop,
        progress: &progress,
    };
    assert!(graphics_local(&root, DATA, &ctl).is_err());
    assert!(stop.load(Ordering::Relaxed));
    assert_eq!(root.read_dir()?.count(), 0);
    let err = space::with_available(&[u64::MAX, 0], || graphics_local(&root, DATA, &control()))
        .unwrap_err();
    assert!(err.to_string().contains("shortfall"));
    assert_eq!(root.read_dir()?.count(), 0);
    let result = run_file(
        DRIVE,
        &graphics(),
        &root,
        Settings::default(),
        &control(),
        || {
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::write(&dest, b"untouched")?;
            Ok(DATA)
        },
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&dest)?, b"untouched");
    assert_eq!(root.read_dir()?.count(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn direct_graphics_refuses_linked_pack_parent_before_opening() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let outside = root.join("outside");
    fs::create_dir(&outside)?;
    std::os::unix::fs::symlink(&outside, root.join("graphics"))?;
    refuse_graphics(&root, DRIVE, &graphics(), &control());
    assert_eq!(outside.read_dir()?.count(), 0);
    Ok(())
}

fn control() -> Control<'static> {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    Control {
        cancel: &CANCEL,
        progress: &|_, _| {},
    }
}

fn make_zip(names: &[&str]) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for &name in names {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(DATA)?;
    }
    Ok(zip.finish()?.into_inner())
}

fn archive(bytes: &[u8]) -> Archive {
    Archive {
        url: "https://www.eqinterface.com/test.zip".into(),
        size: bytes.len() as u64,
        sha256: hex(Sha256::new().chain_update(bytes)),
        strip_prefix: "Skin".into(),
        destination: "uifiles/test".into(),
    }
}

fn target() -> Entry {
    Entry {
        path: "uifiles/test/a.xml".into(),
        component: "skin".into(),
        kind: Kind::Skin,
        size: DATA.len() as u64,
        sha256: hex(Sha256::new().chain_update(DATA)),
    }
}

fn local(bytes: &[u8], a: &Archive, wanted: &[Entry], root: &Path) -> Result<()> {
    run(a, wanted, root, Settings::default(), &control(), || {
        Ok(bytes)
    })
}

#[test]
fn flat_zip_stages_only_selected_members_in_the_named_s3d_folder() -> Result<()> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    // The member key can retain a .bmp suffix even when its content is DDS.
    let payload = b"DDS sample";
    for name in ["skin.bmp", "extra.dds"] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(payload)?;
    }
    let bytes = zip.finish()?.into_inner();
    let mut a = archive(&bytes);
    a.strip_prefix.clear();
    a.destination = "graphics/packs/example/zone.s3d".into();
    let entry = Entry {
        path: format!("{}/skin.bmp", a.destination),
        component: "example".into(),
        size: payload.len() as u64,
        sha256: hex(Sha256::new().chain_update(payload)),
        ..target()
    };
    let dir = tempfile::tempdir()?;
    let wanted = std::slice::from_ref(&entry);
    for destination in [
        "graphics/packs/example/else.s3d",
        "graphics/packs/example/zone",
        "graphics/packs/other/zone.s3d",
    ] {
        let wrong = Archive {
            destination: destination.into(),
            ..a.clone()
        };
        assert!(local(&bytes, &wrong, wanted, dir.path()).is_err());
    }
    assert_eq!(dir.path().read_dir()?.count(), 0);
    local(&bytes, &a, wanted, dir.path())?;
    assert_eq!(fs::read(dir.path().join(&entry.path))?, payload);
    assert_eq!(dir.path().join(&a.destination).read_dir()?.count(), 1);
    assert!(local(&bytes, &a, wanted, dir.path()).is_err());
    Ok(())
}

#[test]
fn stage_only_selected_files_and_never_clobber() -> Result<()> {
    let bytes = make_zip(&["readme.txt", "Other/a.xml", "Skin/a.xml", "Skin/b.xml"])?;
    let dir = tempfile::tempdir()?;
    let dest = dir.path().join("uifiles/test/a.xml");
    let a = archive(&bytes);
    local(&bytes, &a, &[target()], dir.path())?;
    assert_eq!(fs::read(&dest)?, DATA);
    assert_eq!(dir.path().read_dir()?.count(), 1);
    assert_eq!(dest.parent().unwrap().read_dir()?.count(), 1);
    fs::write(&dest, b"keep")?;
    assert!(local(&bytes, &a, &[target()], dir.path()).is_err());
    assert_eq!(fs::read(dest)?, b"keep");
    Ok(())
}

#[test]
fn wrong_size_pin_missing_file_and_late_failure_never_publish() -> Result<()> {
    let bytes = make_zip(&["Skin/a.xml", "Skin/b.xml"])?;
    let a = archive(&bytes);
    let dir = tempfile::tempdir()?;
    let mut wrong = a.clone();
    wrong.sha256 = "1".repeat(64);
    for input in [
        &bytes[..bytes.len() - 1],
        &[bytes.as_slice(), b"x"].concat(),
        &bytes,
    ] {
        let expect = if input.len() == bytes.len() {
            &wrong
        } else {
            &a
        };
        assert!(local(input, expect, &[target()], dir.path()).is_err());
    }
    for name in ["missing.xml", "b.xml"] {
        let mut bad = target();
        bad.path = format!("uifiles/test/{name}");
        bad.sha256 = "2".repeat(64);
        assert!(local(&bytes, &a, &[target(), bad], dir.path()).is_err());
    }
    let mut bad = target();
    bad.size += 1;
    assert!(local(&bytes, &a, &[bad], dir.path()).is_err());
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

#[test]
fn refuse_unsafe_or_ambiguous_members_even_outside_selection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let reject = |bytes: &[u8]| {
        assert!(local(bytes, &archive(bytes), &[target()], dir.path()).is_err());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    };
    for name in [
        "../x",
        "Cover/../x",
        "/x",
        "C:/x",
        "bad\\x",
        "skin/A.XML",
        "Skin/a.xml/nested",
    ] {
        reject(&make_zip(&["Skin/a.xml", name])?);
    }
    let zip = make_zip(&["Skin/a.xml", "Skin/b.xml"])?;
    let mut duplicate = zip.clone();
    for i in 0..zip.len() - 10 {
        if zip[i..].starts_with(b"Skin/b.xml") {
            duplicate[i + 5] = b'a';
        }
    }
    reject(&duplicate);
    let mut local_alias = zip.clone();
    local_alias[30..40].copy_from_slice(b"../bad.xml");
    reject(&local_alias);
    let central = zip.windows(4).rposition(|s| s == b"PK\x01\x02").unwrap();
    for attributes in [0o120777u32 << 16, 0o010000 << 16, 0x400, 0x40] {
        let mut special = zip.clone();
        special[central + 38..central + 42].copy_from_slice(&attributes.to_le_bytes());
        reject(&special);
    }
    Ok(())
}

#[test]
fn bad_selections_space_and_cancellation_stop_before_open() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let a = archive(b"zip");
    let reject = |wanted: &[Entry], control: &Control<'_>| {
        assert!(
            run(
                &a,
                wanted,
                dir.path(),
                Settings::default(),
                control,
                || -> Result<std::io::Empty> { panic!("unexpected download") }
            )
            .is_err()
        );
    };
    for path in [
        "uifiles/test/admin.exe",
        "uifiles/test/../a.xml",
        "uifiles/other/a.xml",
    ] {
        reject(
            &[Entry {
                path: path.into(),
                ..target()
            }],
            &control(),
        );
    }
    reject(&[target(), target()], &control());
    space::with_available(&[0], || reject(&[target()], &control()));
    reject(
        &[target()],
        &Control {
            cancel: &true.into(),
            progress: &|_, _| {},
        },
    );
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

#[test]
fn cancelled_transfer_and_lost_space_clean_up_zip() -> Result<()> {
    let bytes = make_zip(&["Skin/a.xml"])?;
    let a = archive(&bytes);
    let dir = tempfile::tempdir()?;
    let cancel = AtomicBool::new(false);
    let ctl = Control {
        cancel: &cancel,
        progress: &|n, _| {
            if n > 0 {
                cancel.store(true, Ordering::Relaxed)
            }
        },
    };
    assert!(
        run(
            &a,
            &[target()],
            dir.path(),
            Settings::default(),
            &ctl,
            || Ok(bytes.as_slice())
        )
        .is_err()
    );
    let error = space::with_available(&[u64::MAX, 0], || {
        local(&bytes, &a, &[target()], dir.path())
    })
    .unwrap_err();
    assert!(error.to_string().contains("shortfall"));
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

#[test]
fn publisher_dns_filters_private_and_local_destinations() {
    for address in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.2.3",
        "192.168.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "::1",
        "::ffff:192.168.0.1",
        "fc00::1",
        "fe80::1",
        "2002:7f00:1::",
    ] {
        assert!(!public_address(address.parse().unwrap()), "{address}");
    }
    for address in ["8.8.8.8", "2606:4700:4700::1111"] {
        assert!(public_address(address.parse().unwrap()), "{address}");
    }
}

#[test]
fn accepts_only_complete_unencoded_responses() {
    let h = HeaderMap::new();
    assert!(headers(StatusCode::OK, &h, 7).is_ok());
    for status in [
        StatusCode::FOUND,
        StatusCode::PARTIAL_CONTENT,
        StatusCode::NOT_FOUND,
    ] {
        assert!(headers(status, &h, 7).unwrap_err().is::<Unavailable>());
    }
    for (key, val) in [
        (header::CONTENT_LENGTH, "8"),
        (header::CONTENT_ENCODING, "gzip"),
        (header::CONTENT_TYPE, "text/html"),
        (header::CONTENT_RANGE, "bytes 0-6/7"),
    ] {
        let mut h = HeaderMap::new();
        h.insert(key, val.parse().unwrap());
        assert!(headers(StatusCode::OK, &h, 7).is_err());
    }
}

#[test]
fn throttling_and_midstream_space_recheck() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let bytes = vec![0; 80_000];
    let a = archive(&bytes);
    let mut plan = space::Plan {
        zip: vec![space::Allocation {
            directory: dir.path().into(),
            bytes: 9 << 20,
            present: 0,
        }],
        ..Default::default()
    };
    let mut pace = Pace::new(Some(1_000_000))?;
    let start = std::time::Instant::now();
    copy_verified(
        bytes.as_slice(),
        &mut std::io::sink(),
        a.size,
        &a.sha256,
        &control(),
        Some((&mut pace, &mut plan)),
    )?;
    assert!(start.elapsed() >= Duration::from_millis(80));
    let mut input = std::io::repeat(0).take(9 << 20);
    let mut unlimited = Pace::new(None)?;
    let error = space::with_available(&[0], || {
        copy_verified(
            &mut input,
            &mut std::io::sink(),
            9 << 20,
            &a.sha256,
            &control(),
            Some((&mut unlimited, &mut plan)),
        )
    })
    .unwrap_err();
    assert!(error.to_string().contains("shortfall"));
    assert_eq!(input.limit(), 1 << 20);
    Ok(())
}
