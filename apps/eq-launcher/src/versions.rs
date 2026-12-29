//! Optional application checks never start a download or change a game file.
//! Updating is a separate, explicit action on a verified, managed installation.
use crate::{
    job::Downloads,
    session,
    view::{BUTTON_HEIGHT, GOLD, MUTED},
};
use anyhow::{Context, Result};
use eframe::egui::{self, Ui};
use eq_install::{Control, ma_update};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum App {
    Managed,
    Local,
}

impl App {
    fn name(self) -> &'static str {
        match self {
            Self::Managed => "MA Client",
            Self::Local => "Local MA Client",
        }
    }
}

#[derive(Clone)]
struct Version {
    app: App,
    installed: Option<String>,
    latest: Option<String>,
}

impl Version {
    fn observe(app: App, result: Result<Option<(String, Option<String>)>>) -> Option<Self> {
        let (installed, latest) = match result {
            Ok(None) => return None,
            Ok(Some((from, to))) => (Some(from), to),
            Err(_) => (None, None),
        };
        Some(Self {
            app,
            installed,
            latest,
        })
    }

    fn difference(&self) -> Option<(&str, &str)> {
        let from = self.installed.as_deref()?;
        let to = self.latest.as_deref()?;
        (from != to).then_some((from, to))
    }

    fn offer(&self) -> Option<(&str, &str)> {
        self.difference().filter(|_| self.app == App::Managed)
    }

    fn install(&self, control: &Control<'_>) -> Result<PathBuf> {
        let (from, to) = self.offer().context("Check for updates again.")?;
        match self.app {
            App::Managed => ma_update::update(from, to, control),
            App::Local => anyhow::bail!("Local clients are managed outside the launcher."),
        }
    }
}

struct Transfer {
    app: App,
    progress: Arc<Mutex<(usize, usize)>>,
    task: thread::JoinHandle<Result<PathBuf>>,
}

pub struct Check {
    install: fn(&Version, &Control<'_>) -> Result<PathBuf>,
    root: PathBuf,
    stop: Arc<AtomicBool>,
    pending: Option<thread::JoinHandle<Vec<Version>>>,
    versions: Vec<Version>,
    transfer: Option<Transfer>,
    message: Option<String>,
}

impl Check {
    pub fn start(root: PathBuf, manual: Option<PathBuf>, downloads: Downloads) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let pending = thread::Builder::new()
            .name("installed-program-versions".into())
            .spawn(move || {
                let control = Control {
                    cancel: &cancel,
                    progress: &|_, _| {},
                };
                let mut versions = vec![];
                if downloads.ma && ma_update::configured() && !cancel.load(Ordering::Relaxed) {
                    if let Some(path) = manual {
                        versions.extend(Version::observe(
                            App::Local,
                            ma_update::check_local_version(&path, &control),
                        ));
                    }
                    versions.extend(Version::observe(
                        App::Managed,
                        ma_update::check_version(&control),
                    ));
                }
                versions
            })
            .ok();
        let message = pending
            .is_none()
            .then(|| "Couldn’t check for MA Client updates.".into());
        Self {
            install: Version::install,
            root,
            stop,
            pending,
            versions: vec![],
            transfer: None,
            message,
        }
    }

    pub fn updating(&self) -> bool {
        self.transfer.is_some()
    }

    pub(super) fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn cancel_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn pending_transfer() -> (Self, std::sync::mpsc::Sender<Result<PathBuf>>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let task = thread::spawn(move || {
            rx.recv()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Update interrupted.")))
        });
        let check = Self {
            transfer: Some(Transfer {
                app: App::Managed,
                progress: Arc::new(Mutex::new((0, 0))),
                task,
            }),
            ..Self::mock_update()
        };
        (check, tx)
    }

    fn start_update(&mut self, version: Version) -> Result<()> {
        let cancel = self.stop.clone();
        cancel.store(false, Ordering::Relaxed);
        let progress = Arc::new(Mutex::new((0, 0)));
        let state = progress.clone();
        let app = version.app;
        let install = self.install;
        let task = thread::Builder::new()
            .name("application-update".into())
            .spawn(move || {
                install(
                    &version,
                    &Control {
                        cancel: &cancel,
                        progress: &|done, total| *state.lock().unwrap() = (done, total),
                    },
                )
            })?;
        self.transfer = Some(Transfer {
            app,
            progress,
            task,
        });
        self.message = None;
        Ok(())
    }

    // Stay responsive while the user is on Ignored changes or Verified.
    pub fn poll(&mut self, ctx: &egui::Context, session: &mut session::Session) {
        if let Some(task) = &self.pending {
            if !task.is_finished() {
                ctx.request_repaint_after(Duration::from_millis(150));
                return;
            }
            match self.pending.take().unwrap().join() {
                Ok(rows) => self.versions = rows,
                Err(_) => self.message = Some("Couldn’t check for MA Client updates.".into()),
            }
        }
        if let Some(job) = &self.transfer {
            session::install_progress(
                ctx,
                session::Progress::Installing(&format!("Updating {}…", job.app.name())),
                &self.stop,
                *job.progress.lock().unwrap(),
            );
            ctx.request_repaint_after(Duration::from_millis(60));
            if job.task.is_finished() {
                let job = self.transfer.take().unwrap();
                let result = job
                    .task
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Update interrupted.")));
                self.finish(job.app, result, session);
                ctx.request_repaint();
            }
        }
    }

    pub fn difference_count(&self) -> usize {
        self.versions
            .iter()
            .filter(|v| v.difference().is_some())
            .count()
    }

    pub fn managed_offer(&self) -> Option<(&str, &str)> {
        self.versions.iter().find_map(Version::offer)
    }

    pub fn apply_managed(&mut self) {
        if let Some(version) = self.versions.iter().find(|v| v.offer().is_some()).cloned()
            && !self.updating()
            && self.start_update(version).is_err()
        {
            self.message = Some("Couldn’t start the update. Try again.".into());
        }
    }

    pub fn draw_rows(&mut self, ui: &mut Ui, session: &mut session::Session) {
        let mut request = false;
        let mut retry = false;
        for version in &self.versions {
            let name = version.app.name();
            if let Some((from, to)) = version.difference() {
                ui.horizontal(|ui| {
                    ui.set_height(BUTTON_HEIGHT);
                    ui.label(name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if version.offer().is_some() {
                            if ui.button("Update").clicked() {
                                request = true;
                            }
                        } else {
                            ui.colored_label(MUTED, "Update manually");
                        }
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("{from} to {to}")).color(GOLD),
                            )
                            .truncate(),
                        );
                    });
                });
            } else if version.installed.is_none() {
                retry |= retry_row(ui, &format!("Couldn’t verify {name}."));
            } else if version.latest.is_none() {
                retry |= retry_row(ui, &format!("Couldn’t check for {name} updates."));
            }
        }
        if let Some(message) = &self.message {
            retry |= retry_row(ui, message);
        }
        if self.updating() {
            return;
        }
        if retry {
            *self = Self::start(
                self.root.clone(),
                session.manual_client(&self.root),
                session.downloads,
            );
            ui.ctx().request_repaint();
        } else if request {
            self.apply_managed();
            ui.ctx().request_repaint();
        }
    }

    fn finish(&mut self, app: App, result: Result<PathBuf>, session: &mut session::Session) {
        self.versions.retain(|v| v.app != app);
        match result {
            Ok(path) => session.managed_updated(path),
            Err(e) => {
                self.message = Some(if self.stop.load(Ordering::Relaxed) {
                    "Update cancelled.".into()
                } else {
                    format!("{} update failed. {e:#}", app.name())
                });
            }
        }
    }

    #[cfg(test)]
    pub fn mock_update() -> Self {
        Self {
            install: |version, _| {
                assert_eq!(version.offer(), Some(("0.1.1", "0.1.2")));
                Ok("updated.exe".into())
            },
            root: PathBuf::new(),
            stop: Arc::new(AtomicBool::new(false)),
            pending: None,
            versions: vec![Version {
                app: App::Managed,
                installed: Some("0.1.1".into()),
                latest: Some("0.1.2".into()),
            }],
            transfer: None,
            message: None,
        }
    }
}

fn retry_row(ui: &mut Ui, message: &str) -> bool {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), BUTTON_HEIGHT),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            let clicked = ui.button("Check again").clicked();
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(egui::RichText::new(message).color(MUTED)).truncate())
                    .on_hover_text(message);
            });
            clicked
        },
    )
    .inner
}

impl Drop for Check {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_text(check: &mut Check) -> Vec<String> {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            check.draw_rows(ui, &mut session::Session::default());
        });
        output.textures_delta.clear();
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn current_and_just_updated_clients_take_no_space_in_differences() {
        let mut check = Check::mock_update();
        check.versions.push(Version {
            app: App::Local,
            installed: Some("0.1.2".into()),
            latest: Some("0.1.2".into()),
        });
        assert_eq!(check.difference_count(), 1);
        let labels = row_text(&mut check);
        assert!(labels.iter().any(|s| s == "Update"));
        assert!(
            !labels
                .iter()
                .any(|s| s == "Local MA Client" || s == "Applications")
        );
        check.finish(
            App::Managed,
            Ok("updated.exe".into()),
            &mut session::Session::default(),
        );
        assert_eq!(check.difference_count(), 0);
        assert!(row_text(&mut check).is_empty());
    }

    #[test]
    fn manual_updates_and_failed_checks_do_not_offer_installation() {
        let mut check = Check::mock_update();
        check.versions[0].app = App::Local;
        assert!(check.managed_offer().is_none());
        assert_eq!(check.difference_count(), 1);
        let labels = row_text(&mut check);
        assert!(labels.iter().any(|s| s == "Update manually"));
        assert!(!labels.iter().any(|s| s == "Update"));
        check.versions[0].latest = None;
        assert_eq!(check.difference_count(), 0);
        let labels = row_text(&mut check);
        assert!(labels.iter().any(|s| s == "Check again"));
        assert!(!labels.iter().any(|s| s == "Update"));
    }

    #[test]
    fn only_managed_apps_with_a_verified_offer_have_an_update_button() {
        assert!(Version::observe(App::Managed, Ok(None)).is_none());
        assert!(
            Version::observe(App::Managed, Err(anyhow::anyhow!("unverified")))
                .unwrap()
                .offer()
                .is_none()
        );
        for app in [App::Managed, App::Local] {
            let observed = |latest: Option<&str>| {
                Version::observe(app, Ok(Some(("1.0.0".into(), latest.map(str::to_owned)))))
                    .unwrap()
            };
            assert!(observed(None).offer().is_none());
            assert!(observed(Some("1.0.0")).offer().is_none());
            assert_eq!(observed(Some("1.0.1")).offer().is_some(), app != App::Local);
        }
    }
}
