//! Independent, read-only startup checks. None owns the foreground job slot.
use crate::{
    Catalog, Launcher, back_to,
    job::{self, Downloads},
    signed_inventory::Pending,
    torrents::Bundle,
};
use anyhow::{Result, anyhow};
use eframe::egui;
use eq_install::{Control, manifest::P99Release, resources::Availability};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

type List = (Bundle, Catalog, Option<P99Release>, bool);
type Worker<T> = Option<thread::JoinHandle<T>>;

/// Follow the same catalog lifetime as the thumbnails. This worker fetches
/// HTTPS metadata only. Repair and sharing still own all peer connections.
pub(super) fn warm_descriptors(cancel: &Arc<AtomicBool>, bundle: Bundle) {
    let cancel = cancel.clone();
    let _ = thread::Builder::new()
        .name("torrent metadata".into())
        .spawn(move || -> Result<()> {
            let control = Control {
                cancel: &cancel,
                progress: &|_, _| {},
            };
            let release = bundle.release(&control)?;
            let settings = eq_install::transfers::load(&eq_install::transfer_settings_path()?)?;
            bundle
                .source()
                .prefetch(release.catalog(), settings, &control)
        });
}

#[derive(Default)]
pub(super) struct Loading {
    packs: Worker<Result<List>>,
    resources: Worker<Result<Option<Availability>>>,
    ma: Worker<bool>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn worker<T: Send + 'static>(
    cancel: &Arc<AtomicBool>,
    work: impl FnOnce(&Control<'_>) -> T + Send + 'static,
) -> thread::JoinHandle<T> {
    let cancel = cancel.clone();
    thread::spawn(move || {
        work(&Control {
            cancel: &cancel,
            progress: &|_, _| {},
        })
    })
}

fn ready<T>(worker: &mut Worker<T>) -> Option<thread::Result<T>> {
    if worker.as_ref()?.is_finished() {
        return Some(worker.take()?.join());
    }
    None
}

impl Loading {
    pub fn start() -> Self {
        let cancel = Arc::default();
        let packs = worker(&cancel, |control| {
            // Only an authenticated, unexpired cache may precede the online check.
            let cached = eq_install::trust::data::cached(control);
            let recheck = cached.is_ok();
            let bundle =
                Bundle::signed(cached.or_else(|_| eq_install::trust::data::refresh(control))?);
            // Parsing a large catalog is also work for the background thread.
            let (catalog, p99) = Catalog::load_with_release(
                bundle.manifest().to_vec(),
                crate::torrents::NAME.into(),
            )?;
            Ok((bundle, catalog, p99, recheck))
        });
        let resources = worker(&cancel, job::refresh_resources);
        let ma = worker(&cancel, |c| {
            eq_install::ma_update::refresh_availability(c).unwrap_or(false)
        });
        Self {
            packs: Some(packs),
            resources: Some(resources),
            ma: Some(ma),
            cancel,
        }
    }

    pub fn packs_pending(&self) -> bool {
        self.packs.is_some()
    }
    fn pending(&self) -> bool {
        self.packs_pending() || self.resources.is_some() || self.ma.is_some()
    }
}

impl Launcher {
    pub(super) fn poll_startup(&mut self, ctx: &egui::Context) {
        if self.closing || !self.loading.pending() {
            return;
        }
        if let Some(result) = ready(&mut self.loading.resources) {
            let result = result.unwrap_or_else(|_| Err(anyhow!("Download list check stopped")));
            let resources = match result {
                Ok(resources) => resources,
                Err(error) => {
                    self.inventory_error = Some(format!(
                        "Couldn’t verify the signed download list. Check your connection and system clock, then retry. {error:#}"
                    ));
                    None
                }
            };
            let downloads = Downloads::from_lists(self.session.downloads.ma, resources);
            self.session.set_downloads(downloads);
            if let Some(wizard) = &mut self.install {
                wizard.set_availability(downloads.archive, self.p99_release.clone());
            }
        }
        if let Some(result) = ready(&mut self.loading.ma) {
            self.session.checking_ma = false;
            self.session.set_downloads(Downloads {
                ma: result.unwrap_or(false),
                ..self.session.downloads
            });
            self.session.start_auto_update();
        }
        if let Some(result) = ready(&mut self.loading.packs) {
            let loaded = result
                .unwrap_or_else(|_| Err(anyhow!("File list check stopped")))
                .and_then(|(bundle, catalog, p99, recheck)| {
                    if recheck {
                        self.scan_refresh = Some(crate::Job::pack_list());
                    }
                    self.accept_inventory(bundle, catalog, p99, None)
                });
            if let Err(error) = loaded {
                self.finish_inventory(Pending::Files, Err(error), None, None);
            } else if self.files && self.session.visible && self.error.is_none() {
                self.enter_packs(true);
            }
        }
        if self.loading.pending() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// Only the destination that needs a pending list should wait. In particular,
    /// don't let the wizard default to local media before its sources arrive.
    pub(super) fn waiting_for_lists(&mut self, ui: &mut egui::Ui) -> bool {
        let message = if self.install.is_some()
            && (self.loading.packs_pending() || self.loading.resources.is_some())
        {
            "Loading installation options…"
        } else if self.files && self.loading.packs_pending() {
            "Loading files and packs…"
        } else {
            return false;
        };
        if back_to(
            ui,
            if self.session.visible {
                "Back to Play"
            } else {
                "Back"
            },
            true,
        ) {
            self.install = None;
            self.files = false;
        }
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(message);
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Instant};

    fn wait_for(app: &mut Launcher, done: impl Fn(&Launcher) -> bool) {
        let ctx = egui::Context::default();
        let start = Instant::now();
        while !done(app) {
            assert!(start.elapsed() < Duration::from_secs(5));
            app.poll_startup(&ctx);
            thread::yield_now();
        }
    }

    #[test]
    fn play_and_packs_do_not_wait_for_unrelated_feeds() -> Result<()> {
        let mut app = Launcher::new()?;
        let dir = tempfile::tempdir()?;
        app.session.resume(dir.path());
        let (tx, rx) = mpsc::channel();
        app.loading.ma = Some(thread::spawn(move || rx.recv().unwrap_or(false)));
        app.loading.packs = Some(thread::spawn(|| {
            let bundle = Bundle::test_only();
            let catalog = bundle.inventory()?;
            Ok((bundle, catalog, None, false))
        }));
        assert!(app.launch_available());
        assert!(app.job.is_none());
        assert!(app.health().contains("Loading"));
        app.open_files();
        wait_for(&mut app, |app| !app.loading.packs_pending());
        assert!(app.files && app.bundle.is_some() && app.job.is_none());
        assert!(app.loading.ma.is_some() && !app.session.downloads.ma);
        tx.send(false)?;
        wait_for(&mut app, |app| !app.loading.pending());
        assert!(app.inventory_error.is_none());
        Ok(())
    }

    #[test]
    fn failed_resource_list_shows_retry_and_a_clean_retry_restores_downloads() -> Result<()> {
        let mut app = Launcher::new()?;
        app.loading.resources = Some(thread::spawn(|| Err(anyhow!("offline resource list"))));
        app.loading.packs = Some(thread::spawn(|| {
            let bundle = Bundle::test_only();
            let catalog = bundle.inventory()?;
            Ok((bundle, catalog, None, false))
        }));
        app.loading.ma = Some(thread::spawn(|| false));
        wait_for(&mut app, |app| !app.loading.pending());
        assert!(app.inventory_error.is_some());
        assert!(app.bundle.is_some());
        assert!(!app.session.downloads.archive && !app.session.downloads.proxy);

        let ctx = egui::Context::default();
        crate::theme(&ctx);
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    crate::DEFAULT_SIZE,
                )),
                ..Default::default()
            },
            |ui| app.draw(ui),
        );
        output.textures_delta.clear();
        let retry = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "Retry file list" => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("Retry appears when only the resource list failed");
        let mut events = vec![egui::Event::PointerMoved(retry)];
        events.extend([true, false].map(|pressed| egui::Event::PointerButton {
            pos: retry,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }));
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    crate::DEFAULT_SIZE,
                )),
                events,
                ..Default::default()
            },
            |ui| app.draw(ui),
        );
        output.textures_delta.clear();
        assert!(app.job.is_some() && matches!(app.refresh, Some(Pending::Full { .. })));
        app.job = None;
        let pending = app.refresh.take().unwrap();
        app.finish_inventory(
            pending,
            Ok(Bundle::test_only()),
            Some(crate::job::Downloads {
                ma: false,
                proxy_listed: true,
                ninja_listed: false,
                proxy: true,
                ninjalooter: None,
                archive: true,
            }),
            None,
        );
        assert!(app.inventory_error.is_none());
        assert!(app.session.downloads.archive && app.session.downloads.proxy);
        Ok(())
    }

    #[test]
    fn failed_pack_refresh_preserves_available_utility_and_disc_options() -> Result<()> {
        let mut app = Launcher::new()?;
        app.loading.resources = Some(thread::spawn(|| {
            Ok(Some(Availability {
                archive: true,
                proxy_listed: true,
                proxy: true,
                ninja_listed: false,
                ninjalooter: None,
            }))
        }));
        app.loading.packs = Some(thread::spawn(|| Err(anyhow!("offline"))));
        wait_for(&mut app, |app| !app.loading.pending());
        assert!(app.inventory_error.is_some() && app.bundle.is_none());
        assert!(app.session.downloads.archive && app.session.downloads.proxy);
        Ok(())
    }

    #[test]
    fn picking_a_folder_before_the_list_arrives_preserves_sharing_setup() -> Result<()> {
        let mut app = Launcher::new()?;
        let dir = tempfile::tempdir()?;
        app.preferences = Some(dir.path().join("settings.json"));
        app.session.resume(dir.path());
        app.bind_sharing(true);
        assert!(app.sharing.is_none() && app.pending_sharing_setup);
        let bundle = Bundle::test_only();
        let catalog = bundle.inventory()?;
        app.accept_inventory(bundle, catalog, None, None)?;
        assert!(app.sharing.is_some() && !app.pending_sharing_setup);
        assert!(!app.sharing.as_ref().unwrap().running());
        Ok(())
    }

    #[test]
    fn changed_startup_catalog_stays_on_play() -> Result<()> {
        let mut app = Launcher::new()?;
        let dir = tempfile::tempdir()?;
        app.session.resume(dir.path());
        let bundle = Bundle::test_only();
        let catalog = bundle.inventory()?;
        app.accept_inventory(bundle, catalog, None, None)?;
        app.catalog.bytes.push(b' ');
        let bundle = Bundle::test_only();
        let catalog = bundle.inventory()?;
        app.accept_inventory(bundle, catalog, None, None)?;
        assert!(app.session.visible && !app.files && app.error.is_none());
        Ok(())
    }

    #[test]
    #[ignore = "Fetches signed GitHub metadata and cursor previews, never contacts peers"]
    fn live_startup_prefetch() -> Result<()> {
        let mut app = Launcher::new()?;
        let ctx = egui::Context::default();
        let start = Instant::now();
        app.loading = Loading::start();
        let mut first = true;
        loop {
            app.poll_startup(&ctx);
            app.poll();
            app.cursor_previews.poll(&ctx, app.bundle.as_ref());
            assert!(app.job.is_none() && app.launch_available());
            if let Some(Bundle::Signed(data)) = &app.bundle {
                if first {
                    eprintln!(
                        "catalog visible at {:?}, from cache {}",
                        start.elapsed(),
                        data.is_cached()
                    );
                    first = false;
                }
                if !app.loading.pending() && app.scan_refresh.is_none() {
                    let config = eq_install::config_dir()?;
                    let count = |dir: &str, extension: Option<&str>| -> usize {
                        std::fs::read_dir(config.join(dir))
                            .into_iter()
                            .flatten()
                            .flatten()
                            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == extension)
                            .count()
                    };
                    let catalog = eq_install::repair::torrent::catalog::parse(data.catalog())?;
                    let groups = catalog.group(catalog.available())?;
                    let cursors = eq_install::manifest::cursor_sources(data.manifest())?;
                    if count("torrent-cache", Some("torrent")) >= groups.len()
                        && cursors.iter().all(|(entry, _)| {
                            crate::cursor_preview::texture(&ctx, &entry.component).is_some()
                        })
                    {
                        for group in &groups {
                            group.layer.verify(&std::fs::read(
                                config.join("torrent-cache").join(group.layer.torrent()),
                            )?)?;
                        }
                        eprintln!(
                            "ready after {:?}: {} cursors, {} descriptors",
                            start.elapsed(),
                            cursors.len(),
                            groups.len()
                        );
                        return Ok(());
                    }
                }
            }
            anyhow::ensure!(app.inventory_error.is_none(), "{:?}", app.inventory_error);
            anyhow::ensure!(
                start.elapsed() < Duration::from_secs(150),
                "warm-up timed out"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }
}
