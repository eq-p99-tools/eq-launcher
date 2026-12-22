//! Guided, full-media setup. This flow cannot repair an existing installation.
mod progress;
use progress::History;
#[cfg(test)]
mod tests;

use crate::{transfer_limits::Editor, view::*};
use anyhow::{Result, ensure};
use eframe::egui::{self, Ui};
use eq_install::{
    Control, space,
    titanium::{self, Plan, Source},
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

pub enum Action {
    Back,
    Installed(PathBuf),
    Verify(PathBuf),
    Play(PathBuf),
    Stay,
}

fn media_summary(source: &Source) -> &'static str {
    match source {
        Source::Archive => "Titanium from Internet Archive",
        Source::Isos(_) => "Titanium from 5 local ISOs",
        Source::Cds(_) => "Titanium from 5 CDs",
        Source::Zip(_) => "Titanium from a local ZIP",
    }
}

fn download_summary(plan: &Plan, utility: u64) -> String {
    let bytes = plan.download_bytes();
    if bytes == 0 {
        return if utility == 0 {
            "None needed".into()
        } else {
            format!("{} · NinjaLooter only", capacity(utility))
        };
    }
    let items = match plan.source() {
        Source::Archive if bytes > titanium::ZIP_SIZE => "Titanium and Project 1999 files",
        Source::Archive if utility == 0 => "Titanium only",
        Source::Archive => "Titanium",
        _ if utility == 0 => "Project 1999 files only",
        _ => "Project 1999 files",
    };
    let extra = if utility > 0 { " + NinjaLooter" } else { "" };
    format!("{} · {items}{extra}", capacity(bytes + utility))
}

// The game is committed first. Reserve the utility's staging space on top
// of the game's peak, then let the separate utility job recheck on disk.
fn with_ninjalooter(plan: &Plan, bytes: u64) -> Option<space::VolumeBudget> {
    plan.download_bytes().checked_add(bytes)?;
    let game = plan.budget();
    let mut combined = eq_install::ninjalooter::install_budget(&game.directory, bytes);
    combined.scratch.push(space::Allocation {
        directory: game.directory.clone(),
        bytes: game.required.checked_sub(space::MARGIN)?,
        present: 0,
    });
    space::check(&combined).ok()?.pop()
}

fn cancel_hint(archive: bool) -> &'static str {
    if archive {
        "Retry in the same folder to reuse any saved download."
    } else {
        "You can start again later with the same discs."
    }
}

struct DiscPrompt {
    number: usize,
    reason: Option<String>,
    reply: mpsc::Sender<PathBuf>,
}

// Each disc has its own reply channel. A stale click cannot acknowledge a
// later request, and cancelling or dropping the UI releases the worker.
fn request_disc(
    first: &mut Option<PathBuf>,
    prompts: &mpsc::Sender<DiscPrompt>,
    cancel: &AtomicBool,
    number: usize,
    reason: Option<&str>,
) -> Result<PathBuf> {
    ensure!(!cancel.load(Ordering::Relaxed), "cancelled");
    if let Some(drive) = first.take()
        && number == 1
        && reason.is_none()
    {
        return Ok(drive);
    }
    let (reply, answer) = mpsc::channel();
    prompts
        .send(DiscPrompt {
            number,
            reason: reason.map(str::to_owned),
            reply,
        })
        .map_err(|_| anyhow::anyhow!("Setup closed"))?;
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "cancelled");
        match answer.recv_timeout(Duration::from_millis(100)) {
            Ok(path) => {
                ensure!(!cancel.load(Ordering::Relaxed), "cancelled");
                return Ok(path);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => anyhow::bail!("Setup closed"),
        }
    }
}

struct Worker {
    drive: Option<PathBuf>,
    prompts: mpsc::Receiver<DiscPrompt>,
    prompt: Option<DiscPrompt>,
    progress: Arc<Mutex<History>>,
    stop: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<PathBuf>>,
}

impl Worker {
    fn start(plan: Plan) -> Self {
        let drive = match plan.source() {
            Source::Cds(path) => Some(path.clone()),
            _ => None,
        };
        let mut first = drive.clone();
        let (ask, prompts) = mpsc::channel();
        let (tx, result) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let mut history = History::new();
        history.stage("Checking disk space");
        let progress = Arc::new(Mutex::new(history));
        let state = progress.clone();
        std::thread::spawn(move || {
            let target = plan.destination().to_owned();
            let result = titanium::install_with_discs(
                plan,
                &Control {
                    cancel: &cancel,
                    progress: &|done, total| state.lock().unwrap().update(done, total),
                },
                &|stage| state.lock().unwrap().stage(stage),
                &mut |number, reason| request_disc(&mut first, &ask, &cancel, number, reason),
            );
            let _ = tx.send(result.map(|()| target));
        });
        Self {
            drive,
            prompts,
            prompt: None,
            progress,
            stop,
            result,
        }
    }

    fn disc_prompt(&mut self, ui: &mut Ui) -> bool {
        if self.prompt.is_none() {
            self.prompt = self.prompts.try_recv().ok();
        }
        let Some(prompt) = &self.prompt else {
            return false;
        };
        ui.heading(format!("Insert Titanium disc {} of 5", prompt.number));
        if let Some(reason) = &prompt.reason {
            ui.colored_label(GOLD, reason);
        }
        ui.label("Wait for the disc to appear. If the drive changed, choose it below.");
        folder(ui, "Disc drive", &mut self.drive);
        let label = if prompt.reason.is_some() {
            "Retry disc"
        } else {
            "Read disc"
        };
        if primary(ui, label, self.drive.is_some())
            && let Some(path) = self.drive.clone()
        {
            let _ = prompt.reply.send(path);
            self.prompt = None;
        }
        true
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

enum Media {
    Choose,
    Archive,
    Isos(Vec<PathBuf>),
    Cds(Option<PathBuf>),
}

pub struct Wizard {
    archive: bool,
    p99: bool,
    ninjalooter: Option<u64>,
    utility_budget: Option<space::VolumeBudget>,
    install_ninjalooter: bool,
    prefer_stock: bool,
    release: Option<eq_install::manifest::P99Release>,
    completed: Option<History>,
    parent: Option<PathBuf>,
    name: String,
    media: Media,
    plan: Option<Plan>,
    discard_review: Option<titanium::ArchiveDiscard>,
    discard_saved: bool,
    message: Option<String>,
    worker: Option<Worker>,
    installed: Option<PathBuf>,
    limits: Editor,
}

impl Default for Wizard {
    fn default() -> Self {
        Self::with_preferences(eq_install::transfer_settings_path())
    }
}

impl Wizard {
    pub fn for_availability(
        archive: bool,
        release: Option<eq_install::manifest::P99Release>,
    ) -> Self {
        let mut wizard = Self::default();
        wizard.set_availability(archive, release);
        wizard
    }

    pub(super) fn can_refresh(&self) -> bool {
        self.worker.is_none() && self.plan.is_none() && self.discard_review.is_none()
    }

    pub(super) fn set_ninjalooter(&mut self, bytes: Option<u64>) {
        let bytes = bytes.filter(|&n| n > 0);
        if self.worker.is_some() || self.installed.is_some() || self.ninjalooter == bytes {
            return;
        }
        self.ninjalooter = bytes;
        if self.install_ninjalooter && self.plan.take().is_some() {
            self.message = Some("Downloads changed. Review the installation again.".into());
        }
        self.utility_budget = self
            .plan
            .as_ref()
            .and_then(|plan| bytes.and_then(|n| with_ninjalooter(plan, n)));
        self.install_ninjalooter = false;
    }

    pub(super) fn ninjalooter_requested(&self) -> Option<u64> {
        self.ninjalooter
            .filter(|_| self.installed.is_some() && self.install_ninjalooter)
    }

    pub(super) fn set_availability(
        &mut self,
        archive: bool,
        release: Option<eq_install::manifest::P99Release>,
    ) {
        let release = release.filter(|r| r.enabled);
        if self.archive == archive && self.release == release {
            return;
        }
        // Remember an explicit stock choice through a missing or withdrawn entry.
        if self.release.is_some() {
            self.prefer_stock = !self.p99;
        }
        let include = release.is_some() && !self.prefer_stock;
        let archive_lost = !archive && matches!(self.media, Media::Archive);
        let patch_changed = self.release != release && (self.p99 || include);
        if archive_lost {
            self.media = Media::Choose;
            self.discard_review = None;
        } else if archive && matches!(self.media, Media::Choose) {
            self.media = Media::Archive;
        }
        if archive_lost || patch_changed {
            self.message = self
                .plan
                .take()
                .map(|_| "Downloads changed. Review the installation again.".into());
            self.discard_saved = false;
        }
        self.archive = archive;
        self.p99 = include;
        self.release = release;
    }

    fn with_preferences(preferences: Result<PathBuf>) -> Self {
        Self {
            archive: false,
            p99: false,
            ninjalooter: None,
            utility_budget: None,
            install_ninjalooter: false,
            prefer_stock: false,
            release: None,
            completed: None,
            limits: Editor::load(preferences),
            parent: None,
            name: "EverQuest Titanium".into(),
            media: Media::Choose,
            plan: None,
            discard_review: None,
            discard_saved: false,
            message: None,
            worker: None,
            installed: None,
        }
    }
}

impl Wizard {
    fn destination(&self) -> Result<PathBuf> {
        let parent = self
            .parent
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Choose a parent folder"))?;
        ensure!(
            !self.name.contains(['/', '\\']),
            "Enter one new folder name"
        );
        eq_install::manifest::validate_path(&self.name)?;
        Ok(parent.join(&self.name))
    }

    fn preview(&self) -> Result<Plan> {
        let destination = self.destination()?;
        ensure!(
            self.limits.ready() || (!self.p99 && !matches!(self.media, Media::Archive)),
            "Save valid transfer limits before downloading."
        );
        titanium::preview_with_settings(
            &destination,
            match &self.media {
                Media::Archive if self.archive => Source::Archive,
                Media::Choose | Media::Archive => {
                    anyhow::bail!("Choose local ISOs or physical CDs.")
                }
                Media::Isos(paths) => Source::Isos(paths.clone()),
                Media::Cds(Some(path)) => Source::Cds(path.clone()),
                Media::Cds(None) => anyhow::bail!("Choose the root folder of disc 1."),
            },
            self.limits.values,
        )
    }

    fn start_review(&mut self) -> Result<()> {
        let mut plan = self.preview()?;
        if self.p99 {
            let release = self
                .release
                .clone()
                .ok_or_else(|| anyhow::anyhow!("No P99 release in the trusted file list."))?;
            plan = plan.request_p99(release)?;
        }
        self.discard_saved = false;
        self.install_ninjalooter = false;
        self.utility_budget = self
            .ninjalooter
            .and_then(|bytes| with_ninjalooter(&plan, bytes));
        self.plan = Some(plan);
        Ok(())
    }

    fn review_discard(&mut self) -> Result<()> {
        ensure!(
            self.can_refresh() && self.archive && matches!(self.media, Media::Archive),
            "Select Internet Archive and review the saved ZIP again."
        );
        self.discard_review = Some(titanium::review_archive_discard(&self.destination()?)?);
        Ok(())
    }

    fn discard_reviewed(&mut self) -> Result<()> {
        let review = self
            .discard_review
            .take()
            .ok_or_else(|| anyhow::anyhow!("Review the saved ZIP first."))?;
        ensure!(
            self.can_refresh()
                && self.archive
                && matches!(self.media, Media::Archive)
                && std::path::absolute(self.destination()?)? == review.destination(),
            "Installation selection changed. Review the saved ZIP again."
        );
        review.discard()
    }

    fn settings(&mut self, ui: &mut Ui) {
        form_card(ui, |ui| {
            field(ui, "Media", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if !self.archive {
                        ui.add_enabled(false, egui::Button::new("Internet Archive"))
                            .on_disabled_hover_text(
                                "The current file list has no Titanium download.",
                            );
                    } else if choice(ui, matches!(self.media, Media::Archive), "Internet Archive")
                        .clicked()
                    {
                        self.media = Media::Archive;
                        self.message = None;
                    }
                    if choice(ui, matches!(self.media, Media::Isos(_)), "Local ISOs")
                        .on_hover_text(
                            "Choose one disc image to find the other four in the same folder, or select all five.",
                        )
                        .clicked()
                        && let Some(paths) = rfd::FileDialog::new()
                            .add_filter("Titanium discs", &["iso"])
                            .pick_files()
                    {
                        self.media = Media::Isos(titanium::expand_iso_selection(paths));
                        self.message = None;
                    }
                    let discs = matches!(self.media, Media::Cds(_));
                    if choice(ui, discs, "Physical CDs")
                        .on_hover_text("Start with disc 1. Setup will ask you to swap CDs.")
                        .clicked()
                        && !discs
                    {
                        self.media = Media::Cds(None);
                        self.message = None;
                    }
                });
                match &self.media {
                    Media::Archive => {
                        ui.colored_label(
                            MUTED,
                            format!(
                                "Up to {}. Retry in the same folder to resume.",
                                capacity(titanium::ZIP_SIZE)
                            ),
                        )
                        .on_hover_text("Internet Archive · verified Titanium disc images");
                    }
                    Media::Isos(paths) => {
                        ui.collapsing(format!("Selected disc images ({})", paths.len()), |ui| {
                            review_files(ui, "selected discs", paths.len(), |i| {
                                paths[i].display().to_string()
                            });
                        });
                    }
                    Media::Choose | Media::Cds(_) => (),
                }
                if !matches!(self.media, Media::Cds(_) | Media::Isos(_)) {
                    ui.colored_label(
                        MUTED,
                        "For local ISOs, choose one file to find the rest in its folder.",
                    );
                }
            });
            if let Media::Cds(drive) = &mut self.media
                && folder(ui, "Disc 1 drive", drive)
            {
                self.message = None;
            }
            self.limits.inline(ui);
        });
        form_card(ui, |ui| {
            if folder(ui, "Parent folder", &mut self.parent) {
                self.message = None;
            }
            field(ui, "Folder name", |ui| {
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.name)
                            .desired_width(f32::INFINITY)
                            .hint_text("Enter a new folder name"),
                    )
                    .changed()
                {
                    self.message = None;
                }
                if let Some(parent) = &self.parent {
                    short_path(ui, &parent.join(&self.name));
                } else {
                    ui.colored_label(MUTED, "Setup stops if this folder already exists.");
                }
            });
            ui.separator();
            field(ui, "Server files", |ui| {
                if ui.add_enabled(self.release.is_some(), egui::Checkbox::new(&mut self.p99, "Include Project 1999 files"))
                    .on_disabled_hover_text("The current file list has no P99 download.")
                    .on_hover_text("Install the Project 1999 server files with the game. Clear for stock Titanium.")
                    .changed() {
                    self.message = None;
                }
                ui.collapsing("Setup requirements", |ui| {
                    ui.label("Use a matching five-disc Titanium set you’re authorized to install. For CDs, start with disc 1 and swap discs when prompted.");
                    ui.label("Leave Project 1999 checked to play there. Clear it for the original Titanium files. You can add packs later in Files & packs.");
                    ui.label("Titanium Client needs Windows or Wine. Offline viewing with MA Client needs no server files.");
                    ui.colored_label(MUTED, "Quarm requires TAKP. This installer supports Titanium only.");
                });
            });
        });
        let needed = if matches!(self.media, Media::Choose) {
            Some("Choose local ISOs or physical CDs.")
        } else if matches!(self.media, Media::Cds(None)) {
            Some("Choose the drive with disc 1. Setup will ask for each CD.")
        } else if matches!(&self.media,Media::Isos(paths) if paths.len()!=5) {
            Some("Couldn’t find a full set. Select all five ISOs together.")
        } else if self.parent.is_none() {
            Some("Choose where to create the game folder.")
        } else if self.name.is_empty() {
            Some("Enter a new folder name.")
        } else {
            None
        };
        review_footer(ui, "Review installation", |ui| {
            if primary(ui, "Review installation", needed.is_none()) {
                self.message = None;
                if let Err(err) = self.start_review() {
                    self.message = Some(format!("{err:#}"));
                }
            }
            if let Some(reason) = needed {
                ui.colored_label(MUTED, reason);
            } else if self.message.is_some()
                && matches!(self.media, Media::Archive)
                && ui.button("Review saved ZIP").clicked()
                && let Err(err) = self.review_discard()
            {
                self.message = Some(format!("{err:#}"));
            }
        });
    }

    fn discard_confirmation(&mut self, ctx: &egui::Context) {
        let Some(review) = &self.discard_review else {
            return;
        };
        let opening = ctx.memory(|m| m.top_modal_layer().is_none());
        let dialog = egui::Modal::new(egui::Id::new("discard titanium download")).show(ctx, |ui| {
            ui.set_width(480.);
            ui.heading("Discard saved Titanium download?");
            ui.label(format!(
                "Remove the {} partial ZIP and its checkpoint from this folder.",
                capacity(review.bytes())
            ));
            short_path(ui, review.cache_directory());
            ui.label("Setup will need to download the ZIP again. Local media stays untouched.");
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                if opening {
                    cancel.request_focus();
                }
                let discard = ui.button("Discard saved ZIP");
                if cancel.clicked() {
                    Some(false)
                } else if !opening
                    && discard.clicked()
                    && !discard.double_clicked()
                    && !discard.triple_clicked()
                {
                    Some(true)
                } else {
                    None
                }
            })
            .inner
        });
        if dialog.should_close() || dialog.inner == Some(false) {
            self.discard_review = None;
        } else if dialog.is_top_modal && !dialog.any_popup_open && dialog.inner == Some(true) {
            self.message = Some(match self.discard_reviewed() {
                Ok(()) => "Saved Titanium download discarded.".to_owned(),
                Err(err) => format!("Could not discard the download. {err:#}"),
            });
            ctx.request_repaint();
        }
    }

    fn confirmation(&mut self, ctx: &egui::Context) {
        let Some(plan) = &self.plan else { return };
        let opening = ctx.memory(|m| m.top_modal_layer().is_none());
        let dialog = egui::Modal::new(egui::Id::new("titanium confirm")).show(ctx, |ui| {
            ui.set_width(510.);
            ui.heading("Review installation");
            let issue = if self.discard_saved {
                Some("Only the saved ZIP will be removed.")
            } else if self.ninjalooter.is_none() {
                Some("No NinjaLooter download is available for this system.")
            } else if !self.limits.ready() {
                Some("Save valid transfer limits to include NinjaLooter.")
            } else if self.utility_budget.is_none() {
                Some("Couldn’t confirm enough space for NinjaLooter.")
            } else {
                None
            };
            if issue.is_some() {
                self.install_ninjalooter = false;
            }
            ui.horizontal(|ui| {
                ui.add_enabled(
                    issue.is_none(),
                    egui::Checkbox::new(&mut self.install_ninjalooter, "Install NinjaLooter"),
                );
                if let Some(bytes) = self.ninjalooter {
                    ui.colored_label(MUTED, format!("Optional · {} download", capacity(bytes)));
                }
            });
            ui.colored_label(
                MUTED,
                issue.unwrap_or("Installs separately after the game. If it fails, EQ stays installed."),
            );
            let utility = if self.install_ninjalooter {
                self.ninjalooter.unwrap_or(0)
            } else {
                0
            };
            let download = plan.download_bytes() + utility;
            ui.add_space(6.);
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 155.).clamp(100., 305.))
                .show(ui, |ui| {
                    form_card(ui, |ui| {
                        field(ui, "Installing", |ui| {
                            ui.label(media_summary(plan.source()));
                            ui.colored_label(MUTED, "Includes the game and Titanium Client");
                            if let Some(version) = plan.p99_version() {
                                ui.label(format!("Project 1999 files (v{version})"));
                            }
                        });
                        ui.separator();
                        field(ui, "Install to", |ui| {
                            ui.add(
                                egui::Label::new(display_path(
                                    &plan.destination().display().to_string(),
                                ))
                                .wrap(),
                            );
                        });
                        ui.separator();
                        field(ui, "Download", |ui| {
                            let saved = plan.saved_archive_bytes();
                            if saved > 0 {
                                ui.label(format!(
                                    "{} saved · {} remaining if valid",
                                    capacity(saved),
                                    capacity(download - saved)
                                ));
                                ui.colored_label(MUTED, format!(
                                    "Setup checks the saved ZIP and can restart the download (up to {}).",
                                    capacity(download)
                                ));
                                ui.checkbox(&mut self.discard_saved, "Discard the saved ZIP instead of installing");
                            } else {
                                ui.label(download_summary(plan, utility));
                            }
                        });
                        let budget = self.utility_budget
                            .as_ref()
                            .filter(|_| self.install_ninjalooter)
                            .unwrap_or_else(|| plan.budget());
                        field(ui, "Disk space", |ui| {
                            ui.label(format!(
                                "{} needed  ·  {} available",
                                capacity(budget.required),
                                capacity(budget.available)
                            ));
                        });
                    });
                });
            ui.add_space(6.);
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                if opening {
                    cancel.request_focus();
                }
                let label = if self.discard_saved {
                    "Discard saved ZIP"
                } else if download > 0 {
                    "Download and install"
                } else {
                    "Install from media"
                };
                let yes = ui.add(
                    egui::Button::new(egui::RichText::new(label).strong().color(INK))
                        .fill(GOLD)
                        .min_size(egui::vec2(0., BUTTON_HEIGHT)),
                );
                if cancel.clicked() {
                    Some(false)
                } else if yes.clicked() && !yes.double_clicked() && !yes.triple_clicked() {
                    Some(true)
                } else {
                    None
                }
            })
            .inner
        });
        if dialog.should_close() || dialog.inner == Some(false) {
            self.install_ninjalooter = false;
            self.plan = None;
        } else if dialog.is_top_modal && !dialog.any_popup_open && dialog.inner == Some(true) {
            if self.discard_saved {
                self.install_ninjalooter = false;
                if let Some(plan) = self.plan.take() {
                    self.message = Some(match plan.discard_archive() {
                        Ok(()) => "Saved Titanium download discarded.".to_owned(),
                        Err(err) => format!("Could not discard the download. {err:#}"),
                    });
                }
            } else {
                self.worker = self.plan.take().map(Worker::start);
            }
            ctx.request_repaint();
        }
    }

    fn progress(&mut self, ui: &mut Ui) {
        let Some(worker) = &mut self.worker else {
            return;
        };
        // Wait for the worker to finish removing its temporary files before exit.
        let closing = ui.ctx().input(|i| i.viewport().close_requested());
        if closing {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::CancelClose);
            worker.stop.store(true, Ordering::Relaxed);
        }
        let result = match worker.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!(
                "Setup stopped unexpectedly. Check the destination."
            )),
            Err(mpsc::TryRecvError::Empty) => {
                let stopping = worker.stop.load(Ordering::Relaxed);
                if !stopping {
                    worker.disc_prompt(ui);
                }
                if stopping {
                    ui.label("Cancelling and cleaning up temporary files…");
                } else {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Cancel installation").clicked() {
                            worker.stop.store(true, Ordering::Relaxed);
                        }
                        ui.colored_label(MUTED, cancel_hint(matches!(self.media, Media::Archive)));
                    });
                }
                let history = worker.progress.lock().unwrap().clone();
                history.draw(ui);
                ui.ctx().request_repaint_after(Duration::from_millis(120));
                return;
            }
        };
        match result {
            Ok(path) => {
                let mut history = worker.progress.lock().unwrap().clone();
                history.finish();
                self.completed = Some(history);
                self.installed = Some(path);
            }
            Err(_) if worker.stop.load(Ordering::Relaxed) => {
                self.message = Some(format!(
                    "Installation cancelled. {}",
                    cancel_hint(matches!(self.media, Media::Archive))
                ))
            }
            Err(err) => self.message = Some(format!("Setup stopped. {err:#}")),
        }
        self.worker = None;
        ui.ctx().request_repaint();
    }

    pub fn draw(&mut self, ui: &mut Ui, to_play: bool) -> Action {
        let mut action = Action::Stay;
        if self.worker.is_none() && back_link(ui, to_play, self.can_refresh()) {
            return Action::Back;
        }
        ui.heading("New Titanium installation");
        if self.worker.is_some() {
            self.progress(ui);
            // Publish the selection immediately, even if the user closes
            // the success screen before choosing Play or Verify.
            if let Some(path) = &self.installed {
                return Action::Installed(path.clone());
            }
            return Action::Stay;
        }
        ui.add_enabled_ui(self.can_refresh(), |ui| {
            if let Some(path) = &self.installed {
                card(ui, |ui| {
                    ui.colored_label(MINT, "Installation complete");
                    short_path(ui, path);
                    ui.horizontal_wrapped(|ui| {
                        if primary(ui, "Continue to Play", true) {
                            action = Action::Play(path.clone());
                        }
                        if ui.button("Verify again (optional)").clicked() {
                            action = Action::Verify(path.clone());
                        }
                    });
                });
                if let Some(history) = &self.completed {
                    history.draw(ui);
                }
            } else {
                self.settings(ui);
                if let Some(msg) = &self.message {
                    ui.colored_label(GOLD, msg);
                }
            }
        });
        self.confirmation(ui.ctx());
        self.discard_confirmation(ui.ctx());
        action
    }
}
