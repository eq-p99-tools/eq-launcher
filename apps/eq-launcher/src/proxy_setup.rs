//! The proxy auto-detects the game beside its executable.
//! The proxy owns setup, login, and its updates.
use anyhow::{Context, Result, ensure};
use eframe::egui;
use eq_install::{Control, proxy_install, sso, transfers};
use std::{
    path::{Path, PathBuf},
    process::Child,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, TryRecvError},
    },
    time::{Duration, Instant},
};

pub const SUPPORTED: bool = proxy_install::supported();

/// A pre-existing proxy has no child handle to poll. Refresh the duplicate
/// guard off the UI thread, for display only. Never infer login readiness.
pub(super) struct Monitor {
    pub(super) running: Option<bool>,
    next: Instant,
    pending: Option<std::thread::JoinHandle<Result<bool>>>,
}

impl Monitor {
    const INTERVAL: Duration = Duration::from_secs(3);

    pub(super) fn detected() -> Self {
        Self {
            running: Some(true),
            next: Instant::now() + Self::INTERVAL,
            pending: None,
        }
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        if self.pending.as_ref().is_some_and(|task| task.is_finished()) {
            self.running = self
                .pending
                .take()
                .unwrap()
                .join()
                .ok()
                .and_then(Result::ok);
            self.next = Instant::now() + Self::INTERVAL;
        }
        if self.pending.is_none() && Instant::now() >= self.next {
            self.pending = std::thread::Builder::new()
                .name("proxy-status".into())
                .spawn(sso::detected)
                .ok();
            if self.pending.is_none() {
                self.running = None;
                self.next = Instant::now() + Self::INTERVAL;
            }
        }
        ctx.request_repaint_after(if self.pending.is_some() {
            Duration::from_millis(100)
        } else {
            self.next.saturating_duration_since(Instant::now())
        });
    }
}

fn destination(game: &Path) -> Result<PathBuf> {
    ensure!(!game.as_os_str().is_empty(), "Choose an existing EQ folder");
    let folder = eq_install::space::existing_directory(game)?;
    ensure!(
        folder
            .join("eqgame.exe")
            .symlink_metadata()
            .is_ok_and(|file| file.is_file()),
        "Choose the EQ folder containing eqgame.exe so the proxy can find your game."
    );
    Ok(folder)
}

fn prepare(game: &Path, preferences: Result<PathBuf>, control: &Control<'_>) -> Result<PathBuf> {
    let folder = destination(game)?;
    if let Ok(Some(exe)) = proxy_install::existing(&folder, control) {
        return Ok(exe);
    }
    let limit = preferences
        .and_then(|path| transfers::load(&path))
        .context("Cannot read the saved download limit. Check transfer settings.")?
        .max_download_mb_per_sec;
    proxy_install::managed(&folder, limit, control)
}
pub(super) struct Job {
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<(usize, usize)>>,
    result: mpsc::Receiver<Result<Option<Child>>>,
}

impl Job {
    pub(super) fn managed(game_root: PathBuf) -> Result<Self> {
        Self::spawn(move |control| {
            let exe = prepare(&game_root, eq_install::transfer_settings_path(), control)?;
            sso::start_managed(&exe, true, control)
        })
    }

    fn spawn(
        run: impl FnOnce(&Control<'_>) -> Result<Option<Child>> + Send + 'static,
    ) -> Result<Self> {
        let (send, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let progress = Arc::new(Mutex::new((0, 0)));
        let state = progress.clone();
        std::thread::Builder::new().spawn(move || {
            let _ = send.send(run(&Control {
                cancel: &stop,
                progress: &|done, total| {
                    *state.lock().unwrap() = (done, total);
                },
            }));
        })?;
        Ok(Self {
            cancel,
            progress,
            result,
        })
    }

    pub(super) fn poll(&self) -> Option<Result<Option<Child>>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(anyhow::anyhow!("Proxy installer stopped unexpectedly")))
            }
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(super) fn draw(&self, ctx: &egui::Context) {
        let progress = *self.progress.lock().unwrap();
        crate::session::install_progress(ctx, "Starting P99 Login Proxy…", &self.cancel, progress);
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    #[cfg(test)]
    pub(super) fn pending() -> (Self, mpsc::Sender<Result<Option<Child>>>) {
        let (tx, result) = mpsc::channel();
        let job = Self {
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new((1 << 20, 2 << 20))),
            result,
        };
        (job, tx)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_status_poll_never_waits_for_the_process_list() -> Result<()> {
        let ctx = egui::Context::default();
        let (tx, rx) = mpsc::channel();
        let mut monitor = Monitor::detected();
        monitor.pending = Some(std::thread::spawn(move || {
            Ok(rx.recv_timeout(Duration::from_secs(3))?)
        }));
        monitor.poll(&ctx);
        assert_eq!(monitor.running, Some(true));
        tx.send(false)?;
        let until = Instant::now() + Duration::from_secs(3);
        while monitor.pending.is_some() {
            ensure!(
                Instant::now() < until,
                "Proxy status probe did not complete"
            );
            std::thread::sleep(Duration::from_millis(5));
            monitor.poll(&ctx);
        }
        assert_eq!(monitor.running, Some(false));
        Ok(())
    }

    #[test]
    fn installs_only_under_selected_game_and_honors_transfer_errors() -> Result<()> {
        let root = tempfile::tempdir()?;
        let game = root.path().join("Game");
        assert!(destination(&game).is_err());
        std::fs::create_dir(&game)?;
        assert!(destination(&game).is_err());
        std::fs::write(game.join("eqgame.exe"), b"fixture")?;
        let folder = destination(&game)?;
        assert_eq!(folder, game);
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let failure =
            prepare(&game, Err(anyhow::anyhow!("invalid preferences")), &control).unwrap_err();
        assert!(failure.to_string().contains("download limit"));
        assert_eq!(std::fs::read_dir(&folder)?.count(), 1);
        Ok(())
    }
}
