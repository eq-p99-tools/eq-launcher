//! Separate, explicit install and launch actions for self-managed utilities.
use anyhow::{Context, Result, ensure};
use eframe::egui;
use eq_install::{Control, ninjalooter, proxy_install, sso, transfers};
use std::{
    path::{Path, PathBuf},
    process::Child,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, TryRecvError},
    },
    time::Duration,
};

pub const PROXY_SUPPORTED: bool = proxy_install::supported();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
    InstallProxy,
    LaunchProxy,
    InstallNinja(u64),
    LaunchNinja,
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
    pub(super) request: Request,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<(usize, usize)>>,
    result: mpsc::Receiver<Result<Option<Child>>>,
}

impl Job {
    pub(super) fn start(request: Request, game_root: PathBuf) -> Result<Self> {
        let run = move |control: &Control<'_>| -> Result<Option<Child>> {
            match request {
                Request::InstallProxy => {
                    prepare(&game_root, eq_install::transfer_settings_path(), control)?;
                }
                Request::LaunchProxy => {
                    let folder = destination(&game_root)?;
                    let exe = proxy_install::existing(&folder, control)?
                        .context("Install P99 Login Proxy first.")?;
                    return sso::start_managed(&exe, true, control);
                }
                Request::InstallNinja(bytes) => {
                    ninjalooter::install(&game_root, bytes, control)?;
                }
                Request::LaunchNinja => return ninjalooter::spawn(&game_root, control).map(Some),
            }
            Ok(None)
        };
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
            request,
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
                Some(Err(anyhow::anyhow!("Utility task stopped unexpectedly")))
            }
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub(super) fn draw(&self, ctx: &egui::Context) {
        let progress = *self.progress.lock().unwrap();
        use crate::session::Progress;
        let step = match self.request {
            Request::InstallProxy => Progress::Installing("Installing P99 Login Proxy"),
            Request::LaunchProxy => Progress::Pending("Starting P99 Login Proxy"),
            Request::InstallNinja(_) => Progress::Installing("Installing NinjaLooter"),
            Request::LaunchNinja => Progress::Pending("Starting NinjaLooter"),
        };
        crate::session::install_progress(ctx, step, &self.cancel, progress);
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    #[cfg(test)]
    pub(super) fn pending() -> (Self, mpsc::Sender<Result<Option<Child>>>) {
        let (tx, result) = mpsc::channel();
        let job = Self {
            request: Request::InstallProxy,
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
