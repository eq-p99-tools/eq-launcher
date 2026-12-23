//! One opt-in, publicly discoverable session. Downloads have a different
//! session, different storage and uploads disabled. Never point librqbit's
//! filesystem backend at an installation.
use crate::{
    Visibility, active,
    layers::{Release, validate_layer},
    seed_storage::{self, ReadOnly},
};
use anyhow::{Context, Result, ensure};
use eq_install::{
    Control,
    repair::torrent::catalog::Layer,
    transfers::{MAX_UPLOAD_KB_PER_SEC, MIN_UPLOAD_KB_PER_SEC, Settings},
};
use librqbit::{
    AddTorrent, AddTorrentOptions, DhtSessionConfig, ListenerMode, ListenerOptions, ManagedTorrent,
    Session, SessionOptions, generate_peer_id, limits::LimitsConfig, storage::StorageFactoryExt,
};
use librqbit_core::hash_id::Id20;
use serde::Deserialize;
use std::{
    fmt::Write,
    net::Ipv4Addr,
    num::NonZeroU32,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};

const POLL: Duration = Duration::from_millis(100);

struct Candidate {
    endpoint: String,
    metadata: Vec<u8>,
    storage: ReadOnly,
}

impl Release {
    /// Call only on a dedicated worker after explicit approval to serve
    /// public layer bytes and disclose IP, port and infohash to tracker, DHT
    /// and peers. Each layer must be complete and independently verified.
    /// Keep the installation quiescent. Cancellation is a normal shutdown.
    /// Initialize `upload_bps` from the settings in bytes/s (zero for unlimited).
    /// Changes apply across all layers without rechecking files or restarting peers.
    /// `on_ready` reports the number served. Zero returns without networking.
    pub fn seed_public(
        &self,
        root: &Path,
        settings: Settings,
        upload_bps: &AtomicU32,
        control: &Control<'_>,
        source: impl FnMut(&Layer) -> Result<Vec<u8>>,
        on_ready: impl Fn(usize),
    ) -> Result<()> {
        let result = self.run_seed(
            root,
            (settings, upload_bps),
            control,
            source,
            true,
            |count, _| on_ready(count),
        );
        if control.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        result
    }

    fn run_seed(
        &self,
        root: &Path,
        (settings, upload_bps): (Settings, &AtomicU32),
        control: &Control<'_>,
        mut source: impl FnMut(&Layer) -> Result<Vec<u8>>,
        public: bool,
        ready: impl Fn(usize, Option<&Arc<Session>>),
    ) -> Result<()> {
        ensure!(
            tokio::runtime::Handle::try_current().is_err(),
            "Use a dedicated seeding worker"
        );
        settings.validate()?;
        upload_limit(upload_bps.load(Ordering::Relaxed))?;
        active(control.cancel)?;
        let limit = usize::from(settings.max_torrent_connections);
        let mut candidates = Vec::new();
        let mut checked = 0;
        let total = self.catalog().available().len();
        for group in self.catalog().group(self.catalog().available())? {
            active(control.cancel)?;
            let metadata = source(group.layer)?;
            let endpoint = validate_layer(&metadata, &group, Visibility::Public)?
                .tracker
                .context("Missing public seed tracker")?;
            let progress = Control {
                cancel: control.cancel,
                progress: &|n, _| (control.progress)(checked + n, total),
            };
            let validated = seed_storage::validate(root, &group.files, &progress)?;
            active(control.cancel)?;
            checked += group.files.len();
            (control.progress)(checked, total);
            if let Some(storage) = validated {
                candidates.push(Candidate {
                    endpoint,
                    metadata,
                    storage,
                });
                if candidates.len() == limit {
                    break;
                }
            }
        }
        active(control.cancel)?;
        if candidates.is_empty() {
            ready(0, None);
            return Ok(());
        }
        let _session = crate::layers::peer_session(control)?;
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
            .block_on(serve(candidates, limit, public, upload_bps, control, ready))
    }
}

fn upload_limit(bytes: u32) -> Result<Option<NonZeroU32>> {
    if bytes == 0 {
        return Ok(None);
    }
    // librqbit requests a whole block from governor in one operation.
    // A bucket smaller than 16 KiB would stop the upload scheduler.
    ensure!(
        (MIN_UPLOAD_KB_PER_SEC * 1000..=MAX_UPLOAD_KB_PER_SEC * 1000).contains(&bytes),
        "Invalid seeding upload limit"
    );
    // governor truncates the per-byte interval to whole nanoseconds. Round
    // that interval up instead so the sustained rate cannot exceed the cap.
    const SECOND_NS: u32 = 1_000_000_000;
    Ok(NonZeroU32::new(SECOND_NS / SECOND_NS.div_ceil(bytes)))
}

fn options(
    peer: Id20,
    public: bool,
    limit: usize,
    upload_bps: Option<NonZeroU32>,
) -> SessionOptions {
    let addr = if public {
        Ipv4Addr::UNSPECIFIED
    } else {
        Ipv4Addr::LOCALHOST
    };
    SessionOptions {
        peer_id: Some(peer),
        disable_upload: false,
        // One shared bucket for every torrent and peer. Up to one second
        // of payload can burst immediately at startup or after an idle spell.
        ratelimits: LimitsConfig {
            upload_bps,
            download_bps: None,
        },
        disable_trackers: true, // HTTPS tracker is handled separately below.
        disable_local_service_discovery: true,
        ipv4_only: true,
        listen: Some(ListenerOptions {
            mode: ListenerMode::TcpOnly,
            listen_addr: (addr, 0).into(),
            // Only the opted-in seed session has a public TCP listener.
            // Its short router lease expires when the worker stops renewing it.
            enable_upnp_port_forwarding: public,
            ipv4_only: true,
            max_pending_incoming_handshake_checks: limit.min(32),
            ..Default::default()
        }),
        dht: public.then(|| DhtSessionConfig {
            persistence: None,
            ..Default::default()
        }),
        ..Default::default()
    }
}

async fn serve(
    candidates: Vec<Candidate>,
    limit: usize,
    public: bool,
    upload_bps: &AtomicU32,
    control: &Control<'_>,
    ready: impl Fn(usize, Option<&Arc<Session>>),
) -> Result<()> {
    let peer = generate_peer_id(b"-EQ0001-");
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .user_agent("eq-launcher/1")
        .build()?;
    // This nominal output folder is never used. Every addition has its own
    // mandatory read-only backend. No persistence or resume files.
    let rate = || upload_limit(upload_bps.load(Ordering::Relaxed));
    let session =
        Session::new_with_opts(std::env::temp_dir(), options(peer, public, limit, rate()?)).await?;
    let refresh_rate = || -> Result<()> {
        let next = rate()?;
        // Even an identical set would replace the bucket with a full one.
        if session.ratelimits.get_upload_bps() != next {
            session.ratelimits.set_upload_bps(next);
        }
        Ok(())
    };
    let mut announces = JoinSet::new();
    let mut live = Vec::new();
    let port = session.listen_addr().map(|a| a.port()).unwrap_or(0);
    let result: Result<()> = async {
        ensure!(port != 0 && port != 4240, "Unavailable seed port");
        let count = candidates.len();
        let mut verified = Vec::with_capacity(count);
        for (i, candidate) in candidates.into_iter().enumerate() {
            active(control.cancel)?;
            // A failed initial piece read is normally interpreted as missing
            // data by librqbit. Never allow a partial torrent to go live.
            let opts = AddTorrentOptions {
                paused: true,
                disable_trackers: true,
                peer_limit: Some(limit / count + usize::from(i < limit % count)),
                storage_factory: Some(candidate.storage.clone().boxed()),
                ..Default::default()
            };
            let handle = session
                .add_torrent(AddTorrent::from_bytes(candidate.metadata), Some(opts))
                .await?
                .into_handle()
                .context("Missing paused seed")?;
            loop {
                active(control.cancel)?;
                if let Ok(result) = timeout(POLL, handle.wait_until_initialized()).await {
                    result?;
                    break;
                }
            }
            let stats = handle.stats();
            ensure!(
                !candidate.storage.failed()
                    && handle.is_paused()
                    && stats.finished
                    && stats.progress_bytes == stats.total_bytes,
                "Seed data changed or disagrees with the published torrent"
            );
            verified.push((handle, candidate.storage, candidate.endpoint));
        }
        refresh_rate()?;
        for (handle, storage, endpoint) in verified {
            active(control.cancel)?;
            session.unpause(&handle).await?;
            if public {
                let tracker = Tracker {
                    endpoint,
                    client: client.clone(),
                    peer,
                    port,
                    hash: handle.info_hash(),
                };
                announces.spawn(tracker.clone().periodic(handle.clone()));
                live.push((handle, storage, Some(tracker)));
            } else {
                live.push((handle, storage, None));
            }
        }
        active(control.cancel)?;
        ready(live.len(), Some(&session));
        while !control.cancel.load(Ordering::Relaxed) {
            refresh_rate()?;
            ensure!(
                live.iter()
                    .all(|(h, storage, _)| !storage.failed() && h.live().is_some()),
                "Seeding session interrupted"
            );
            sleep(POLL).await;
        }
        Ok(())
    }
    .await;
    announces.shutdown().await;
    // Stop all uploads before waiting for tracker cleanup. Send all stopped
    // events concurrently with a single deadline even for many layers.
    for (handle, _, tracker) in live {
        let uploaded = handle.stats().uploaded_bytes;
        let _ = session.pause(&handle).await;
        if let Some(tracker) = tracker {
            announces.spawn(async move {
                let _ = tracker.send(uploaded, Event::Stopped).await;
            });
        }
    }
    session.stop().await;
    let _ = timeout(Duration::from_secs(1), async {
        while announces.join_next().await.is_some() {}
    })
    .await;
    result
}

#[derive(Clone)]
struct Tracker {
    endpoint: String,
    client: reqwest::Client,
    peer: Id20,
    port: u16,
    hash: Id20,
}

#[derive(Clone, Copy)]
enum Event {
    Started,
    Update,
    Stopped,
}

#[derive(Deserialize)]
struct Response {
    interval: u64,
    #[serde(rename = "min interval")]
    minimum: Option<u64>,
    #[serde(rename = "failure reason", default)]
    failure: Option<serde::de::IgnoredAny>,
}

fn interval(body: &[u8]) -> Result<Duration> {
    let reply: Response = librqbit_bencode::from_bytes(body)
        .map_err(|_| anyhow::anyhow!("Invalid seed tracker response"))?;
    ensure!(
        reply.failure.is_none() && reply.interval > 0,
        "Seed tracker refused the request"
    );
    Ok(Duration::from_secs(
        reply
            .interval
            .max(reply.minimum.unwrap_or(0))
            .clamp(30, 86400),
    ))
}

impl Tracker {
    fn url(&self, uploaded: u64, event: Event) -> String {
        fn encode(id: Id20) -> String {
            let mut encoded = String::new();
            for b in id.0 {
                write!(encoded, "%{b:02X}").expect("writing to a String");
            }
            encoded
        }
        let event = match event {
            Event::Started => "&event=started",
            Event::Update => "",
            Event::Stopped => "&event=stopped",
        };
        format!(
            "{}?info_hash={}&peer_id={}&port={}{event}&uploaded={uploaded}&downloaded=0&left=0&compact=1&numwant=0",
            self.endpoint,
            encode(self.hash),
            encode(self.peer),
            self.port
        )
    }

    async fn send(&self, uploaded: u64, event: Event) -> Result<Duration> {
        let mut reply = self.client.get(self.url(uploaded, event)).send().await?;
        ensure!(
            reply.status() == reqwest::StatusCode::OK,
            "Seed tracker unavailable"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = reply.chunk().await? {
            ensure!(
                chunk.len() <= 65536 - bytes.len(),
                "Oversized seed tracker response"
            );
            bytes.extend_from_slice(&chunk);
        }
        interval(&bytes)
    }

    async fn periodic(self, handle: Arc<ManagedTorrent>) {
        let mut event = Event::Started;
        loop {
            // Fall back to DHT on tracker errors. Never log full announce URLs.
            let wait = match self.send(handle.stats().uploaded_bytes, event).await {
                Ok(wait) => {
                    event = Event::Update;
                    wait
                }
                Err(_) => Duration::from_secs(60),
            };
            sleep(wait).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};
    use std::{
        fs,
        io::{Read, Write},
        net::TcpStream,
        sync::atomic::AtomicBool,
        thread,
    };

    const ENDPOINT: &str = "https://tracker.example.org/announce";
    const BYTES: &[u8] = b"seed";
    fn digest(data: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        seed_storage::hex(&Sha256::digest(data))
    }

    fn layer(id: &str, name: &str, bytes: &[u8], piece: &[u8]) -> (String, Vec<u8>, [u8; 20]) {
        let mut info = format!("d5:filesld6:lengthi{}e4:pathl{}:{name}eee4:name9:eq-repair12:piece lengthi16384e6:pieces20:", bytes.len(), name.len()).into_bytes();
        info.extend_from_slice(&Sha1::digest(piece));
        info.push(b'e');
        let hash = Sha1::digest(&info);
        let mut data = format!("d8:announce{}:", ENDPOINT.len()).into_bytes();
        data.extend_from_slice(ENDPOINT.as_bytes());
        data.extend_from_slice(b"4:info");
        data.extend_from_slice(&info);
        data.push(b'e');
        let description = format!(
            r#"{{"id":"{id}","version":"1",
            "torrent":"{id}.torrent","sha256":"{}","infohash":"{hash:x}",
            "files":[{{"path":"{name}","size":{},"sha256":"{}","kind":"required","component":"{id}"}}]}}"#,
            digest(&data),
            bytes.len(),
            digest(bytes)
        );
        (description, data, hash.into())
    }

    fn fixture(piece: &[u8]) -> Result<(Release, Vec<u8>, [u8; 20])> {
        let (layer, data, hash) = layer("base", "a.dat", BYTES, piece);
        let doc = format!(r#"{{"schema":1,"layers":[{layer}]}}"#);
        Ok((
            Release::authenticate(doc.as_bytes(), &digest(doc.as_bytes()))?,
            data,
            hash,
        ))
    }

    fn connect(port: u16, hash: [u8; 20], id: u8) -> Result<TcpStream> {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut hs = [0; 68];
        hs[..20].copy_from_slice(b"\x13BitTorrent protocol");
        hs[28..48].copy_from_slice(&hash);
        hs[48..].fill(id);
        socket.write_all(&hs)?;
        Ok(socket)
    }

    fn closed(socket: &mut TcpStream) -> Result<()> {
        use std::io::ErrorKind;
        match socket.read(&mut [0; 1]) {
            Ok(0) => Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e.into()),
            Ok(_) => anyhow::bail!("Unexpected data on rejected or stopped connection"),
        }
    }

    fn requester(port: u16, hash: [u8; 20], id: u8) -> Result<TcpStream> {
        let mut socket = connect(port, hash, id)?;
        let mut hs = [0; 68];
        socket.read_exact(&mut hs)?;
        ensure!(hs[28..48] == hash, "Wrong layer");
        // We have no pieces. Express interest, wait for the verified bitfield
        // and unchoke before measuring the upload.
        socket.write_all(&[0, 0, 0, 2, 5, 0, 0, 0, 0, 1, 2])?;
        let mut have = false;
        for _ in 0..8 {
            let mut len = [0; 4];
            socket.read_exact(&mut len)?;
            let size = u32::from_be_bytes(len) as usize;
            ensure!((1..=1024).contains(&size), "Unexpected frame size");
            let mut frame = vec![0; size];
            socket.read_exact(&mut frame)?;
            match frame[0] {
                5 => have = frame.get(1).is_some_and(|byte| byte & 0x80 != 0),
                1 => {
                    ensure!(have, "Missing bitfield");
                    return Ok(socket);
                }
                6 => anyhow::bail!("Seeder requested a download"),
                _ => {}
            }
        }
        anyhow::bail!("No unchoke received")
    }

    fn request(socket: &mut TcpStream, size: u32) -> Result<()> {
        let mut frame = [0u8; 17];
        frame[3] = 13;
        frame[4] = 6;
        frame[13..].copy_from_slice(&size.to_be_bytes());
        socket.write_all(&frame)?;
        Ok(())
    }

    fn receive(socket: &mut TcpStream, expected: &[u8]) -> Result<()> {
        let mut frame = vec![0; 13 + expected.len()];
        socket.read_exact(&mut frame)?;
        ensure!(
            frame[..4] == (9 + expected.len() as u32).to_be_bytes()
                && frame[4] == 7
                && frame[5..13] == [0; 8]
                && &frame[13..] == expected,
            "Unexpected piece response"
        );
        Ok(())
    }

    fn fetch(port: u16, hash: [u8; 20], edit: Option<&Path>) -> Result<TcpStream> {
        let mut socket = requester(port, hash, 42)?;
        if let Some(path) = edit {
            fs::write(path, b"edit")?;
        }
        request(&mut socket, BYTES.len() as u32)?;
        if edit.is_some() {
            // No part of the modified block may reach the wire.
            closed(&mut socket)?;
            return Ok(socket);
        }
        receive(&mut socket, BYTES)?;
        // Keep our existing requester connected. A second
        // TCP handshake may be accepted for inspection, but with
        // one peer slot it must never get a protocol response.
        closed(&mut connect(port, hash, 43)?)?;
        // A download sharing this launcher's peer cap cannot
        // open another session until the seeder exits.
        crate::tests::outbound_waits_for_seeder()?;
        socket.set_nonblocking(true)?;
        let pending = socket.peek(&mut [0; 1]);
        socket.set_nonblocking(false)?;
        ensure!(
            pending.is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock),
            "Active requester disconnected before opt-out"
        );
        Ok(socket)
    }

    #[test]
    fn upload_cap_bounds_and_governor_precision() -> Result<()> {
        assert_eq!(upload_limit(0)?, None);
        assert!(upload_limit(MIN_UPLOAD_KB_PER_SEC * 1000 - 1).is_err());
        assert!(upload_limit(MAX_UPLOAD_KB_PER_SEC * 1000 + 1).is_err());
        for kb in [
            MIN_UPLOAD_KB_PER_SEC,
            500,
            MAX_UPLOAD_KB_PER_SEC - 1,
            MAX_UPLOAD_KB_PER_SEC,
        ] {
            let cap = kb * 1000;
            let configured = upload_limit(cap)?.unwrap().get();
            assert!(configured >= librqbit_core::constants::CHUNK_SIZE);
            let interval = 1_000_000_000 / configured;
            assert!(u64::from(interval) * u64::from(cap) >= 1_000_000_000);
        }
        Ok(())
    }

    #[test]
    fn live_upload_limit_is_shared_across_two_loopback_layers() -> Result<()> {
        use librqbit_core::constants::CHUNK_SIZE;
        let dir = tempfile::tempdir()?;
        let a = vec![1; CHUNK_SIZE as usize];
        let b = vec![2; CHUNK_SIZE as usize];
        fs::write(dir.path().join("a.dat"), &a)?;
        fs::write(dir.path().join("b.dat"), &b)?;
        let (first, data_a, hash_a) = layer("base", "a.dat", &a, &a);
        let (second, data_b, hash_b) = layer("extra", "b.dat", &b, &b);
        let doc = format!(r#"{{"schema":1,"layers":[{first},{second}]}}"#);
        let release = Release::authenticate(doc.as_bytes(), &digest(doc.as_bytes()))?;
        let cancel = AtomicBool::new(false);
        let rate = AtomicU32::new(0);
        let settings = Settings {
            max_torrent_connections: 2,
            max_upload_kb_per_sec: 0,
            ..Settings::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        thread::scope(|scope| -> Result<()> {
            let worker = scope.spawn(|| {
                let control = Control {
                    cancel: &cancel,
                    progress: &|_, _| {},
                };
                release.run_seed(
                    dir.path(),
                    (settings, &rate),
                    &control,
                    |layer| {
                        Ok(if layer.id() == "base" {
                            data_a.clone()
                        } else {
                            data_b.clone()
                        })
                    },
                    false,
                    move |count, session| {
                        let _ = tx.send((count, session.cloned()));
                    },
                )
            });
            let result = (|| -> Result<()> {
                let (count, session) = rx.recv_timeout(Duration::from_secs(20))?;
                ensure!(count == 2, "Expected both seed layers");
                let session = session.context("Missing seed session")?;
                let port = session.listen_addr().context("Missing listener")?.port();
                let mut one = requester(port, hash_a, 42)?;
                let mut two = requester(port, hash_b, 43)?;
                // Lower the cap without dropping either connected peer. Each
                // request fits in a fresh 17 kB bucket, but together the two
                // 16 KiB blocks need another 15,768 bytes (~928 ms).
                rate.store(17_000, Ordering::Relaxed);
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while session.ratelimits.get_upload_bps() != upload_limit(17_000)? {
                    ensure!(
                        std::time::Instant::now() < deadline,
                        "Upload cap never applied"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                let start = std::time::Instant::now();
                request(&mut one, CHUNK_SIZE)?;
                request(&mut two, CHUNK_SIZE)?;
                receive(&mut one, &a)?;
                receive(&mut two, &b)?;
                let elapsed = start.elapsed();
                ensure!(
                    elapsed >= Duration::from_millis(850),
                    "Uncapped burst across layers in {elapsed:?}"
                );
                Ok(())
            })();
            cancel.store(true, Ordering::Relaxed);
            worker.join().unwrap()?;
            result
        })
    }

    #[test]
    fn one_inbound_slot_and_opt_out_disconnects_active_requester() -> Result<()> {
        active_requester(false)
    }

    #[test]
    fn same_length_edit_after_unchoke_disconnects_requester_without_sending() -> Result<()> {
        active_requester(true)
    }

    fn active_requester(edit: bool) -> Result<()> {
        let (release, metadata, hash) = fixture(BYTES)?;
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("a.dat"), BYTES)?;
        fs::write(dir.path().join("user.ini"), b"private")?;
        let cancel = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        thread::scope(|scope| -> Result<()> {
            let worker = scope.spawn(|| {
                let control = Control {
                    cancel: &cancel,
                    progress: &|_, _| {},
                };
                release.run_seed(
                    dir.path(),
                    (
                        Settings {
                            max_torrent_connections: 1,
                            ..Settings::default()
                        },
                        &AtomicU32::new(0),
                    ),
                    &control,
                    |_| Ok(metadata.clone()),
                    false,
                    move |count, session| {
                        let port = session
                            .and_then(|s| s.listen_addr())
                            .map_or(0, |a| a.port());
                        tx.send((count, port)).unwrap();
                    },
                )
            });
            let endpoint = rx.recv_timeout(Duration::from_secs(10));
            let result = match endpoint {
                Ok((1, port)) => fetch(
                    port,
                    hash,
                    edit.then(|| dir.path().join("a.dat")).as_deref(),
                )
                .map(|socket| (port, socket)),
                _ => Err(anyhow::anyhow!("No ready layer")),
            };
            if edit && result.is_ok() {
                let start = std::time::Instant::now();
                while !worker.is_finished() && start.elapsed() < Duration::from_secs(4) {
                    thread::sleep(Duration::from_millis(25));
                }
            }
            cancel.store(true, Ordering::Relaxed);
            let outcome = worker.join().unwrap();
            let (port, mut requester) = result?;
            if edit {
                assert!(
                    outcome
                        .unwrap_err()
                        .to_string()
                        .contains("Seeding session interrupted")
                );
            } else {
                outcome?;
                closed(&mut requester)?;
            }
            assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
            Ok(())
        })?;
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        assert_eq!(
            fs::read(dir.path().join("a.dat"))?,
            if edit { b"edit" } else { BYTES }
        );
        assert_eq!(fs::read(dir.path().join("user.ini"))?, b"private");
        Ok(())
    }

    #[test]
    fn no_unverified_layers_or_download_fallback() -> Result<()> {
        let (release, metadata, _) = fixture(b"nope")?;
        let dir = tempfile::tempdir()?;
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|_, _| {},
        };
        let ready = std::cell::Cell::new(None);
        let run = || {
            release.run_seed(
                dir.path(),
                (Settings::default(), &AtomicU32::new(0)),
                &control,
                |_| Ok(metadata.clone()),
                false,
                |count, _| {
                    ready.set(Some(count));
                    if count > 0 {
                        cancel.store(true, Ordering::Relaxed);
                    }
                },
            )
        };
        run()?;
        assert_eq!(ready.take(), Some(0));
        fs::write(dir.path().join("a.dat"), b"edit")?;
        run()?;
        assert_eq!(ready.take(), Some(0));
        fs::write(dir.path().join("a.dat"), BYTES)?;
        // Correct SHA-256 and authenticated torrent, but inconsistent piece.
        assert!(run().is_err());
        assert!(ready.take().is_none());
        assert_eq!(fs::read(dir.path().join("a.dat"))?, BYTES);
        cancel.store(true, Ordering::Relaxed);
        release.seed_public(
            dir.path(),
            Settings::default(),
            &AtomicU32::new(0),
            &control,
            |_| unreachable!(),
            |_| unreachable!(),
        )?;
        Ok(())
    }

    #[test]
    fn seed_options_and_periodic_announces() -> Result<()> {
        let peer = Id20::new([2; 20]);
        let rate = Settings::default().upload_bytes_per_second()?;
        let opts = options(peer, true, 7, rate);
        assert_eq!(opts.ratelimits.upload_bps, NonZeroU32::new(500_000));
        assert_eq!(opts.ratelimits.download_bps, None);
        assert!(
            opts.disable_trackers && !opts.disable_upload && opts.disable_local_service_discovery
        );
        assert!(opts.persistence.is_none() && opts.dht.unwrap().persistence.is_none());
        let listen = opts.listen.unwrap();
        assert!(listen.enable_upnp_port_forwarding);
        let local = options(peer, false, 7, None);
        assert_eq!(local.ratelimits.upload_bps, None);
        let local = local.listen.unwrap();
        assert!(local.listen_addr.ip().is_loopback());
        assert!(!local.enable_upnp_port_forwarding);
        assert_eq!(listen.listen_addr.port(), 0);
        assert_eq!(listen.max_pending_incoming_handshake_checks, 7);
        let tracker = Tracker {
            endpoint: ENDPOINT.to_owned(),
            client: reqwest::Client::builder().build()?,
            hash: Id20::new([0xff; 20]),
            port: 55003,
            peer,
        };
        let started = tracker.url(0, Event::Started);
        assert!(started.starts_with("https://tracker.example.org/announce?info_hash=%FF"));
        assert!(started.contains("&port=55003&event=started&uploaded=0&downloaded=0&left=0"));
        assert_eq!(
            tracker.url(123, Event::Update),
            started.replace("&event=started&uploaded=0", "&uploaded=123")
        );
        assert_eq!(
            tracker.url(123, Event::Stopped),
            started.replace("&event=started&uploaded=0", "&event=stopped&uploaded=123")
        );
        assert_eq!(interval(b"d8:intervali900ee")?, Duration::from_secs(900));
        assert_eq!(
            interval(b"d8:intervali90e12:min intervali120ee")?,
            Duration::from_secs(120)
        );
        assert!(interval(b"d14:failure reason3:bad8:intervali90ee").is_err());
        Ok(())
    }
}
