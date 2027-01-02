//! Exercise the release tool and the launcher libraries together, using only
//! the synthetic demo manifest. Set PYTHON if Python 3 is absent from PATH.
use anyhow::{Context, Result, ensure};
use eq_install::{
    Control, State, manifest,
    repair::{self, torrent},
    scan,
    transfers::Settings,
};
use eq_torrent::layers::{Release, Source, Verified};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener},
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

// A single-block seed. Check that the client asks for this specific layer
// and the whole shared piece, even when only one file needs repair.
fn serve(listener: TcpListener, infohash: &str, piece: &[u8]) -> Result<()> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    };
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut hs = [0; 68];
    socket.read_exact(&mut hs)?;
    assert_eq!(&hs[..20], b"\x13BitTorrent protocol");
    assert_eq!(infohash.len(), 40);
    for (byte, pair) in hs[28..48]
        .iter()
        .zip(infohash.as_bytes().as_chunks::<2>().0)
    {
        assert_eq!(*byte, u8::from_str_radix(std::str::from_utf8(pair)?, 16)?);
    }
    hs[20..28].fill(0);
    hs[48..].fill(77);
    socket.write_all(&hs)?;
    socket.write_all(&[0, 0, 0, 2, 5, 0x80, 0, 0, 0, 1, 1])?; // bitfield, unchoke
    loop {
        let mut len = [0; 4];
        socket.read_exact(&mut len)?;
        let n = u32::from_be_bytes(len) as usize;
        ensure!(n <= 1024, "oversized control message");
        let mut message = vec![0; n];
        socket.read_exact(&mut message)?;
        ensure!(
            !matches!(message.first(), Some(4 | 5 | 7)),
            "client offered data"
        );
        if message.first() == Some(&6) {
            assert_eq!(message.len(), 13);
            assert_eq!(message[1..9], [0; 8]);
            assert_eq!(message[9..], (piece.len() as u32).to_be_bytes());
            let mut frame = ((piece.len() + 9) as u32).to_be_bytes().to_vec();
            frame.push(7);
            frame.extend_from_slice(&message[1..9]);
            frame.extend_from_slice(piece);
            socket.write_all(&frame)?;
            return Ok(());
        }
    }
}

#[test]
fn two_layers_from_release_to_verified_install() -> Result<()> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let manifest = repo.join("fixtures/demo.json");
    let mut selected = manifest::resolve(&fs::read(&manifest)?, "classic", &["luclin".into()])?;
    // A Titanium inventory owns the same selected files under one component.
    for file in &mut selected.files {
        file.component = "titanium".into();
    }
    let temp = tempfile::tempdir()?;
    let seed = temp.path().join("eq-repair");
    let layers = temp.path().join("layers.json");
    let release = temp.path().join("release");
    fs::create_dir(&seed)?;
    for file in &selected.files {
        fs::write(seed.join(&file.path), &file.path)?;
    }
    fs::write(
        &layers,
        br#"{"schema":1,"layers":[
        {"id":"base","version":"1","files":["core.dat","classic.dat"]},
        {"id":"luclin","version":"2","files":["shared.dat","luclin.dat"]}
    ]}"#,
    )?;
    let python = std::env::var_os("PYTHON")
        .unwrap_or_else(|| (if cfg!(windows) { "python" } else { "python3" }).into());
    let output = Command::new(python)
        .current_dir(temp.path())
        .args(["-I", "-B"])
        .arg(repo.join("tools/build_repair_torrent.py"))
        .arg("--manifest")
        .arg(&manifest)
        .arg("--source")
        .arg(&seed)
        .arg("--layers")
        .arg(&layers)
        .arg("--output")
        .arg(&release)
        .output()
        .context("Running the offline release generator requires Python 3")?;
    ensure!(
        output.status.success(),
        "generator failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cancel = AtomicBool::new(false);
    let control = Control {
        cancel: &cancel,
        progress: &|_, _| {},
    };
    // For this fixture the local generator is the trusted publisher.
    let pin = std::str::from_utf8(&output.stdout)?.trim();
    let index = fs::read(release.join("catalog.json"))?;
    assert!(Release::published(&fs::read(&manifest)?, &index, &"0".repeat(64)).is_err());
    assert!(Release::published(&fs::read(&manifest)?, &index, &format!("{pin} ")).is_err());
    let publisher = Release::published(&fs::read(&manifest)?, &index, pin)?;
    let catalog = publisher.catalog();
    assert_eq!(
        publisher.verify_files(|layer| Ok(fs::read(release.join(layer.torrent()))?))?,
        4
    );
    assert!(publisher.verify_files(|_| Ok(Vec::new())).is_err());
    assert!(
        publisher
            .verify_public_files(|layer| Ok(fs::read(release.join(layer.torrent()))?))
            .is_err()
    );

    let target = temp.path().join("target");
    let scratch = temp.path().join("scratch");
    fs::create_dir(&target)?;
    fs::write(target.join("core.dat"), "core.dat")?;
    fs::write(target.join("note.ini"), "custom")?;
    let plan = torrent::preview(
        &target,
        &scratch,
        &selected,
        catalog.available(),
        &control,
        None,
    )?;
    assert!(plan.unresolved().is_empty());
    assert_eq!(plan.space_error(), None);
    assert_eq!(plan.bytes(), 31);
    assert!(!scratch.exists());
    let groups = catalog.group(plan.additions())?;
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].layer.id(), "base");
    assert_eq!(groups[0].requests(), [("classic.dat", 11)]);
    assert_eq!(groups[1].layer.id(), "luclin");
    assert_eq!(
        groups[1].requests(),
        [("luclin.dat", 10), ("shared.dat", 10)]
    );

    let settings = Settings {
        max_torrent_connections: 1,
        max_download_mb_per_sec: 60,
        ..Settings::default()
    };
    let base = fs::read(release.join(groups[0].layer.torrent()))?;
    let luclin = fs::read(release.join(groups[1].layer.torrent()))?;
    let listen = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0));

    // The catalog includes core.dat, but this installation already has it.
    // No metainfo or peer access is allowed for an altered review subset.
    let mut altered = groups[0].files.clone();
    altered[0].component = "other".into();
    for invalid in [
        vec![],
        altered,
        vec![groups[0].files[0].clone(); 2],
        selected.files.clone(),
    ] {
        assert!(
            publisher
                .prepare_public_with(
                    &plan,
                    &invalid,
                    settings,
                    &control,
                    |_| unreachable!(),
                    |_| unreachable!(),
                )
                .is_err()
        );
    }
    assert!(!scratch.exists());

    // One approved stage combines a loopback layer with a second source.
    // A missing or same-size corrupt file prevents applying either source.
    let mixed_target = temp.path().join("mixed");
    let mixed_scratch = temp.path().join("mixed-scratch");
    fs::create_dir(&mixed_target)?;
    fs::write(mixed_target.join("core.dat"), "core.dat")?;
    for supplied in [None, Some("broken.dat"), Some("luclin.dat")] {
        let mixed = torrent::preview(
            &mixed_target,
            &mixed_scratch,
            &selected,
            catalog.available(),
            &control,
            None,
        )?;
        let listener = listen()?;
        let peers = [listener.local_addr()?];
        let bytes = std::cell::Cell::new(0);
        let progress = Control {
            cancel: &cancel,
            progress: &|done, total| {
                assert_eq!(total, 11);
                bytes.set(done);
            },
        };
        let result = thread::scope(|scope| -> Result<Verified> {
            let seed =
                scope.spawn(|| serve(listener, groups[0].layer.infohash(), b"classic.datcore.dat"));
            let result = publisher.prepare_with(
                &mixed,
                &groups[0].files,
                settings,
                &progress,
                |layer| {
                    assert_eq!(layer.id(), "base");
                    Ok(Source {
                        metainfo: &base,
                        peers: &peers,
                    })
                },
                |stage| {
                    assert_eq!(bytes.get(), 11);
                    assert_eq!(fs::read(stage.join("classic.dat"))?, b"classic.dat");
                    assert_eq!(fs::read_dir(stage)?.count(), 1);
                    fs::write(stage.join("shared.dat"), "shared.dat")?;
                    if let Some(data) = supplied {
                        fs::write(stage.join("luclin.dat"), data)?;
                    }
                    Ok(())
                },
            );
            seed.join().unwrap()?;
            result
        });
        assert_eq!(fs::read_dir(&mixed_target)?.count(), 1);
        if supplied == Some("luclin.dat") {
            let verified = result?;
            assert_eq!(verified.plan().additions(), mixed.additions());
            assert_eq!(repair::apply(verified.plan(), &control)?, 3);
        } else {
            assert!(result.is_err());
        }
        assert!(fs::read_dir(&mixed_scratch)?.next().is_none());
    }

    // Even a bad second layer must prevent the first connection and any staging.
    let unused = listen()?;
    let peers = [unused.local_addr()?];
    // The public API must reject a pinned but private release before it
    // allocates a stage or begins discovery.
    let wrong_mode = publisher.prepare_public(&plan, settings, &control, |_| {
        Ok(Source {
            metainfo: &base,
            peers: &[],
        })
    });
    assert!(
        wrong_mode
            .err()
            .unwrap()
            .to_string()
            .contains("Expected public")
    );
    assert!(!scratch.exists());
    let bad = publisher.prepare(&plan, settings, &control, |_| {
        Ok(Source {
            metainfo: &base,
            peers: &peers,
        })
    });
    assert!(
        bad.err()
            .unwrap()
            .to_string()
            .contains("SHA-256 mismatch for luclin")
    );
    unused.set_nonblocking(true)?;
    assert_eq!(unused.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert!(!scratch.exists());
    let too_fast = Settings {
        max_download_mb_per_sec: 4295,
        ..settings
    };
    assert!(
        publisher
            .prepare(&plan, too_fast, &control, |_| unreachable!())
            .is_err()
    );

    let transfer = |ctl: &Control<'_>, first_only: bool, resume: bool| -> Result<Verified> {
        // A failed stage may have created the scratch parent. Re-preview to
        // pin its current identity before approving each independent attempt.
        let fresh = torrent::preview(
            &target,
            &scratch,
            &selected,
            catalog.available(),
            &control,
            None,
        )?;
        assert_eq!(fresh.additions(), plan.additions());
        let first = listen()?;
        let second = listen()?;
        let base_peers = [first.local_addr()?];
        let luclin_peers = [second.local_addr()?];
        thread::scope(|scope| -> Result<Verified> {
            let one = (!resume).then(|| {
                scope.spawn(|| {
                    serve(
                        first.try_clone()?,
                        groups[0].layer.infohash(),
                        b"classic.datcore.dat",
                    )
                })
            });
            let two = (!first_only).then(|| {
                scope.spawn(|| serve(second, groups[1].layer.infohash(), b"luclin.datshared.dat"))
            });
            let result = publisher.prepare(&fresh, settings, ctl, |layer| match layer.id() {
                "base" => Ok(Source {
                    metainfo: &base,
                    peers: &base_peers,
                }),
                "luclin" => Ok(Source {
                    metainfo: &luclin,
                    peers: &luclin_peers,
                }),
                _ => unreachable!(),
            });
            if let Some(one) = one {
                one.join().unwrap()?;
            } else {
                first.set_nonblocking(true)?;
                assert_eq!(first.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
            }
            if let Some(two) = two {
                two.join().unwrap()?;
            }
            result
        })
    };
    let interrupted = Control {
        cancel: &cancel,
        progress: &|done, total| {
            assert_eq!(total, 31);
            if done == 11 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    };
    assert!(transfer(&interrupted, true, false).is_err());
    assert!(cancel.swap(false, Ordering::Relaxed));
    let checkpoint = scratch
        .join(".eq-launcher-resume-v1")
        .read_dir()?
        .find_map(|e| {
            e.ok()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|s| s == "part"))
        })
        .context("Missing interrupted file")?;
    assert_eq!(fs::read(&checkpoint)?, b"classic.dat");
    assert!(!target.join("classic.dat").exists());

    // Piece verification alone must never yield an applicable donor. Change
    // same-length bytes in the completed first layer during the next one.
    let tamper = Control {
        cancel: &cancel,
        progress: &|done, total| {
            if done == total {
                fs::write(&checkpoint, "corrupt.dat").unwrap();
            }
        },
    };
    assert!(
        transfer(&tamper, false, true)
            .err()
            .unwrap()
            .to_string()
            .contains("Staged files")
    );
    assert!(fs::read_dir(&scratch)?.next().is_none());
    assert!(!target.join("classic.dat").exists());

    let bytes = std::cell::Cell::new(0);
    let restored_shared_piece = std::cell::Cell::new(false);
    let progress = Control {
        cancel: &cancel,
        progress: &|done, total| {
            assert_eq!(total, 31);
            assert!(done >= bytes.replace(done));
            if done == 21 {
                restored_shared_piece.set(true);
            }
        },
    };
    // A new process can reconstruct the entire job from the newly approved
    // catalog. Reject a same-length edit, then resume with no base peer.
    assert!(transfer(&interrupted, true, false).is_err());
    assert!(cancel.swap(false, Ordering::Relaxed));
    fs::write(&checkpoint, b"corrupt.dat")?;
    assert!(transfer(&interrupted, true, false).is_err());
    assert!(cancel.swap(false, Ordering::Relaxed));

    // Lose one file out of a shared piece after an interruption. The
    // second layer's other complete file counts toward progress immediately.
    let late = Control {
        cancel: &cancel,
        progress: &|done, total| {
            if done == total {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    };
    assert!(transfer(&late, false, true).is_err());
    assert!(cancel.swap(false, Ordering::Relaxed));
    let shared = checkpoint
        .parent()
        .unwrap()
        .read_dir()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| {
            p.extension().is_some_and(|s| s == "part") && fs::read(p).unwrap() == b"shared.dat"
        })
        .context("Missing shared piece checkpoint")?;
    fs::write(shared, b"sh")?;
    let verified = transfer(&progress, false, true)?;
    assert!(restored_shared_piece.get());
    assert_eq!(bytes.get(), 31);
    assert_eq!(verified.plan().additions(), plan.additions());
    let stage = fs::read_dir(&scratch)?.next().unwrap()?.path();
    assert!(!stage.join("core.dat").exists());
    for file in plan.additions() {
        assert!(!target.join(&file.path).exists());
    }
    assert_eq!(repair::apply(verified.plan(), &control)?, 3);
    drop(verified);
    assert!(fs::read_dir(&scratch)?.next().is_none());
    let report = scan::inspect(&target, &selected, &control)?;
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|f| f.state == State::Verified)
            .count(),
        4
    );
    assert_eq!(fs::read(target.join("note.ini"))?, b"custom");
    let repeat = torrent::preview(
        &target,
        &scratch,
        &selected,
        catalog.available(),
        &control,
        None,
    )?;
    assert!(repeat.additions().is_empty());
    Ok(())
}
