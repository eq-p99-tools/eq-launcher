//! Manifest-based P99 package review and managed updates.
use crate::view::*;
use anyhow::Result;
use eframe::egui::{self, Ui};
use eq_install::{
    Control,
    manifest::P99Release,
    titanium::{
        self,
        p99::{self, Package},
    },
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

fn matches_release(release: Option<&P99Release>, reviewed: &P99Release) -> bool {
    reviewed.enabled && release == Some(reviewed)
}

// A review can outlive its signed authorization. The cache read verifies
// signatures, expiry and the version floor without opening a connection.
fn recheck(reviewed: &P99Release, control: &Control<'_>) -> Result<()> {
    let cached = eq_install::trust::data::cached(control)?;
    let release = eq_install::manifest::p99_release(cached.manifest())?;
    anyhow::ensure!(
        matches_release(release.as_ref(), reviewed),
        "The P99 release changed. Reopen Files & packs and review the changes again."
    );
    Ok(())
}

enum ResultPage {
    Current,
    Preview(Box<p99::update::Plan>, Package),
    Updated,
}
struct Task {
    cancel: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<ResultPage>>,
}
impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct Panel {
    reviewed: Option<Box<p99::update::Plan>>,
    task: Option<Task>,
    pub package: Option<Package>,
    message: Option<String>,
}

pub fn installed(root: &Path) -> Option<u32> {
    let buf = titanium::read_inventory(root).ok()??;
    match titanium::profile::inspect(&buf).ok()? {
        titanium::profile::Profile::Project1999(version) => Some(version),
        titanium::profile::Profile::Stock => None,
    }
}

pub fn describe(ui: &mut Ui, package: &Package) {
    ui.label(review_title(format!(
        "Project 1999 v{}   /   {} files",
        package.version(),
        package.files().len()
    )));
    ui.label(package.source());
    if let Some(warning) = package.warning() {
        ui.colored_label(GOLD, warning);
    }
    ui.colored_label(MINT, "Package SHA-256 matches the release manifest.");
    ui.colored_label(
        GOLD,
        "Contains dsetup.dll and may include a launch script. Setup runs neither.",
    );
    ui.collapsing(file_group("Package contents and SHA-256"), |ui| {
        ui.label(package.digest());
        egui::ScrollArea::vertical()
            .id_salt("patch files")
            .max_height(144.)
            .show(ui, |ui| {
                for name in package.files() {
                    ui.label(name);
                }
            });
    });
}

impl Panel {
    pub fn busy(&self) -> bool {
        self.task.is_some()
    }
    fn start(&mut self, action: impl FnOnce(&Control<'_>) -> Result<ResultPage> + Send + 'static) {
        self.message = None;
        self.reviewed = None;
        self.package = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (tx, result) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(action(&Control {
                cancel: &stop,
                progress: &|_, _| {},
            }));
        });
        self.task = Some(Task { cancel, result });
    }
    pub fn draw(&mut self, ui: &mut Ui) -> bool {
        if let Some(task) = &self.task {
            match task.result.try_recv() {
                Ok(result) => {
                    self.task = None;
                    match result {
                        Ok(ResultPage::Preview(plan, pkg)) => {
                            self.reviewed = Some(plan);
                            self.package = Some(pkg);
                        }
                        Ok(ResultPage::Current) => {
                            self.message = Some("The installed server files are current.".into())
                        }
                        Ok(ResultPage::Updated) => {
                            self.message = Some(
                                "P99 files updated. The new inventory is ready for verification."
                                    .into(),
                            );
                            return true;
                        }
                        Err(e) => {
                            self.message = Some(format!("{e:#}"));
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.task = None;
                    self.message =
                        Some("The server files worker stopped. Recheck the installation.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Processing Project 1999 files…");
                        if ui.button("Cancel").clicked()
                            || ui.ctx().input(|i| i.viewport().close_requested())
                        {
                            task.cancel.store(true, Ordering::Relaxed);
                            ui.ctx()
                                .send_viewport_cmd(egui::ViewportCommand::CancelClose);
                        }
                    });
                    ui.ctx().request_repaint_after(Duration::from_millis(125));
                }
            }
        }
        if let Some(msg) = &self.message {
            ui.colored_label(GOLD, msg);
        }
        if let Some(pkg) = &self.package {
            describe(ui, pkg);
        }
        false
    }
}

#[derive(Default)]
pub struct Updates {
    version: Option<u32>,
    panel: Panel,
    confirm: bool,
    pub changed: bool,
}

impl Updates {
    pub fn visible(&self) -> bool {
        self.version.is_some()
    }

    pub fn resume(&mut self, root: &Path) {
        *self = Self {
            version: installed(root),
            ..Default::default()
        };
    }

    pub fn open(&mut self, root: &Path) {
        self.resume(root);
    }

    /// Return true while the update has exclusive use of the installation.
    pub fn draw(
        &mut self,
        ui: &mut Ui,
        root: &Path,
        proxy_closed: bool,
        release: Option<&P99Release>,
    ) -> bool {
        let Some(current) = self.version else {
            return false;
        };
        let release = release.filter(|r| r.enabled);
        let newer = release.filter(|r| r.version > current);
        card(ui, |ui| {
            ui.strong(format!("Project 1999   /   v{current} installed"));
            if self.panel.draw(ui) {
                self.version = installed(root);
                self.changed = true;
                return;
            }
            if self.panel.busy() {
                return;
            }
            // A refreshed manifest can supersede a pending review.
            if let Some(pkg) = &self.panel.package
                && !newer.is_some_and(|r| pkg.matches_release(r))
            {
                self.confirm = false;
                self.panel = Panel::default();
                ui.colored_label(
                    GOLD,
                    "Release details changed. The old review was discarded.",
                );
                return;
            }
            let Some(release) = newer else {
                self.confirm = false;
                if release.is_none() {
                    ui.add_enabled(false, egui::Button::new("Fetch files for review"))
                        .on_disabled_hover_text("The current file list has no P99 download.");
                }
                return;
            };
            if !proxy_closed {
                ui.label("Close the proxy and game before updating.");
            }
            if self.panel.reviewed.is_none() {
                ui.colored_label(
                    GOLD,
                    format!("Project 1999 v{} is available.", release.version),
                );
                if ui
                    .add_enabled(proxy_closed, egui::Button::new("Fetch files for review"))
                    .clicked()
                {
                    let root = root.to_owned();
                    let release = release.clone();
                    self.panel.start(move |control| {
                        recheck(&release, control)?;
                        let settings = eq_install::transfer_settings_path()
                            .and_then(|p| eq_install::transfers::load(&p))?;
                        let Some(pkg) =
                            p99::check(&root, Some(current), &release, settings, control)?
                        else {
                            return Ok(ResultPage::Current);
                        };
                        let plan = p99::update::preview(&root, pkg.clone(), control)?;
                        Ok(ResultPage::Preview(Box::new(plan), pkg))
                    });
                }
            }
            if let Some(plan) = &self.panel.reviewed {
                ui.label("These files will change. Login routing is preserved.");
                let changes = plan.changes();
                review_files(ui, "p99 changes", changes.len(), |i| changes[i].clone());
                storage(ui, plan.budgets(), None);
                review_footer(ui, "Review update", |ui| {
                    if primary(ui, "Review update", proxy_closed && !self.confirm) {
                        self.confirm = true;
                    }
                    if !self.confirm && ui.button("Discard update").clicked() {
                        self.panel = Panel::default();
                    }
                });
            }
        });
        if self.confirm
            && let Some(plan) = self.panel.reviewed.as_ref()
        {
            let answer = confirmation(ui.ctx(), "Back up and install update", |ui| {
                ui.heading(format!("Install P99 v{}?", plan.version()));
                ui.label(root.display().to_string());
                ui.label("Close EQ and the proxy. Changed files will be backed up before replacement. A new DLL can run code when you next start EQ.");
                ui.colored_label(
                    GOLD,
                    "The package matches the release manifest. Approve only files you trust.",
                );
            });
            if let Some(yes) = answer {
                self.confirm = false;
                if yes
                    && proxy_closed
                    && let Some(release) = newer.cloned()
                    && let Some(plan) = self.panel.reviewed.take()
                {
                    self.panel.start(move |control| {
                        recheck(&release, control)?;
                        p99::update::apply(&plan, control)?;
                        Ok(ResultPage::Updated)
                    });
                }
            }
        }
        self.confirm || self.panel.reviewed.is_some() || self.panel.busy()
    }
}

#[cfg(test)]
pub(crate) fn synthetic_release() -> P99Release {
    P99Release {
        disable: vec![],
        enabled: true,
        version: 62,
        size: 123,
        sha256: "a".repeat(64),
        url: "https://www.project1999.com/files/P99FilesV62.zip".into(),
    }
}

#[test]
fn only_the_reviewed_p99_package_and_backup_list_are_authorized() {
    let release = synthetic_release();
    assert!(matches_release(Some(&release), &release));
    assert!(!matches_release(None, &release));
    for changed in [
        P99Release {
            version: 63,
            ..release.clone()
        },
        P99Release {
            sha256: "0".repeat(64),
            ..release.clone()
        },
        P99Release {
            disable: vec!["newzone.eqg".into()],
            ..release.clone()
        },
        P99Release {
            enabled: false,
            ..release.clone()
        },
    ] {
        assert!(!matches_release(Some(&changed), &release));
    }
}

#[test]
fn play_only_offers_newer_manifest_releases_and_never_fetches_on_open() -> Result<()> {
    let temp = tempfile::tempdir()?;
    std::fs::write(
        temp.path().join(titanium::INVENTORY),
        br#"{"revision":"titanium-p99-v62"}"#,
    )?;
    assert!(installed(temp.path()).is_none());
    let mut updates = Updates::default();
    let files = ["eqgame.exe", "dsetup.dll", "spells_us.txt"].map(|path| {
        serde_json::json!({
            "path":path, "component":if path=="eqgame.exe" {"titanium"} else {"p99-v62"},
            "size":3,"sha256":"0".repeat(64)
        })
    });
    let doc = serde_json::json!({
        "schema":2,"generation":"titanium","revision":"titanium-p99-v62",
        "profiles":[{"id":"titanium","server":"p99","executable":"original","components":["titanium","p99-v62"]}],
        "components":[{"id":"titanium","type":"content"},{"id":"p99-v62","type":"server_layer","server":"p99","version":62,"ui_files":[]}],"files":files
    });
    std::fs::write(
        temp.path().join(titanium::INVENTORY),
        serde_json::to_vec(&doc)?,
    )?;
    updates.resume(temp.path());
    assert_eq!(updates.version, Some(62));
    updates.open(temp.path());
    assert_eq!(updates.version, Some(62));
    let ctx = egui::Context::default();
    for version in [None, Some(61), Some(62), Some(63)] {
        let release = version.map(|version| P99Release {
            disable: vec![],
            enabled: true,
            version,
            url: format!("https://example.invalid/P99FilesV{version}.zip"),
            sha256: "0".repeat(64),
            size: 100,
        });
        // Losing the release must also dismiss any pending approval.
        updates.confirm = version.is_none();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!updates.draw(ui, temp.path(), true, release.as_ref()));
        });
        output.textures_delta.clear();
        let visible = |text: &str| {
            output.shapes.iter().any(
                |shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == text),
            )
        };
        assert!(visible("Project 1999   /   v62 installed"));
        assert_eq!(
            visible("Fetch files for review"),
            version.is_none() || version == Some(63)
        );
        assert_eq!(
            visible("Project 1999 v63 is available."),
            version == Some(63)
        );
        assert!(!updates.panel.busy());
        assert!(output.platform_output.commands.is_empty());
    }
    Ok(())
}
