//! Optional application checks never start a download or change a game file.
//! Updating is a separate, explicit action on a verified, managed installation.
use crate::{
    job::Downloads,
    session,
    view::{self, GOLD, MINT, MUTED},
};
use anyhow::{Context, Result};
use eframe::egui::{self, Ui};
use eq_install::{Control, ma_update, proxy_install, transfers};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum App {
    Proxy,
    Managed,
    Local,
}

impl App {
    fn name(self) -> &'static str {
        match self {
            Self::Proxy => "P99 Login Proxy",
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

fn column(ui: &mut Ui, width: f32, text: impl Into<egui::WidgetText>) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, view::BUTTON_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_width(width);
            ui.add(egui::Label::new(text).truncate());
        },
    );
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

    fn offer(&self) -> Option<(&str, &str)> {
        let from = self.installed.as_deref()?;
        let to = self.latest.as_deref()?;
        (from != to && self.app != App::Local).then_some((from, to))
    }

    fn draw(&self, ui: &mut Ui, just_updated: bool) -> bool {
        ui.horizontal(|ui| {
            ui.set_height(view::BUTTON_HEIGHT);
            column(ui, 184., self.app.name());
            column(ui, 145., self.installed.as_deref().unwrap_or("Unknown"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let clicked = self.offer().is_some() && ui.button("Update").clicked();
                let (color, status) = match (&self.installed, &self.latest) {
                    (None, _) => (MUTED, "Couldn’t verify this app".to_owned()),
                    (_, None) => (MUTED, "Update check unavailable".to_owned()),
                    (Some(a), Some(b)) if a == b => (
                        MINT,
                        if just_updated {
                            "Updated just now"
                        } else {
                            "Up to date"
                        }
                        .to_owned(),
                    ),
                    (_, Some(b)) if self.app == App::Local => {
                        (MUTED, format!("{b} available · Update manually"))
                    }
                    (_, Some(b)) => (GOLD, format!("Update available · {b}")),
                };
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(status).color(color)).truncate());
                });
                clicked
            })
            .inner
        })
        .inner
    }

    fn install(&self, root: &Path, control: &Control<'_>) -> Result<Option<PathBuf>> {
        let (from, to) = self.offer().context("Check for updates again.")?;
        match self.app {
            App::Managed => ma_update::update(from, to, control).map(Some),
            App::Proxy => {
                let limit = transfers::load(&eq_install::transfer_settings_path()?)?
                    .max_download_mb_per_sec;
                proxy_install::update(root, from, to, limit, control)?;
                Ok(None)
            }
            App::Local => anyhow::bail!("Local clients are managed outside the launcher."),
        }
    }
}

struct Transfer {
    app: App,
    progress: Arc<Mutex<(usize, usize)>>,
    task: thread::JoinHandle<Result<Option<PathBuf>>>,
}

pub struct Check {
    root: PathBuf,
    stop: Arc<AtomicBool>,
    pending: Option<thread::JoinHandle<Vec<Version>>>,
    versions: Vec<Version>,
    transfer: Option<Transfer>,
    updated: Option<(App, std::time::Instant)>,
    message: Option<String>,
}

impl Check {
    pub fn start(root: PathBuf, manual: Option<PathBuf>, downloads: Downloads) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let game = root.clone();
        let pending = thread::Builder::new()
            .name("installed-program-versions".into())
            .spawn(move || {
                let control = Control {
                    cancel: &cancel,
                    progress: &|_, _| {},
                };
                let mut versions = vec![];
                if downloads.proxy && crate::proxy_setup::SUPPORTED {
                    versions.extend(Version::observe(
                        App::Proxy,
                        proxy_install::check_version(&game, &control),
                    ));
                }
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
            .then(|| "Couldn’t check for application updates.".into());
        Self {
            root,
            stop,
            pending,
            versions: vec![],
            transfer: None,
            updated: None,
            message,
        }
    }

    pub fn updating(&self) -> bool {
        self.transfer.is_some()
    }

    fn start_update(&mut self, version: Version) -> Result<()> {
        let cancel = self.stop.clone();
        cancel.store(false, Ordering::Relaxed);
        let progress = Arc::new(Mutex::new((0, 0)));
        let state = progress.clone();
        let root = self.root.clone();
        let app = version.app;
        let task = thread::Builder::new()
            .name("application-update".into())
            .spawn(move || {
                version.install(
                    &root,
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

    pub fn draw(&mut self, ui: &mut Ui, session: &mut session::Session) {
        if let Some(task) = &self.pending {
            if !task.is_finished() {
                ui.colored_label(MUTED, "Checking for application updates…");
                ui.ctx().request_repaint_after(Duration::from_millis(150));
                return;
            }
            match self.pending.take().unwrap().join() {
                Ok(rows) => self.versions = rows,
                Err(_) => self.message = Some("Couldn’t check for application updates.".into()),
            }
        }
        if self.versions.is_empty() && self.message.is_none() {
            return;
        }
        let mut retry = false;
        let mut request = None;
        view::card(ui, |ui| {
            ui.horizontal(|ui| {
                column(ui, 184., egui::RichText::new("Applications").strong());
                column(ui, 145., egui::RichText::new("Installed").color(MUTED));
                ui.colored_label(MUTED, "Status");
            });
            for version in &self.versions {
                ui.push_id(version.app.name(), |ui| {
                    let recent = self.updated.is_some_and(|(app, at)| {
                        app == version.app && at.elapsed() < Duration::from_secs(5)
                    });
                    if recent {
                        ui.ctx().request_repaint_after(Duration::from_millis(300));
                    }
                    if version.draw(ui, recent) {
                        request = Some(version.clone());
                    }
                });
            }
            if let Some(message) = &self.message {
                ui.horizontal(|ui| {
                    retry = ui.button("Check again").clicked();
                    ui.add(egui::Label::new(egui::RichText::new(message).color(GOLD)).truncate());
                });
            }
        });
        if retry && !self.updating() {
            *self = Self::start(
                self.root.clone(),
                session.manual_client(&self.root),
                session.downloads,
            );
            ui.ctx().request_repaint();
            return;
        }
        if let Some(version) = request
            && !self.updating()
            && self.start_update(version).is_err()
        {
            self.message = Some("Couldn’t start the update. Try again.".into());
        }
        if let Some(job) = &self.transfer {
            session::install_progress(
                ui.ctx(),
                &format!("Updating {}…", job.app.name()),
                &self.stop,
                *job.progress.lock().unwrap(),
            );
            ui.ctx().request_repaint_after(Duration::from_millis(60));
            if job.task.is_finished() {
                let job = self.transfer.take().unwrap();
                let result = job
                    .task
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Update interrupted.")));
                self.finish(job.app, result, session);
                ui.ctx().request_repaint();
            }
        }
    }

    fn finish(
        &mut self,
        app: App,
        result: Result<Option<PathBuf>>,
        session: &mut session::Session,
    ) {
        let Some(row) = self.versions.iter_mut().find(|v| v.app == app) else {
            return;
        };
        match result {
            Ok(path) => {
                if let Some(path) = path {
                    session.managed_updated(path);
                }
                row.installed = row.latest.clone();
                self.updated = Some((app, std::time::Instant::now()));
            }
            Err(e) => {
                row.latest = None;
                self.message = Some(if self.stop.load(Ordering::Relaxed) {
                    "Update cancelled.".into()
                } else {
                    format!("{} update failed. {e:#}", app.name())
                });
            }
        }
    }
}

impl Drop for Check {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_managed_apps_with_a_verified_offer_have_an_update_button() {
        assert!(Version::observe(App::Proxy, Ok(None)).is_none());
        assert!(
            Version::observe(App::Proxy, Err(anyhow::anyhow!("unverified")))
                .unwrap()
                .offer()
                .is_none()
        );
        for app in [App::Proxy, App::Managed, App::Local] {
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
