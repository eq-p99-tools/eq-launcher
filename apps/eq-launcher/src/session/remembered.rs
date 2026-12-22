//! Restore the executable choice. Checking a local file or current
//! managed release can take time, so keep it off the UI thread.
use super::{Choice, Session};
use anyhow::{Context, Result, ensure};
use eframe::egui;
use eq_install::{Control, ma_update, play::choice};
use std::{path::PathBuf, sync::atomic::AtomicBool, thread, time::Duration};

pub(super) struct Restored {
    selected: Choice,
    path: Option<PathBuf>,
    alternate: Option<Choice>,
}
pub(super) type Load = thread::JoinHandle<Result<Restored>>;

impl Session {
    pub(crate) fn restore_client(&mut self, file: PathBuf) {
        if self.client_file.as_ref() == Some(&file) {
            return;
        }
        self.client_file = Some(file.clone());
        if matches!(file.try_exists(), Ok(false)) {
            return;
        }
        let root = self.root.clone();
        let task = thread::Builder::new()
            .name("eq-client-preference".into())
            .spawn(move || {
                let selected = choice::load(&file, &root)?.unwrap_or(Choice::Original);
                let path = match &selected {
                    Choice::Original => None,
                    Choice::Manual(path) => Some(path.clone()),
                    Choice::Managed => Some(
                        ma_update::current(&Control {
                            cancel: &AtomicBool::new(false),
                            progress: &|_, _| {},
                        })?
                        .context("Managed MA Client unavailable")?
                        .1,
                    ),
                };
                let alternate = if selected == Choice::Original {
                    choice::alternate(&file, &root)
                        .ok()
                        .flatten()
                        .filter(|c| match c {
                            Choice::Managed => ma_update::has_installation().unwrap_or(false),
                            Choice::Manual(_) => true,
                            Choice::Original => false,
                        })
                } else {
                    None
                };
                Ok(Restored {
                    selected,
                    path,
                    alternate,
                })
            });
        match task {
            Ok(task) => self.restoring = Some(task),
            Err(e) => self.message = Some(format!("Could not check the saved game client. {e}")),
        }
    }

    pub(super) fn loading_choice(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(task) = self.restoring.as_ref() else {
            return false;
        };
        if !task.is_finished() {
            ui.label("Verifying the saved game client");
            ui.ctx().request_repaint_after(Duration::from_millis(50));
            return true;
        }
        let result = self
            .restoring
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Verification stopped")));
        match result {
            Ok(Restored {
                selected: choice,
                path,
                alternate,
            }) => {
                self.alternate = alternate;
                self.managed_client = choice == Choice::Managed;
                self.manual_saved = matches!(choice, Choice::Manual(_));
                self.native = path;
                if self.manual_saved {
                    self.automatic = None;
                }
            }
            Err(e) => {
                self.message = Some(format!(
                    "Could not restore the saved client. Select a game client again. {e:#}"
                ))
            }
        }
        false
    }

    pub(super) fn remember(&mut self, selected: Choice) {
        if selected != Choice::Original {
            self.alternate = Some(selected.clone());
        }
        self.managed_client = selected == Choice::Managed;
        self.manual_saved = false;
        let Some(file) = &self.client_file else {
            return;
        };
        match choice::save(file, &self.root, &selected) {
            Ok(()) => self.manual_saved = matches!(selected, Choice::Manual(_)),
            Err(e) => {
                self.alternate = None;
                self.message = Some(format!("Client selected for this session only. {e:#}"));
            }
        }
    }

    pub(super) fn check_remembered_client(&self) -> Result<()> {
        ensure!(
            self.restoring.is_none(),
            "Wait for client verification to finish"
        );
        if self.manual_saved {
            let file = self
                .client_file
                .as_deref()
                .context("Missing client preferences")?;
            let path = self.native.as_ref().context("Choose a game client again")?;
            ensure!(
                choice::load(file, &self.root)? == Some(Choice::Manual(path.canonicalize()?)),
                "Saved client changed. Select the executable again."
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restart_restores_the_selected_executable() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let game = temp.path().join("EQ installation");
        std::fs::create_dir(&game)?;
        let file = temp.path().join("prefs/clients.json");
        let exe = temp
            .path()
            .join(format!("eq-client{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, b"test client")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700))?;
        }
        let mut app = Session::default();
        app.resume(&game);
        app.restore_client(file.clone());
        app.select_client(exe.clone());
        app.remember(Choice::Manual(exe.clone()));
        assert!(app.manual_saved, "{:?}", app.message);
        app.check_remembered_client()?;
        let mut next = Session::default();
        next.resume(&game);
        next.restore_client(file);
        let ctx = egui::Context::default();
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while next.restoring.is_some() {
            assert!(std::time::Instant::now() < end);
            ctx.run_ui(Default::default(), |ui| {
                next.loading_choice(ui);
            })
            .textures_delta
            .clear();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(same_path(&exe, next.native.as_ref().unwrap()));
        assert!(!next.active() && next.proxy_child.is_none() && !next.offline);
        next.check_remembered_client()?;
        std::fs::write(&exe, b"changed")?;
        assert!(next.check_remembered_client().is_err());
        std::fs::write(&exe, b"test client")?;
        next.native = None;
        next.remember(Choice::Original);
        let prefs = next.client_file.as_ref().unwrap();
        assert!(matches!(
            choice::alternate(prefs, &game)?,
            Some(Choice::Manual(_))
        ));
        std::fs::write(&exe, b"changed")?;
        assert!(choice::alternate(prefs, &game).is_err());
        assert_eq!(choice::load(prefs, &game)?, Some(Choice::Original));
        Ok(())
    }
    fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
        a.canonicalize().unwrap() == b.canonicalize().unwrap()
    }
}
