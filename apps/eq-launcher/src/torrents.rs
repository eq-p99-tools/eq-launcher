//! The authenticated manifest defines visible options. Catalog membership determines
//! which public swarms are needed, independently of the UI component names.
use crate::Catalog;
use anyhow::{Context, Result, ensure};
use eq_install::{
    Control, Selection,
    repair::{
        self,
        torrent::{self, remote::Source},
    },
    transfers::{self, Settings},
    trust::data,
};
use eq_torrent::layers::{self, Release};
use std::{net::SocketAddr, path::Path, sync::Arc};

pub const NAME: &str = "Zones & packs";

#[derive(Clone, Debug)]
pub enum Bundle {
    #[allow(dead_code, reason = "Synthetic data for offline tests")]
    Builtin {
        manifest: &'static [u8],
        pin: &'static str,
        files: &'static [(&'static str, &'static [u8])],
    },
    Signed(Arc<data::Release>),
}

// A private test build can reach its seed even when the router cannot
// reflect connections back to the seed's external address. Never accept
// LAN addresses supplied by downloaded metadata or the project tracker.
fn lan_peer(value: Option<&str>) -> Result<Option<SocketAddr>> {
    let Some(value) = value else { return Ok(None) };
    let addr: std::net::SocketAddrV4 = value.parse().context("Invalid LAN peer")?;
    ensure!(
        addr.ip().is_private() && addr.port() != 0,
        "Expected a private IPv4 peer and port"
    );
    Ok(Some(addr.into()))
}

#[derive(Debug)]
pub struct Preview {
    pub plan: torrent::Plan,
    pub layers: usize,
    pub downloads: Vec<(String, u64)>,
    pub settings: Settings,
    pub peer: Option<SocketAddr>,
    bundle: Bundle,
}

impl Bundle {
    #[cfg(test)]
    pub(crate) fn test_only() -> Self {
        Self::Builtin {
            manifest: include_bytes!("../../../fixtures/demo.json"),
            pin: "",
            files: &[],
        }
    }

    pub fn signed(release: data::Release) -> Self {
        Self::Signed(Arc::new(release))
    }

    pub fn revision_label(&self) -> Option<String> {
        let Self::Signed(release) = self else {
            return None;
        };
        let status = if release.is_cached() {
            "Cached"
        } else {
            "Verified"
        };
        Some(format!(
            "{status} v{} · {}",
            release.version(),
            release.revision()
        ))
    }

    pub fn warning(&self) -> Option<&str> {
        match self {
            Self::Builtin { .. } => None,
            Self::Signed(release) => release.warning(),
        }
    }

    pub fn seed(
        &self,
        root: &Path,
        settings: Settings,
        control: &Control<'_>,
        ready: impl Fn(usize),
    ) -> Result<()> {
        let release = self.release(control)?;
        let source = self.source();
        release.seed_public(
            root,
            settings,
            control,
            |layer| source.metainfo(layer, settings, control),
            ready,
        )
    }

    // Only the authenticated data channel can nominate
    // a package containing a DLL. Never use a local installation inventory.
    pub fn p99_release(&self) -> Result<Option<eq_install::manifest::P99Release>> {
        use eq_install::manifest;
        match self {
            Self::Builtin {
                manifest: bytes, ..
            } => manifest::p99_release(bytes),
            Self::Signed(release) => manifest::p99_release(release.manifest()),
        }
    }

    pub(super) fn manifest(&self) -> &[u8] {
        match self {
            Self::Builtin { manifest, .. } => manifest,
            Self::Signed(release) => release.manifest(),
        }
    }

    pub fn inventory(&self) -> Result<Catalog> {
        Catalog::load(self.manifest().to_vec(), NAME.into())
    }

    fn source(&self) -> Source {
        match self {
            Self::Builtin { files, .. } => Source::Bundled(files),
            Self::Signed(release) => release.source().clone(),
        }
    }

    // Always recheck the exact release associated with a preview. A newer
    // cache entry requires a new review, never silent substitution.
    pub fn recheck(&self, control: &Control<'_>) -> Result<()> {
        if let Self::Signed(release) = self {
            release.recheck(control)?;
        }
        Ok(())
    }

    fn release(&self, control: &Control<'_>) -> Result<Release> {
        self.recheck(control)?;
        match self {
            Self::Builtin { pin, .. } => {
                let data = self.source().catalog(pin, Settings::default(), control)?;
                Release::authenticate(&data, pin)
            }
            Self::Signed(release) => {
                Release::authenticate(release.catalog(), release.catalog_sha256())
            }
        }
    }

    pub fn preview(
        &self,
        root: &Path,
        staging: &Path,
        selected: &Selection,
        control: &Control<'_>,
        include_damaged: bool,
    ) -> Result<Preview> {
        let release = self.release(control)?;
        let catalog = release.catalog();
        let previous = match self {
            Self::Signed(data) => data.previous_packs(),
            Self::Builtin { .. } => vec![],
        };
        let plan = torrent::preview_current(
            root,
            staging,
            selected,
            catalog.available(),
            control,
            crate::review::repair_config(
                crate::review::config_path(),
                include_damaged || !previous.is_empty(),
            )?
            .as_deref(),
            torrent::UpdateOptions {
                signed: match self {
                    Self::Signed(data) => Some(data),
                    Self::Builtin { .. } => None,
                },
                previous: &previous,
                include_damaged,
            },
        )?;
        let groups = catalog.group(plan.additions())?;
        let labels = eq_install::manifest::component_labels(self.manifest())?;
        let downloads = groups
            .iter()
            .map(|group| {
                let label = group
                    .files
                    .first()
                    .and_then(|file| labels.get(&file.component))
                    .map_or_else(|| group.layer.id().to_owned(), Clone::clone);
                (label, group.files.iter().map(|file| file.size).sum())
            })
            .collect();
        let mut settings = transfers::load(&eq_install::transfer_settings_path()?)?;
        // A saved HTTP limit can exceed the engine's 32-bit byte rate.
        settings.max_download_mb_per_sec =
            settings.max_download_mb_per_sec.min(u32::MAX / 1_000_000);
        Ok(Preview {
            plan,
            layers: groups.len(),
            downloads,
            settings,
            peer: lan_peer(option_env!("EQ_REPAIR_LAN_PEER"))?,
            bundle: self.clone(),
        })
    }
}

impl Preview {
    pub fn apply(&self, control: &Control<'_>) -> Result<usize> {
        let settings = self.settings;
        let peers = self.peer.as_slice();
        self.plan.recheck()?;
        let quiet = Control {
            cancel: control.cancel,
            progress: &|_, _| {},
        };
        let release = self.bundle.release(&quiet)?;
        let data = self.bundle.source().selected(
            release.catalog(),
            self.plan.additions(),
            settings,
            &quiet,
        )?;
        ensure!(data.len() == self.layers, "Layer selection changed");
        self.bundle.recheck(&quiet)?;
        let verified = release.prepare_public(&self.plan, settings, control, |layer| {
            Ok(layers::Source {
                metainfo: data.get(layer.id()).context("Missing torrent")?,
                peers,
            })
        })?;
        // A long transfer can outlive its signed authorization.
        self.bundle.recheck(&quiet)?;
        repair::apply(verified.plan(), control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eq_install::{State, scan};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn private_test_seed_is_opt_in_and_numeric() -> Result<()> {
        assert!(lan_peer(None)?.is_none());
        assert!(lan_peer(Some("192.168.1.2:51413"))?.is_some());
        for invalid in [
            "10.0.0.1:0",
            "127.0.0.1:51413",
            "example.org:51413",
            "[::1]:51413",
            "203.0.113.1:80",
        ] {
            assert!(lan_peer(Some(invalid)).is_err());
        }
        Ok(())
    }

    #[test]
    fn mismatched_catalog_stops_seeding_before_discovery() -> Result<()> {
        let bundle = Bundle::Builtin {
            manifest: include_bytes!("../../../fixtures/demo.json"),
            pin: "caa32be37f297407c5a8efba3696c397bef7819404398f8854d72d9273ccc903",
            files: &[("catalog.json", b"tampered")],
        };
        assert!(bundle.revision_label().is_none() && bundle.warning().is_none());
        let dir = tempfile::tempdir()?;
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let error = bundle
            .seed(dir.path(), Settings::default(), &control, |_| {
                panic!("Invalid metadata cannot start a swarm")
            })
            .unwrap_err();
        assert!(error.to_string().contains("SHA-256 mismatch"));
        assert!(dir.path().read_dir()?.next().is_none());
        Ok(())
    }

    #[test]
    fn preview_needs_confirmation_and_never_opens_peers() -> Result<()> {
        // No .torrent file is present, even though the selection has a match.
        const INDEX:&[u8]=br#"{"schema":1,"layers":[{"id":"base","version":"1","torrent":"base.torrent","sha256":"1111111111111111111111111111111111111111111111111111111111111111","infohash":"2222222222222222222222222222222222222222","files":[{"path":"classic.dat","component":"titanium","kind":"required","size":11,"sha256":"518e652f2e96cb49796457ebc8cfdc9e4f1fff2790162684c6d53465498dc1cd"}]}]}"#;
        let bundle = Bundle::Builtin {
            manifest: include_bytes!("../../../fixtures/demo.json"),
            pin: "caa32be37f297407c5a8efba3696c397bef7819404398f8854d72d9273ccc903",
            files: &[("catalog.json", INDEX)],
        };
        let dir = tempfile::tempdir()?;
        let mut app = crate::Launcher::new()?;
        app.enable_torrents(Some(bundle.clone()))?;
        app.set_inventory(dir.path());
        app.target = Some(dir.path().to_owned());
        app.start(crate::Request::PreviewTorrent(bundle));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.job.is_some() {
            ensure!(std::time::Instant::now() < deadline, "preview timed out");
            std::thread::sleep(std::time::Duration::from_millis(20));
            app.poll();
        }
        let preview = app
            .ready_torrent()
            .with_context(|| format!("Preview failed {:?}", app.error))?;
        assert_eq!(preview.downloads.len(), 1);
        assert_eq!(preview.downloads[0].1, 11);
        assert_eq!(preview.plan.additions().len(), 1);
        assert_eq!(preview.plan.unresolved().len(), 1);
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let error = preview.apply(&control).unwrap_err();
        assert!(error.to_string().contains("Missing bundled metadata"));
        app.answer_confirmation(true);
        assert!(app.job.is_none());
        app.request_confirmation();
        assert!(!app.confirming);
        app.answer_confirmation(false);
        assert!(app.ready_torrent().is_some() && app.job.is_none());
        assert!(dir.path().read_dir()?.next().is_none());
        app.set_inventory(dir.path());
        assert!(app.ready_torrent().is_none());
        Ok(())
    }

    fn live_data() -> Result<Bundle> {
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let release = data::refresh(&control)?;
        ensure!(
            !release.is_cached(),
            "Expected a live GitHub response: {:?}",
            release.warning()
        );
        Ok(Bundle::signed(release))
    }

    #[test]
    #[ignore = "Downloads the GitHub inventory and all torrent descriptors without contacting peers"]
    fn live_github_metadata() -> Result<()> {
        let bundle = live_data()?;
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let release = bundle.release(&control)?;
        let settings = transfers::load(&eq_install::transfer_settings_path()?)?;
        let source = bundle.source();
        let count =
            release.verify_public_files(|layer| source.metainfo(layer, settings, &control))?;
        eprintln!(
            "Verified {} files in {} layers. {:?}, {} choices, P99 {:?}",
            count,
            release
                .catalog()
                .group(release.catalog().available())?
                .len(),
            bundle.revision_label(),
            bundle.inventory()?.options.len(),
            bundle.p99_release()?.map(|r| r.version)
        );
        ensure!(count > 0, "Empty release");
        let again = live_data()?;
        assert_eq!(again.inventory()?.bytes, bundle.inventory()?.bytes);
        assert_eq!(
            data::cached(&control)?.manifest(),
            bundle.inventory()?.bytes
        );
        Ok(())
    }

    #[test]
    #[ignore = "Requires real HTTPS access to GitHub and the approved pack archives"]
    fn live_https_packs() -> Result<()> {
        let bundle = live_data()?;
        let mut inventory = bundle.inventory()?;
        for i in 0..inventory.options.len() {
            let enabled = inventory.options[i]
                .publisher
                .as_ref()
                .is_some_and(|p| p.downloadable());
            inventory.set_extra(i, enabled);
        }
        let selected = inventory.repair_selection()?;
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("game");
        let stage = dir.path().join("stage");
        std::fs::create_dir(&root)?;
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|n, t| {
                if n == t && t > 1_000_000 {
                    eprintln!("Downloaded {n} bytes");
                }
            },
        };
        let check =
            || crate::https_packs::preview(bundle.clone(), &root, &stage, &selected, &control);
        let preview = check()?;
        let count = preview.plan.additions().len();
        eprintln!(
            "Reviewing {} archives and {count} files",
            preview.downloads.len()
        );
        assert!(!preview.downloads.is_empty() && count > 0);
        assert!(
            preview.unresolved().is_empty(),
            "{:?}",
            preview.unresolved().first()
        );
        assert!(std::fs::read_dir(&root)?.next().is_none() && !stage.exists());
        assert_eq!(preview.apply(&control)?, count);
        let again = check()?;
        assert!(again.plan.additions().is_empty() && again.downloads.is_empty());
        assert!(
            again.unresolved().is_empty(),
            "{:?}",
            again.unresolved().first()
        );
        eprintln!("Verified {count} files and no repeat downloads");
        Ok(())
    }

    #[test]
    #[ignore = "operator-approved public swarm check on a disposable target"]
    fn live_bundle() -> Result<()> {
        let bundle = live_data()?;
        let mut inventory = bundle.inventory()?;
        for i in 0..inventory.options.len() {
            inventory.set_extra(i, true);
        }
        let mut selection = inventory.repair_selection()?;
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("empty");
        std::fs::create_dir(&target)?;
        let stage = dir.path().join("stage");
        let last = std::cell::Cell::new(0);
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|n, t| {
                if t > 100000 && (n >= last.get() + 100_000_000 || n == t) {
                    eprintln!("Transferred {n}/{t} bytes");
                    last.set(n);
                }
            },
        };
        let release = bundle.release(&control)?;
        let catalog = release.catalog();
        let groups = catalog.group(catalog.available())?;
        assert_eq!(selection.files.len(), catalog.available().len());
        catalog.group(&selection.files)?;
        if std::env::var_os("EQ_TEST_SAMPLE").is_some() {
            selection.files = groups
                .iter()
                .map(|group| {
                    group
                        .files
                        .iter()
                        .filter(|f| f.size > 0)
                        .min_by_key(|f| f.size)
                        .expect("nonempty torrent")
                        .clone()
                })
                .collect();
            selection.files.sort_by(|a, b| a.path.cmp(&b.path));
        }
        let mut preview = bundle.preview(&target, &stage, &selection, &control, false)?;
        assert_eq!(preview.layers, groups.len());
        assert_eq!(preview.plan.additions().len(), selection.files.len());
        assert!(preview.plan.unresolved().is_empty() && !stage.exists());
        eprintln!(
            "Approved {} torrents, {} files, {} bytes",
            preview.layers,
            selection.files.len(),
            preview.plan.bytes()
        );
        preview.settings.max_download_mb_per_sec = 60;
        let added = preview.apply(&control)?;
        assert_eq!(added, selection.files.len());
        assert!(stage.read_dir()?.next().is_none());
        let report = scan::inspect(&target, &selection, &control)?;
        assert_eq!(
            report
                .findings
                .iter()
                .filter(|f| f.state == State::Verified)
                .count(),
            added
        );
        eprintln!(
            "Verified {added} installed files across {} layers",
            preview.layers
        );
        let again = bundle.preview(&target, &stage, &selection, &control, false)?;
        assert!(again.plan.additions().is_empty() && again.plan.unresolved().is_empty());
        Ok(())
    }
}
