//! The checked box is only a draft. A worker requires an affirmative choice
//! saved for this exact installation and a trusted public repair bundle.
use crate::{torrents::Bundle, view::*};
use anyhow::{Result, ensure};
use eframe::egui::{self, RichText};
use eq_install::{Control, seeding, transfers};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const CHECKING: usize = usize::MAX;

fn save_label(enabled: bool, choice: bool) -> &'static str {
    match (enabled, choice) {
        (false, true) => "Enable sharing",
        (false, false) => "Keep sharing off",
        (true, false) => "Turn sharing off",
        (true, true) => "Keep sharing on",
    }
}

struct Worker {
    stop: Arc<AtomicBool>,
    layers: Arc<AtomicUsize>,
    limits_file: PathBuf,
    upload_bps: Arc<AtomicU32>,
    task: JoinHandle<Result<()>>,
}

fn upload_bps(settings: &transfers::Settings) -> Result<u32> {
    Ok(settings
        .upload_bytes_per_second()?
        .map_or(0, |rate| rate.get()))
}

impl Worker {
    fn start(file: PathBuf, root: PathBuf, bundle: Bundle) -> Result<Self> {
        let limits_file = eq_install::transfer_settings_path()?;
        let settings = transfers::load(&limits_file)?;
        let upload_bps = Arc::new(AtomicU32::new(upload_bps(&settings)?));
        let rate = upload_bps.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let layers = Arc::new(AtomicUsize::new(CHECKING));
        let cancel = stop.clone();
        let count = layers.clone();
        let task = thread::Builder::new()
            .name("eq-seeding".into())
            .spawn(move || {
                ensure!(
                    seeding::load(&file, &root)? == Some(true),
                    "Seeding permission changed"
                );
                let control = Control {
                    cancel: &cancel,
                    progress: &|_, _| {},
                };
                bundle.seed(&root, settings, &rate, &control, |n| {
                    count.store(n, Ordering::Release)
                })
            })?;
        Ok(Self {
            stop,
            layers,
            limits_file,
            upload_bps,
            task,
        })
    }

    // Keep existing peers and verified layers when the player edits the cap.
    fn reload_upload_limit(&self) -> Result<()> {
        let rate = upload_bps(&transfers::load(&self.limits_file)?)?;
        self.upload_bps.store(rate, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Sharing {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct Sharing {
    file: PathBuf,
    root: PathBuf,
    bundle: Bundle,
    enabled: bool,
    draft: Option<bool>,
    initial: bool,
    pending: bool,
    worker: Option<Worker>,
    status: String,
    error: Option<String>,
    checked: Instant,
}

impl Sharing {
    pub fn open(file: &Path, root: &Path, bundle: Bundle, setup: bool) -> Self {
        let file = file.with_file_name("seeding.json");
        let saved = seeding::load(&file, root);
        let initial = setup && matches!(saved, Ok(None));
        let enabled = matches!(saved, Ok(Some(true)));
        Self {
            file,
            root: root.to_owned(),
            bundle,
            enabled,
            draft: initial.then_some(true),
            initial,
            pending: enabled,
            worker: None,
            status: "Seeding is off".into(),
            error: saved
                .err()
                .map(|e| format!("Could not read seeding preferences. Sharing is off. {e:#}")),
            checked: Instant::now(),
        }
    }

    pub fn edit(&mut self) {
        self.initial = false;
        self.draft = Some(self.enabled);
    }

    pub fn status(&self) -> &str {
        self.error.as_deref().unwrap_or(&self.status)
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn stop(&mut self) {
        self.pending = false;
        if let Some(worker) = &self.worker {
            worker.stop.store(true, Ordering::Release);
            self.status = "Stopping seeding".into();
        }
    }

    pub fn refresh(&mut self) {
        self.stop();
        self.pending = self.enabled;
    }

    /// Replace the authenticated release without changing this folder's
    /// consent or any draft in the seeding dialog. Wait for the previous
    /// worker to finish before starting the new one.
    pub fn set_bundle(&mut self, bundle: Bundle) {
        self.bundle = bundle;
        self.refresh();
    }

    fn answer(&mut self, save: bool) {
        let Some(choice) = self.draft.take() else {
            return;
        };
        if !save {
            return;
        }
        if !choice {
            self.enabled = false;
            self.stop();
            self.status = "Seeding is off".into();
        }
        match seeding::save(&self.file, &self.root, choice) {
            Ok(()) => {
                self.error = None;
                self.enabled = choice;
                if choice
                    && self
                        .worker
                        .as_ref()
                        .is_none_or(|w| w.stop.load(Ordering::Acquire))
                {
                    self.pending = true;
                }
            }
            Err(e) => {
                self.error = Some(format!(
                    "Could not save this choice. Check your settings folder. {e:#}"
                ));
                self.draft = Some(choice);
            }
        }
    }

    pub fn tick(&mut self, ctx: &egui::Context, busy: bool) {
        if let Some(worker) = &self.worker {
            let stopping = worker.stop.load(Ordering::Acquire);
            if worker.task.is_finished() {
                let task = self.worker.take().unwrap().task;
                let result = task
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Seeding worker stopped")));
                if !stopping {
                    self.status = "No complete, verified layers to share yet.".into();
                    if let Err(e) = result {
                        self.error = Some(format!("Seeding stopped. {e:#}"));
                    }
                }
            } else if !stopping {
                let n = worker.layers.load(Ordering::Acquire);
                self.status = match n {
                    CHECKING => "Checking files before sharing".into(),
                    0 => "No complete, verified layers to share yet.".into(),
                    1 => "Seeding 1 verified layer".into(),
                    _ => format!("Seeding {n} verified layers"),
                };
                if self.checked.elapsed() >= Duration::from_secs(2) {
                    self.checked = Instant::now();
                    if !matches!(seeding::load(&self.file, &self.root), Ok(Some(true))) {
                        self.enabled = false;
                        self.stop();
                        self.status = "Seeding is off".into();
                        self.draft = None;
                    } else if let Err(error) = worker.reload_upload_limit() {
                        self.stop();
                        self.error = Some(format!(
                            "Seeding stopped. Could not read transfer limits. {error:#}"
                        ));
                    }
                }
            }
        }
        if !busy && self.pending && self.enabled && self.worker.is_none() {
            self.pending = false;
            self.error = None;
            match Worker::start(self.file.clone(), self.root.clone(), self.bundle.clone()) {
                Ok(worker) => {
                    self.status = "Checking files before sharing".into();
                    self.worker = Some(worker);
                }
                Err(e) => self.error = Some(format!("Cannot start seeding. {e:#}")),
            }
        }
        if self.running() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    pub fn dialog(&mut self, ctx: &egui::Context) {
        let Some(mut choice) = self.draft else { return };
        let initial = self.initial;
        let dialog = egui::Modal::new(egui::Id::new("seeding choice"))
            .frame(egui::Frame::popup(&ctx.global_style()).inner_margin(18))
            .show(ctx, |ui| {
                ui.set_width(416.);
                ui.spacing_mut().item_spacing.y = 10.;
                ui.heading(if initial { "Help other players" } else { "Seeding" });
                if initial {
                    ui.label("If you can spare some upload bandwidth, please help other players repair EverQuest. Thank you!");
                }
                ui.checkbox(&mut choice, RichText::new("Share files while the launcher is open").strong().color(MINT));
                ui.label("Seeding uploads verified game files from this installation to other players.");
                if initial {
                    ui.colored_label(MUTED, "Choose Not now to leave sharing off. To change this later, open More and select Seeding.");
                } else {
                    short_path(ui, &self.root);
                    ui.label(&self.status);
                }
                if let Some(error) = &self.error {
                    ui.colored_label(GOLD, error);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    let cancel = ui.button(if initial { "Not now" } else { "Cancel" });
                    if cancel.clicked() {
                        return Some(false);
                    }
                    primary(ui, save_label(self.enabled, choice), true).then_some(true)
                }).inner
            });
        self.draft = Some(choice);
        if dialog.should_close() {
            self.answer(false);
        } else if dialog.is_top_modal
            && !dialog.any_popup_open
            && let Some(save) = dialog.inner
        {
            self.answer(save);
        }
        if self.draft.is_none() {
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Launcher, SelectionSource};
    use std::fs;

    #[test]
    fn action_describes_the_saved_choice() {
        assert_eq!(save_label(false, true), "Enable sharing");
        assert_eq!(save_label(false, false), "Keep sharing off");
        assert_eq!(save_label(true, true), "Keep sharing on");
        assert_eq!(save_label(true, false), "Turn sharing off");
    }

    fn app(path: &Path) -> Result<Launcher> {
        let mut app = Launcher::startup(Ok(path.to_owned()))?;
        app.enable_torrents(Some(Bundle::test_only()))?;
        Ok(app)
    }

    #[test]
    fn swapping_release_stops_the_old_worker_without_changing_consent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("preferences/installation.json");
        let root = dir.path().join("EverQuest");
        fs::create_dir(&root)?;
        let mut sharing = Sharing::open(&file, &root, Bundle::test_only(), true);
        sharing.set_bundle(Bundle::test_only());
        assert_eq!(sharing.draft, Some(true));
        assert!(!sharing.pending && !sharing.enabled && !sharing.file.exists());
        sharing.answer(true);
        sharing.edit();
        sharing.draft = Some(false);
        let stop = Arc::new(AtomicBool::new(false));
        sharing.worker = Some(Worker {
            stop: stop.clone(),
            layers: Arc::new(AtomicUsize::new(1)),
            limits_file: file.with_file_name("transfers.json"),
            upload_bps: Arc::new(AtomicU32::new(500_000)),
            task: thread::spawn(|| Ok(())),
        });
        sharing.set_bundle(Bundle::test_only());
        assert!(stop.load(Ordering::Acquire) && sharing.pending);
        assert_eq!(sharing.draft, Some(false));
        assert_eq!(seeding::load(&sharing.file, &root)?, Some(true));
        sharing.answer(true);
        sharing.set_bundle(Bundle::test_only());
        assert!(!sharing.enabled && !sharing.pending);
        assert_eq!(seeding::load(&sharing.file, &root)?, Some(false));
        Ok(())
    }

    #[test]
    fn live_upload_changes_keep_the_same_worker_and_fail_closed_on_invalid_settings() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("preferences/installation.json");
        let root = dir.path().join("EverQuest");
        fs::create_dir(&root)?;
        let mut sharing = Sharing::open(&file, &root, Bundle::test_only(), true);
        sharing.answer(true);
        sharing.pending = false;
        let limits_file = file.with_file_name("transfers.json");
        let stop = Arc::new(AtomicBool::new(false));
        let rate = Arc::new(AtomicU32::new(500_000));
        let (done, hold) = std::sync::mpsc::channel::<()>();
        sharing.worker = Some(Worker {
            stop: stop.clone(),
            layers: Arc::new(AtomicUsize::new(2)),
            limits_file: limits_file.clone(),
            upload_bps: rate.clone(),
            task: thread::spawn(move || {
                let _ = hold.recv();
                Ok(())
            }),
        });
        let ctx = egui::Context::default();
        for cap in [250, 0, 1000] {
            transfers::save(
                &limits_file,
                transfers::Settings {
                    max_upload_kb_per_sec: cap,
                    ..Default::default()
                },
            )?;
            sharing.checked = Instant::now() - Duration::from_secs(3);
            sharing.tick(&ctx, false);
            assert_eq!(rate.load(Ordering::Relaxed), cap * 1000);
            assert!(!stop.load(Ordering::Acquire) && !sharing.pending);
        }
        fs::write(&limits_file, b"invalid")?;
        sharing.checked = Instant::now() - Duration::from_secs(3);
        sharing.tick(&ctx, false);
        assert!(stop.load(Ordering::Acquire) && !sharing.pending);
        assert_eq!(rate.load(Ordering::Relaxed), 1_000_000);
        assert!(sharing.status().contains("transfer limits"));
        drop(done);
        sharing.worker.take().unwrap().task.join().unwrap()?;
        Ok(())
    }

    #[test]
    fn initial_setup_starts_checked_but_waits_for_a_saved_choice() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("preferences/installation.json");
        let root = dir.path().join("EverQuest");
        fs::create_dir(&root)?;
        let mut launcher = app(&file)?;
        launcher.select_game(&root, SelectionSource::Health)?;
        let sharing = launcher.sharing.as_mut().unwrap();
        assert_eq!(sharing.draft, Some(true));
        sharing.tick(&egui::Context::default(), false);
        assert!(!sharing.running() && !sharing.enabled && !sharing.file.exists());
        sharing.answer(false);
        assert!(!sharing.enabled && !sharing.file.exists());
        let mut resumed = app(&file)?;
        let sharing = resumed.sharing.as_mut().unwrap();
        assert!(!sharing.enabled && !sharing.pending && sharing.draft.is_none());
        sharing.edit();
        assert_eq!(sharing.draft, Some(false));
        sharing.draft = Some(true);
        sharing.answer(true);
        assert!(sharing.enabled && sharing.pending);
        assert_eq!(seeding::load(&sharing.file, &root)?, Some(true));
        Ok(())
    }

    #[test]
    fn fresh_install_decline_is_sticky_and_a_different_folder_is_independent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("preferences/installation.json");
        let root = dir.path().join("EverQuest");
        let other = dir.path().join("Another");
        fs::create_dir(&root)?;
        fs::create_dir(&other)?;
        let mut launcher = app(&file)?;
        launcher.installer_action(crate::install::Action::Installed(root.clone()));
        let sharing = launcher.sharing.as_mut().unwrap();
        assert_eq!(sharing.draft, Some(true));
        sharing.draft = Some(false);
        sharing.answer(true);
        assert_eq!(seeding::load(&sharing.file, &root)?, Some(false));
        let mut launcher = app(&file)?;
        let sharing = launcher.sharing.as_ref().unwrap();
        assert!(!sharing.enabled && !sharing.pending && sharing.draft.is_none());
        launcher.select_game(&other, SelectionSource::Health)?;
        let sharing = launcher.sharing.as_mut().unwrap();
        assert_eq!(sharing.draft, Some(true));
        sharing.answer(true);
        sharing.answer(false);
        assert!(sharing.enabled && sharing.pending);
        let mut resumed = app(&file)?;
        let sharing = resumed.sharing.as_mut().unwrap();
        assert!(sharing.enabled && sharing.pending && sharing.draft.is_none());
        sharing.edit();
        sharing.draft = Some(false);
        sharing.answer(true);
        sharing.refresh();
        assert!(!sharing.enabled && !sharing.pending);
        assert_eq!(seeding::load(&sharing.file, &other)?, Some(false));
        Ok(())
    }

    #[test]
    fn missing_bundle_and_invalid_preferences_cannot_enable_uploads() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("preferences/installation.json");
        let root = dir.path().join("EverQuest");
        fs::create_dir(&root)?;
        let mut launcher = Launcher::startup(Ok(file.clone()))?;
        launcher.select_game(&root, SelectionSource::Health)?;
        assert!(launcher.sharing.is_none());
        let path = file.with_file_name("seeding.json");
        fs::write(&path, b"invalid")?;
        launcher.enable_torrents(Some(Bundle::test_only()))?;
        let sharing = launcher.sharing.as_mut().unwrap();
        assert!(sharing.error.is_some() && sharing.draft.is_none());
        sharing.edit();
        sharing.draft = Some(true);
        sharing.answer(true);
        sharing.tick(&egui::Context::default(), false);
        assert!(sharing.error.is_some() && !sharing.enabled && !sharing.running());
        assert_eq!(fs::read(&path)?, b"invalid");
        Ok(())
    }
}
