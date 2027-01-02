//! Authenticate a release before preview. Only prepare a download on a
//! synchronous worker after explicit approval of the resulting plan.
use crate::{
    Limits, Selection, Visibility, active, check_sources, check_stage, options, receive, select_for,
};
use anyhow::{Context, Result, ensure};
use eq_install::{
    Control, Entry,
    repair::{
        self,
        torrent::{
            self,
            catalog::{self, Catalog, Group, Layer},
        },
    },
    transfers::Settings,
};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fmt::Write, net::SocketAddr, path::Path};

mod resume;

/// Immutable, already loaded metainfo. Private transfers require IPv4
/// loopback peers. Public transfers accept optional caller-approved IPv4
/// peers (including LAN seeds) in addition to public discovery.
pub struct Source<'a> {
    pub metainfo: &'a [u8],
    pub peers: &'a [SocketAddr],
}

/// An inventory read from bytes authenticated against a caller-trusted pin.
pub struct Release(Catalog);

/// Peer limits are for the whole launcher. A download must wait for the
/// previous seed session to finish shutting down, even on a folder switch.
pub(crate) fn peer_session(control: &Control<'_>) -> Result<std::sync::MutexGuard<'static, ()>> {
    use std::sync::{Mutex, TryLockError};
    static SESSION: Mutex<()> = Mutex::new(());
    loop {
        active(control.cancel)?;
        match SESSION.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(25))
            }
            Err(TryLockError::Poisoned(_)) => {
                anyhow::bail!("Previous peer session failed. Restart the launcher.")
            }
        }
    }
}

pub(crate) fn validate_layer(
    data: &[u8],
    group: &Group<'_>,
    visibility: Visibility,
) -> Result<Selection> {
    group.layer.verify(data)?;
    let selection = select_for(data, &group.requests(), visibility)?;
    ensure!(
        selection.infohash.as_string() == group.layer.infohash(),
        "Layer infohash mismatch"
    );
    ensure!(
        selection.file_count == group.files.len(),
        "Unlisted torrent files"
    );
    ensure!(
        group.files.iter().enumerate().all(|(id, file)| {
            selection
                .paths
                .get(&id)
                .is_some_and(|path| path == std::path::Path::new(&file.path))
        }),
        "Torrent file order differs from catalog"
    );
    Ok(selection)
}

/// Keeps the private temporary donor alive for a separate [repair::apply].
/// Dropping this value discards the staged files.
pub struct Verified {
    plan: repair::Plan,
    _stage: torrent::Stage,
}

impl Verified {
    pub fn plan(&self) -> &repair::Plan {
        &self.plan
    }

    fn finish(
        approved: &torrent::Plan,
        stage: torrent::Stage,
        control: &Control<'_>,
        finish_stage: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Self> {
        active(control.cancel)?;
        finish_stage(stage.path())?;
        // Check the complete reviewed set together. Donor verification reports
        // file counts, which must not be mixed with download bytes.
        let verify = Control {
            cancel: control.cancel,
            progress: &|_, _| {},
        };
        let plan = torrent::staged(approved, stage.path(), &verify)?;
        active(control.cancel)?;
        Ok(Self {
            plan,
            _stage: stage,
        })
    }
}

impl Release {
    pub fn from_signed(data: &eq_install::trust::data::Release) -> Self {
        Self(data.layers().clone())
    }
    /// Offline publication check with an independently supplied catalog pin.
    pub fn published(manifest: &[u8], bytes: &[u8], pin: &str) -> Result<Self> {
        Self::verify_pin(bytes, pin)?;
        let doc = eq_install::manifest::Parsed::parse(manifest)?;
        Ok(Self(catalog::published(&doc, bytes)?))
    }

    /// Supply a trusted lower-case SHA-256 hex string from outside the
    /// distribution channel. A sidecar beside the catalog does not suffice.
    pub fn authenticate(bytes: &[u8], pin: &str) -> Result<Self> {
        Self::verify_pin(bytes, pin)?;
        Ok(Self(catalog::parse(bytes)?))
    }

    fn verify_pin(bytes: &[u8], pin: &str) -> Result<()> {
        ensure!(bytes.len() <= 16 << 20, "Oversized repair catalog");
        let mut actual = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            write!(actual, "{byte:02x}")?;
        }
        ensure!(actual == pin, "Catalog SHA-256 mismatch");
        Ok(())
    }

    /// Pass its available entries to [torrent::preview] before approval.
    pub fn catalog(&self) -> &Catalog {
        &self.0
    }

    /// Verify private membership with the same parser used for transfer.
    /// This operation does not open a session or contact any peers.
    pub fn verify_files(&self, read: impl FnMut(&Layer) -> Result<Vec<u8>>) -> Result<usize> {
        self.verify(Visibility::Private, read)
    }

    /// Check a wholly public catalog offline. This does not enable public
    /// transfers, tracker requests, peer discovery, or uploads.
    pub fn verify_public_files(
        &self,
        read: impl FnMut(&Layer) -> Result<Vec<u8>>,
    ) -> Result<usize> {
        self.verify(Visibility::Public, read)
    }

    fn verify(
        &self,
        visibility: Visibility,
        mut read: impl FnMut(&Layer) -> Result<Vec<u8>>,
    ) -> Result<usize> {
        let mut count = 0;
        for group in self.0.group(self.0.available())? {
            let data = read(group.layer)?;
            let selection = validate_layer(&data, &group, visibility)?;
            count += selection.file_count;
        }
        Ok(count)
    }

    /// Resolve all approved layers from local memory. Every layer is
    /// authenticated and checked before the first connection. Report aggregate
    /// selected-byte progress (not wire traffic). A full progress bar precedes
    /// the final file checks. Only a successful return authorizes an apply.
    pub fn prepare<'a>(
        &self,
        approved: &torrent::Plan,
        settings: Settings,
        control: &Control<'_>,
        source: impl FnMut(&Layer) -> Result<Source<'a>>,
    ) -> Result<Verified> {
        self.prepare_with(
            approved,
            approved.additions(),
            settings,
            control,
            source,
            |_| Ok(()),
        )
    }

    /// Loopback-only version of [Self::prepare_public_with].
    pub fn prepare_with<'a>(
        &self,
        approved: &torrent::Plan,
        torrent_files: &[Entry],
        settings: Settings,
        control: &Control<'_>,
        source: impl FnMut(&Layer) -> Result<Source<'a>>,
        finish_stage: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Verified> {
        let stage = self.stage(
            Visibility::Private,
            approved,
            (torrent_files, None),
            settings,
            control,
            source,
        )?;
        Verified::finish(approved, stage, control, finish_stage)
    }

    /// Download approved missing files from a public release. Obtain explicit
    /// consent to share the peer IP and layer infohash with the HTTPS project
    /// tracker, DHT and public swarm. Public metadata and peer exchange remain
    /// enabled. No inbound file listener, file uploads, seeding or auto-apply.
    pub fn prepare_public<'a>(
        &self,
        approved: &torrent::Plan,
        settings: Settings,
        control: &Control<'_>,
        source: impl FnMut(&Layer) -> Result<Source<'a>>,
    ) -> Result<Verified> {
        self.prepare_public_with(
            approved,
            approved.additions(),
            settings,
            control,
            source,
            |_| Ok(()),
        )
    }

    /// As [Self::prepare_public], but count and transfer only the approved
    /// torrent subset. After transfer, the caller stages the remaining files
    /// in the same private folder. No partial result can be applied.
    pub fn prepare_public_with<'a>(
        &self,
        approved: &torrent::Plan,
        torrent_files: &[Entry],
        settings: Settings,
        control: &Control<'_>,
        source: impl FnMut(&Layer) -> Result<Source<'a>>,
        finish_stage: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Verified> {
        let stage = self.stage(
            Visibility::Public,
            approved,
            (torrent_files, None),
            settings,
            control,
            source,
        )?;
        Verified::finish(approved, stage, control, finish_stage)
    }

    /// Complete a private stage already populated by the approved HTTPS
    /// downloads. Check the exact partition before opening a peer session.
    pub fn prepare_public_remaining<'a>(
        &self,
        approved: &torrent::Plan,
        stage: torrent::Stage,
        torrent_files: &[Entry],
        settings: Settings,
        control: &Control<'_>,
        source: impl FnMut(&Layer) -> Result<Source<'a>>,
    ) -> Result<Verified> {
        let stage = self.stage(
            Visibility::Public,
            approved,
            (torrent_files, Some(stage)),
            settings,
            control,
            source,
        )?;
        Verified::finish(approved, stage, control, |_| Ok(()))
    }

    fn stage<'a>(
        &self,
        visibility: Visibility,
        approved: &torrent::Plan,
        (torrent_files, prior): (&[Entry], Option<torrent::Stage>),
        settings: Settings,
        control: &Control<'_>,
        mut source: impl FnMut(&Layer) -> Result<Source<'a>>,
    ) -> Result<torrent::Stage> {
        active(control.cancel)?;
        settings.validate()?;
        let limits = Limits {
            max_connections: settings.max_torrent_connections,
            max_download_mb_per_sec: settings.max_download_mb_per_sec,
        };
        options(limits)?;
        // A catalog entry alone never authorizes a download. Validate the
        // subset before resolving any layer, creating a stage or opening peers.
        ensure!(!torrent_files.is_empty(), "No torrent files selected");
        let mut reviewed: HashMap<_, _> = approved
            .additions()
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();
        let mut total = 0usize;
        for entry in torrent_files {
            ensure!(
                reviewed.remove(entry.path.as_str()) == Some(entry),
                "Duplicate or unapproved torrent file"
            );
            total = total
                .checked_add(usize::try_from(entry.size)?)
                .context("Torrent size overflow")?;
        }
        let mut ready = Vec::new();
        let complete: HashMap<_, _> = self
            .0
            .group(self.0.available())?
            .into_iter()
            .map(|group| (group.layer.id(), group))
            .collect();
        for group in self.0.group(torrent_files)? {
            active(control.cancel)?;
            let input = source(group.layer)?;
            active(control.cancel)?;
            check_sources(input.peers, visibility)?;
            // Verify even the unrequested entries before any network traffic.
            // Only the approved subset is passed to storage and the engine.
            let all = &complete[group.layer.id()];
            let mut selection = validate_layer(input.metainfo, all, visibility)?;
            let mut wanted = group.files.iter().peekable();
            selection.total = 0;
            for (id, file) in all.files.iter().enumerate() {
                // Catalog::group checked size, kind and digest. An installed
                // inventory can assign the same bytes to a different component.
                if wanted.next_if(|next| next.path == file.path).is_some() {
                    selection.total += usize::try_from(file.size)?;
                } else {
                    selection.paths.remove(&id);
                    selection.sizes.remove(&id);
                }
            }
            ensure!(wanted.next().is_none(), "Inconsistent file selection");
            ready.push((group.layer.id(), input, selection, group.files));
        }

        // The full space check is conservative even with cached files.
        // Trust no state from a prior job until this release is approved.
        active(control.cancel)?;
        let (stage, outstanding) = if let Some(stage) = prior {
            approved.check_publisher_stage(stage.path(), torrent_files, control)?;
            (stage, torrent_files)
        } else {
            let stage = approved.create_stage()?;
            check_stage(stage.path())?;
            (stage, approved.additions())
        };
        let _session = peer_session(control)?;
        let cache = resume::Cache::open(approved.staging_parent())?;
        let mut offset = 0;
        let mut remaining = outstanding.iter().map(|file| file.path.as_str()).collect();
        for (layer, input, mut selection, files) in ready {
            active(control.cancel)?;
            let length = selection.total;
            cache.restore(&mut selection, &files, control)?;
            let restored = length - selection.total;
            approved.recheck_layer(&remaining)?;
            receive(
                input.metainfo,
                selection,
                input.peers,
                cache.path(),
                limits,
                control.cancel,
                &|done, _| (control.progress)(offset + restored + done, total),
            )
            .with_context(|| format!("Could not download layer {layer}"))?;
            offset += length;
            for file in files {
                remaining.remove(file.path.as_str());
            }
        }
        approved.prepare_torrent_slots(stage.path(), torrent_files, control)?;
        cache.finish(torrent_files, stage.path(), control)?;
        Ok(stage)
    }
}
