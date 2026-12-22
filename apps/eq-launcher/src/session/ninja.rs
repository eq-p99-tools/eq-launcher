//! Opting in installs the utility. Only a separate click starts it.
//! Never own the running program, its settings, or its update lifecycle.
use super::{Session, install_progress};
use anyhow::{Context, Result, ensure};
use eframe::egui;
use eq_install::{Control, installation::opt_in, ninjalooter};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Default)]
pub(super) struct Utility {
    preference: Option<PathBuf>,
    enabled: bool,
    task: Option<Task>,
}

#[derive(Clone, Copy)]
enum Request {
    Install(u64),
    Launch,
}

struct Task {
    request: Request,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<(usize, usize)>>,
    result: thread::JoinHandle<Result<()>>,
}

impl Drop for Utility {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Session {
    pub(crate) fn ninja_error(&mut self, error: anyhow::Error) {
        self.message = Some(format!("NinjaLooter could not finish. {error:#}"));
    }
    pub(crate) fn restore_ninja(&mut self, preference: PathBuf) {
        let selected = opt_in::load(&preference, &self.root);
        self.ninja.preference = Some(preference);
        self.ninja.enabled = false;
        match selected {
            Ok(Some(true)) => match ninjalooter::existing(&self.root) {
                Ok(Some(_)) => self.ninja.enabled = true,
                Ok(None) => (),
                Err(e) => self.message = Some(format!("Cannot open NinjaLooter. {e:#}")),
            },
            Ok(_) => (),
            Err(e) => self.message = Some(format!("Could not read your NinjaLooter choice. {e:#}")),
        }
    }

    pub(crate) fn ninja_busy(&self) -> bool {
        self.ninja.task.is_some()
    }

    fn track_ninja(&mut self, enabled: bool) -> Result<()> {
        let file = self
            .ninja
            .preference
            .as_ref()
            .context("Cannot save your NinjaLooter choice.")?;
        opt_in::save(file, &self.root, enabled)?;
        self.ninja.enabled = enabled;
        Ok(())
    }

    pub(crate) fn install_ninja(&mut self, bytes: u64) -> Result<()> {
        ensure!(
            self.downloads.ninjalooter == Some(bytes),
            "NinjaLooter changed. Review the download again."
        );
        self.start_ninja(Request::Install(bytes))
    }

    fn start_ninja(&mut self, request: Request) -> Result<()> {
        ensure!(
            !self.ninja_busy() && self.ninja.preference.is_some(),
            "NinjaLooter setup is unavailable."
        );
        ensure!(
            self.downloads.ninjalooter.is_some() && ninjalooter::supported(),
            "NinjaLooter is unavailable."
        );
        if matches!(request, Request::Launch) {
            ensure!(self.ninja.enabled, "Enable NinjaLooter first.");
        }
        let root = self.root.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new((0, 0)));
        let flag = cancel.clone();
        let state = progress.clone();
        let result = thread::Builder::new()
            .name("ninja-utility".into())
            .spawn(move || {
                let control = Control {
                    cancel: &flag,
                    progress: &|done, total| *state.lock().unwrap() = (done, total),
                };
                match request {
                    Request::Install(bytes) => {
                        ninjalooter::install(&root, bytes, &control).map(drop)
                    }
                    Request::Launch => ninjalooter::launch(&root, &control),
                }
            })?;
        self.ninja.task = Some(Task {
            request,
            cancel,
            progress,
            result,
        });
        self.message = None;
        Ok(())
    }

    // Poll from the launcher so setup can finish on the installed screen.
    pub(crate) fn ninja_progress(&mut self, ctx: &egui::Context) -> Result<()> {
        let Some(task) = &self.ninja.task else {
            return Ok(());
        };
        let title = match task.request {
            Request::Install(_) => "Installing NinjaLooter",
            Request::Launch => "Starting NinjaLooter",
        };
        install_progress(ctx, title, &task.cancel, *task.progress.lock().unwrap());
        ctx.request_repaint_after(Duration::from_millis(60));
        if !task.result.is_finished() {
            return Ok(());
        }
        let task = self.ninja.task.take().unwrap();
        let cancelled = task.cancel.load(Ordering::Relaxed);
        let result = task
            .result
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("NinjaLooter task stopped.")));
        if cancelled {
            return Ok(());
        }
        result?;
        if matches!(task.request, Request::Install(_)) {
            self.track_ninja(true)?;
        }
        Ok(())
    }

    pub(super) fn ninja_checkbox(&mut self, ui: &mut egui::Ui) {
        let available = self.downloads.ninjalooter.is_some()
            && ninjalooter::supported()
            && self.ninja.preference.is_some();
        let mut checked = self.ninja.enabled;
        if ui.add_enabled(available || checked, egui::Checkbox::new(&mut checked, "NinjaLooter"))
            .on_hover_text("Install NinjaLooter in this game folder and show its launch button. Uncheck to hide it without closing or removing NinjaLooter.")
            .on_disabled_hover_text("NinjaLooter is unavailable for this system.")
            .changed() {
            let result = if checked {self.install_ninja(self.downloads.ninjalooter.unwrap_or_default())} else {self.track_ninja(false)};
            self.message = result.err().map(|e| format!("{e:#}"));
        }
    }

    pub(super) fn ninja_button(&mut self, ui: &mut egui::Ui) {
        if self.ninja.enabled
            && ui
                .add_enabled(
                    self.downloads.ninjalooter.is_some() && !self.ninja_busy(),
                    egui::Button::new("Launch NinjaLooter")
                        .min_size(egui::vec2(132., crate::view::BUTTON_HEIGHT)),
                )
                .on_disabled_hover_text("NinjaLooter is unavailable for this system.")
                .clicked()
            && let Err(e) = self.start_ninja(Request::Launch)
        {
            self.message = Some(format!("{e:#}"));
        }
    }
}

#[cfg(all(test, target_arch = "x86_64", any(windows, target_os = "linux")))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn ninja_tracking_is_explicit_per_folder_and_unchecking_keeps_files() -> Result<()> {
        let test = tempfile::tempdir()?;
        let preference = test.path().join("prefs/ninjalooter.json");
        let game = test.path().join("EQ");
        let other = test.path().join("Other");
        let folder = game.join("NinjaLooter");
        fs::create_dir_all(&folder)?;
        fs::create_dir(&other)?;
        let exe = folder.join(if cfg!(windows) {
            "NinjaLooter.exe"
        } else {
            "NinjaLooter.AppImage"
        });
        fs::write(&exe, b"installed")?;
        fs::write(folder.join("config.ini"), b"player settings")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
        }
        let open = |root: &std::path::Path| {
            let mut s = Session::default();
            s.resume(root);
            s.restore_ninja(preference.clone());
            s
        };
        let mut s = open(&game);
        assert!(!s.ninja.enabled && !s.ninja_busy());
        assert!(s.start_ninja(Request::Launch).is_err());
        assert!(s.install_ninja(10).is_err());
        s.downloads.ninjalooter = Some(11);
        assert!(s.install_ninja(10).is_err());
        s.track_ninja(true)?;
        assert!(open(&game).ninja.enabled);
        assert!(!open(&other).ninja.enabled);
        let mut restored = open(&game);
        assert!(!restored.ninja_busy() && !restored.use_sso);
        // Disabling an offer can't start the utility or block the game.
        assert!(restored.start_ninja(Request::Launch).is_err());
        restored.check_downloads()?;
        restored.track_ninja(false)?;
        assert!(!open(&game).ninja.enabled);
        assert_eq!(fs::read(exe)?, b"installed");
        assert_eq!(fs::read(folder.join("config.ini"))?, b"player settings");
        Ok(())
    }
}
