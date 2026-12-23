use super::*;
mod lifecycle;
use sha1::{Digest, Sha1};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};

const PIECE: usize = 16 * 1024;
const LIMITS: Limits = Limits {
    max_connections: 50,
    max_download_mb_per_sec: 60,
};
const TARGET: &str = "maps/example.dds";
const TRACKER: &[u8] = b"https://tracker.example.org/announce";

fn fixture() -> (Vec<u8>, Vec<u8>) {
    // Piece 0 belongs entirely to the first file. Pieces 1 and 2 overlap
    // the wanted file. Piece 3 belongs entirely to the final file.
    let data: Vec<u8> = (0..PIECE * 4).map(|i| (i % 239) as u8).collect();
    let mut b=format!("d4:infod5:filesld6:lengthi{}e4:pathl5:a.dateed6:lengthi{}e4:pathl4:maps11:example.ddseed6:lengthi{}e4:pathl5:z.dateee4:name9:eq-repair12:piece lengthi{PIECE}e6:pieces80:",PIECE+5,PIECE,2*PIECE-5).into_bytes();
    for piece in data.chunks(PIECE) {
        b.extend_from_slice(&Sha1::digest(piece));
    }
    b.extend_from_slice(b"7:privatei1eee");
    (b, data)
}

#[test]
fn private_metainfo_validates_tracker_but_never_announces() {
    let (base, _) = fixture();
    for (url, ok) in [
        ("https://tracker.p99loginproxy.net/announce", true),
        ("https://alternate.example.org/v2/announce", true),
        (
            "https://tracker.p99loginproxy.net.evil.invalid/announce",
            false,
        ),
        ("http://tracker.p99loginproxy.net/announce", false),
    ] {
        let mut metainfo = format!("d8:announce{}:{url}", url.len()).into_bytes();
        metainfo.extend_from_slice(&base[1..]);
        let selection = select(&metainfo, &[(TARGET, PIECE as u64)]);
        assert_eq!(selection.is_ok(), ok);
        if let Ok(private) = selection {
            assert!(private.tracker.is_none());
        }
    }
}

fn public_fixture() -> Vec<u8> {
    let (private, _) = fixture();
    let mut public = format!("d8:announce{}:", TRACKER.len()).into_bytes();
    public.extend_from_slice(TRACKER);
    public.extend_from_slice(private[1..].strip_suffix(b"7:privatei1eee").unwrap());
    public.extend_from_slice(b"ee");
    public
}

#[test]
fn public_validation_requires_exact_project_metadata() -> Result<()> {
    let public = public_fixture();
    let request = [(TARGET, PIECE as u64)];
    let check = |data: &[u8]| select_for(data, &request, Visibility::Public);
    let selected = check(&public)?;
    assert_eq!(selected.tracker.as_deref().unwrap().as_bytes(), TRACKER);
    let offset = public.windows(6).position(|s| s == b"4:info").unwrap() + 6;
    let info = &public[offset..public.len() - 1];
    assert_eq!(
        selected.infohash.as_string(),
        format!("{:x}", Sha1::digest(info))
    );
    assert_eq!(selected.file_count, 3);
    assert!(select(&public, &request).is_err());
    assert!(check(&fixture().0).is_err());
    let untracked = [b"d4:info".as_slice(), info, b"e"].concat();
    assert!(check(&untracked).is_err());
    for url in [
        "https://tracker.p99loginproxy.net/announce?x",
        "http://tracker.p99loginproxy.net/announce",
    ] {
        let mut other = format!("d8:announce{}:{url}", url.len()).into_bytes();
        other.extend_from_slice(&untracked[1..]);
        assert!(check(&other).is_err());
    }
    for (suffix, insert) in [
        (b"ee".as_slice(), b"7:privatei0e".as_slice()),
        (b"ee", b"7:privatei1e"),
        (b"ee", b"7:unknowni1e"),
        (b"e", b"8:url-listle"),
        (b"e", b"5:nodesle"),
        (b"", b"e"),
    ] {
        let altered = [public.strip_suffix(suffix).unwrap(), insert, suffix].concat();
        assert!(check(&altered).is_err());
    }
    let extra = [
        &public[..offset - 6],
        b"13:announce-listle",
        &public[offset - 6..],
    ]
    .concat();
    assert!(check(&extra).is_err());
    Ok(())
}

#[test]
fn public_catalog_needs_separate_opt_in_and_matching_infohash() -> Result<()> {
    fn pin(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
    let mut info =
        b"d5:filesld6:lengthi1e4:pathl5:a.dateee4:name9:eq-repair12:piece lengthi16384e6:pieces20:"
            .to_vec();
    info.extend_from_slice(&Sha1::digest(b"a"));
    info.push(b'e');
    let mut meta = format!("d8:announce{}:", TRACKER.len()).into_bytes();
    meta.extend_from_slice(TRACKER);
    meta.extend_from_slice(b"4:info");
    meta.extend_from_slice(&info);
    meta.push(b'e');
    let release = |infohash: &str, bytes: &[u8]| {
        let doc = format!(
            r#"{{"schema":1,"layers":[{{"id":"base","version":"1",
            "torrent":"base.torrent","sha256":"{}","infohash":"{infohash}",
            "files":[{{"path":"a.dat","size":1,"sha256":"{}","kind":"required","component":"base"}}]}}]}}"#,
            pin(bytes),
            pin(b"a")
        );
        layers::Release::authenticate(doc.as_bytes(), &pin(doc.as_bytes()))
    };
    let hash = format!("{:x}", Sha1::digest(&info));
    let publisher = release(&hash, &meta)?;
    assert_eq!(publisher.verify_public_files(|_| Ok(meta.clone()))?, 1);
    assert!(publisher.verify_files(|_| Ok(meta.clone())).is_err());
    assert!(publisher.verify_public_files(|_| Ok(vec![0])).is_err());
    let select = |release: &layers::Release, bytes: &[u8]| {
        let groups = release.catalog().group(release.catalog().available())?;
        layers::validate_layer(bytes, &groups[0], Visibility::Public)
    };
    let selected = select(&publisher, &meta)?;
    assert_eq!(selected.tracker.as_deref().unwrap().as_bytes(), TRACKER);
    // Editing announce preserves the infohash, but needs a fresh descriptor pin.
    let url = "https://new.example.org/v2/announce";
    let mut changed = format!("d8:announce{}:{url}4:info", url.len()).into_bytes();
    changed.extend_from_slice(&info);
    changed.push(b'e');
    assert!(select(&publisher, &changed).is_err());
    let updated = select(&release(&hash, &changed)?, &changed)?;
    assert_eq!(updated.tracker.as_deref(), Some(url));
    assert_eq!(selected.infohash, updated.infohash);
    assert!(
        release(&"0".repeat(40), &meta)?
            .verify_public_files(|_| Ok(meta.clone()))
            .is_err()
    );
    Ok(())
}

// These timers include time queued behind other tests on the process-wide
// peer session, including the live two-pack upload test.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);

fn accept(listener: &TcpListener) -> Result<TcpStream> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false)?;
                return Ok(socket);
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && start.elapsed() < CONNECT_TIMEOUT =>
            {
                thread::sleep(Duration::from_millis(15))
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn exchange(socket: &mut TcpStream, hash: [u8; 20], pex: Option<u16>) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut hs = [0u8; 68];
    socket.read_exact(&mut hs)?;
    assert_eq!(&hs[..20], b"\x13BitTorrent protocol");
    assert_eq!(&hs[28..48], &hash);
    hs[20..28].fill(0);
    if pex.is_some() {
        hs[25] = 16;
    }
    hs[48..].fill(12);
    socket.write_all(&hs)?;
    socket.write_all(&[0, 0, 0, 2, 5, 0xf0, 0, 0, 0, 1, 1])?;
    if let Some(port) = pex {
        // Advise a second (synthetic, also loopback) peer through BEP 11.
        // A private torrent must not contact it, even when slots are free.
        let hello = b"\x14\x00d1:md6:ut_pexi1eee";
        let mut referral = b"\x14\x01d5:added6:\x7f\x00\x00\x01".to_vec();
        referral.extend_from_slice(&port.to_be_bytes());
        referral.push(b'e');
        for body in [hello.as_slice(), &referral] {
            socket.write_all(&(body.len() as u32).to_be_bytes())?;
            socket.write_all(body)?;
        }
    }
    Ok(())
}

fn message(socket: &mut TcpStream) -> Result<Vec<u8>> {
    let mut len = [0; 4];
    socket.read_exact(&mut len[..1])?;
    // Only a clean disconnect at a frame boundary counts as a drained
    // connection. A short read halfway through a frame is inconclusive.
    socket
        .read_exact(&mut len[1..])
        .map_err(|e| anyhow::anyhow!("Short frame header: {e}"))?;
    let n = u32::from_be_bytes(len) as usize;
    ensure!(n <= PIECE + 32, "oversized frame");
    let mut msg = vec![0; n];
    socket
        .read_exact(&mut msg)
        .map_err(|e| anyhow::anyhow!("Short frame body: {e}"))?;
    ensure!(
        !matches!(msg.first(), Some(4 | 5 | 7)),
        "client advertised or sent a piece"
    );
    ensure!(!msg.starts_with(&[20, 1]), "client sent peer exchange data");
    Ok(msg)
}

// Check every frame up to EOF. A timeout, oversized frame, piece payload,
// bitfield or HAVE is a failure, even while shutting down.
fn drained(socket: &mut TcpStream) -> Result<()> {
    loop {
        match message(socket) {
            Ok(_) => continue,
            Err(e)
                if e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                    matches!(
                        io.kind(),
                        std::io::ErrorKind::UnexpectedEof
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                    )
                }) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        }
    }
}

fn send_piece(socket: &mut TcpStream, request: &[u8], data: &[u8]) -> Result<usize> {
    assert_eq!(request.len(), 13);
    let word = |i| u32::from_be_bytes(request[i..i + 4].try_into().unwrap()) as usize;
    let (id, start, len) = (word(1), word(5), word(9));
    assert!([1, 2].contains(&id), "unselected piece requested: {id}");
    assert_eq!((start, len), (0, PIECE));
    let mut response = ((len + 9) as u32).to_be_bytes().to_vec();
    response.push(7);
    response.extend_from_slice(&request[1..9]);
    response.extend_from_slice(&data[id * PIECE..(id + 1) * PIECE]);
    socket.write_all(&response)?;
    Ok(id)
}

fn local_seed() -> Result<(TcpListener, SocketAddr)> {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let peer = socket.local_addr()?;
    Ok((socket, peer))
}

#[test]
fn selected_cross_file_pieces_only() -> Result<()> {
    let (torrent, data) = fixture();
    let hash = Sha1::digest(&torrent[7..torrent.len() - 1]).into();
    let (listener, peer) = local_seed()?;
    let temp = tempfile::tempdir()?;
    let dest = temp.path().canonicalize()?;
    let stop = AtomicBool::new(false);
    let events = std::cell::RefCell::new(Vec::new());
    let (referred, address) = local_seed()?;
    thread::scope(|s| -> Result<()> {
        let server = s.spawn(|| -> Result<()> {
            let mut socket = accept(&listener)?;
            exchange(&mut socket, hash, Some(address.port()))?;
            let mut requested = HashSet::new();
            while requested.len() < 2 {
                let msg = message(&mut socket)?;
                if msg.first() == Some(&6) {
                    requested.insert(send_piece(&mut socket, &msg, &data)?);
                }
            }
            Ok(())
        });
        let outcome = download(
            &torrent,
            &[(TARGET, PIECE as u64)],
            &[peer],
            &dest,
            LIMITS,
            &stop,
            &|a, b| events.borrow_mut().push((a, b)),
        );
        outcome?;
        server.join().unwrap()
    })?;
    referred.set_nonblocking(true)?;
    assert_eq!(
        referred.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        fs::read(dest.join(TARGET))?,
        &data[PIECE + 5..2 * PIECE + 5]
    );
    assert_eq!(fs::read_dir(&dest)?.count(), 1);
    assert!(!dest.join("a.dat").exists() && !dest.join("z.dat").exists());
    assert_eq!(events.borrow().first(), Some(&(0, PIECE)));
    assert_eq!(events.borrow().last(), Some(&(PIECE, PIECE)));
    Ok(())
}

#[test]
fn reject_piece_request_during_download_and_cancel() -> Result<()> {
    reject_upload(Visibility::Private)
}

#[test]
fn public_peer_cannot_download_verified_payload() -> Result<()> {
    reject_upload(Visibility::Public)
}

fn reject_upload(visibility: Visibility) -> Result<()> {
    let (private, data) = fixture();
    let torrent = match visibility {
        Visibility::Private => private,
        Visibility::Public => public_fixture(),
    };
    let mut selection = select_for(&torrent, &[(TARGET, PIECE as u64)], visibility)?;
    assert_eq!(
        selection.tracker.is_some(),
        matches!(visibility, Visibility::Public)
    );
    // Keep this public protocol exercise offline. The test peer does not
    // advertise extensions. No tracker lookup, DHT bootstrap or referrals.
    selection.tracker = None;
    let hash = selection.infohash.0;
    let (listener, peer) = local_seed()?;
    let temp = tempfile::tempdir()?;
    let dest = temp.path().canonicalize()?;
    let stop = AtomicBool::new(false);
    let partial = AtomicBool::new(false);
    thread::scope(|s| -> Result<()> {
        let server = s.spawn(|| -> Result<()> {
            struct Stop<'a>(&'a AtomicBool);
            impl Drop for Stop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed)
                }
            }
            let _cancel = Stop(&stop);
            let mut socket = accept(&listener)?;
            exchange(&mut socket, hash, None)?;
            let request = loop {
                let msg = message(&mut socket)?;
                if msg.first() == Some(&6) {
                    break msg;
                }
            };
            send_piece(&mut socket, &request, &data)?;
            let start = Instant::now();
            while !partial.load(Ordering::Relaxed) {
                ensure!(
                    start.elapsed() < Duration::from_secs(6),
                    "First piece was not verified"
                );
                thread::sleep(Duration::from_millis(20));
            }
            // Ask for the verified piece while the other is still outstanding.
            socket.write_all(&[0, 0, 0, 1, 2, 0, 0, 0, 13])?;
            socket.write_all(&request)?;
            drained(&mut socket)
        });
        let outcome = receive(
            &torrent,
            selection,
            &[peer],
            &dest,
            LIMITS,
            &stop,
            &|done, total| {
                if done > 0 && done < total {
                    partial.store(true, Ordering::Relaxed);
                }
            },
        );
        server.join().unwrap()?;
        assert!(outcome.unwrap_err().to_string().contains("cancelled"));
        Ok(())
    })
}

#[test]
fn restrictive_transport_and_checked_rate_limits() -> Result<()> {
    let lan = SocketAddr::from(([192, 168, 1, 4], 6881));
    assert!(check_sources(&[], Visibility::Public).is_ok());
    assert!(check_sources(&[lan], Visibility::Public).is_ok());
    assert!(check_sources(&[lan], Visibility::Private).is_err());
    for rejected in [
        "0.0.0.0:6881",
        "[::1]:6881",
        "127.0.0.1:0",
        "224.0.0.1:6881",
        "255.255.255.255:6881",
    ] {
        assert!(check_sources(&[rejected.parse()?], Visibility::Public).is_err());
    }
    let opts = options(LIMITS)?;
    assert!(opts.disable_upload && opts.disable_trackers && opts.disable_local_service_discovery);
    assert!(opts.listen.is_none() && opts.dht.is_none() && opts.persistence.is_none());
    assert_eq!(opts.peer_limit, Some(50));
    assert_eq!(opts.ratelimits.download_bps, NonZeroU32::new(60_000_000));
    assert!(
        options(Limits {
            max_connections: 0,
            ..LIMITS
        })
        .is_err()
    );
    assert!(
        options(Limits {
            max_download_mb_per_sec: 4295,
            ..LIMITS
        })
        .is_err()
    );
    assert!(
        options(Limits {
            max_download_mb_per_sec: 0,
            ..LIMITS
        })?
        .ratelimits
        .download_bps
        .is_none()
    );
    Ok(())
}

#[test]
fn reject_invalid_input_before_writing_or_connecting() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dest = temp.path().canonicalize()?;
    let (torrent, _) = fixture();
    let public = public_fixture();
    let mut bad = torrent.clone();
    let index = bad.windows(4).position(|s| s == b"maps").unwrap();
    bad[index..index + 4].copy_from_slice(b"../x");
    let wanted = (TARGET, PIECE as u64);
    let stop = AtomicBool::new(false);
    let (listener, peer) = local_seed()?;
    let fetch = |meta: &[u8], files: &[(&str, u64)], addr| {
        download(meta, files, &[addr], &dest, LIMITS, &stop, &|_, _| {})
    };
    assert!(fetch(&public, &[wanted], peer).is_err());
    assert!(fetch(&bad, &[wanted], peer).is_err());
    assert!(fetch(&torrent, &[wanted, wanted], peer).is_err());
    assert!(fetch(&torrent, &[("absent", 1)], peer).is_err());
    assert!(fetch(&torrent, &[(TARGET, 0)], peer).is_err());
    assert!(fetch(&torrent, &[wanted], SocketAddr::from(([0, 0, 0, 0], 42))).is_err());
    stop.store(true, Ordering::Relaxed);
    assert!(fetch(&torrent, &[wanted], peer).is_err());
    assert_eq!(fs::read_dir(&dest)?.count(), 0);
    stop.store(false, Ordering::Relaxed);
    fs::write(dest.join("existing"), b"unchanged")?;
    assert!(fetch(&torrent, &[wanted], peer).is_err());
    assert_eq!(fs::read(dest.join("existing"))?, b"unchanged");
    listener.set_nonblocking(true)?;
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    Ok(())
}

// Called from the seed test with its single peer slot occupied. Exercise
// download itself so removing either worker's guard regresses this check.
pub(super) fn outbound_waits_for_seeder() -> Result<()> {
    let (torrent, _) = fixture();
    let temp = tempfile::tempdir()?;
    let stage = temp.path().canonicalize()?;
    let (listener, peer) = local_seed()?;
    listener.set_nonblocking(true)?;
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(300));
            stop.store(true, Ordering::Relaxed);
        });
        let result = download(
            &torrent,
            &[(TARGET, PIECE as u64)],
            &[peer],
            &stage,
            Limits {
                max_connections: 1,
                ..LIMITS
            },
            &stop,
            &|_, _| {},
        );
        assert!(result.unwrap_err().to_string().contains("cancelled"));
    });
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read_dir(stage)?.count(), 0);
    Ok(())
}

#[test]
fn one_connection_limit_holds_while_peer_is_busy() -> Result<()> {
    let (torrent, _) = fixture();
    let temp = tempfile::tempdir()?;
    let stage = temp.path().canonicalize()?;
    let (first, a) = local_seed()?;
    let (second, b) = local_seed()?;
    first.set_nonblocking(true)?;
    second.set_nonblocking(true)?;
    let stop = AtomicBool::new(false);
    thread::scope(|s| -> Result<()> {
        let transfer = s.spawn(|| {
            download(
                &torrent,
                &[(TARGET, PIECE as u64)],
                &[a, b],
                &stage,
                Limits {
                    max_connections: 1,
                    ..LIMITS
                },
                &stop,
                &|_, _| {},
            )
        });
        let start = Instant::now();
        let mut held = Vec::new();
        while start.elapsed() < CONNECT_TIMEOUT && held.is_empty() {
            for listener in [&first, &second] {
                if let Ok((socket, _)) = listener.accept() {
                    held.push(socket);
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(300));
        for listener in [&first, &second] {
            if let Ok((socket, _)) = listener.accept() {
                held.push(socket);
            }
        }
        stop.store(true, Ordering::Relaxed);
        assert!(
            transfer
                .join()
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
        assert_eq!(held.len(), 1);
        Ok(())
    })
}
