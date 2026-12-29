//! MA Client release checks and installation never start a game. The only
//! handoff to Play is an executable path selected in the foreground.
use super::Progress;
use crate::view::{GOLD, MINT, MUTED, back_link, confirmation, primary};
use anyhow::{Result, ensure};
use eframe::egui::{self, Ui};
use eq_install::{
    Control,
    ma_store::Asset,
    ma_update::{self, Plan},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

struct Local {
    current: Result<Option<(Asset, PathBuf)>>,
    previous: Option<Asset>,
}

impl Local {
    fn read(control: &Control<'_>) -> Result<Self> {
        // Rollback verifies the previous release independently of this file.
        let current = ma_update::current(control);
        ensure!(
            !control.cancel.load(Ordering::Relaxed),
            "Operation cancelled."
        );
        Ok(Self {
            current,
            previous: ma_update::previous()?,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Trigger {
    Startup,
    Install,
    Switch,
    Launch,
}

pub(super) enum Action {
    Stay,
    Unavailable,
    Close,
    Recheck,
    Select(PathBuf, bool),
    Managed(PathBuf, Trigger, Option<String>),
    Error(String),
}

struct Offer {
    plan: Plan,
    installed: (Asset, PathBuf),
}

enum Outcome {
    Unavailable,
    Local(Local),
    Update(Box<Offer>),
    Selected(PathBuf),
    Existing(PathBuf, Option<String>),
    Skip,
}

// Verify the local executable before touching the check timestamp. A failed
// release check must never authorize an unverified client or a new install.
fn check(
    trigger: Trigger,
    installed: Option<(Asset, PathBuf)>,
    control: &Control<'_>,
    request: impl FnOnce() -> Result<Option<Plan>>,
) -> Result<Outcome> {
    if installed.is_none() {
        match trigger {
            Trigger::Startup => return Ok(Outcome::Skip),
            Trigger::Launch => anyhow::bail!("Select MA Client to install it first."),
            Trigger::Switch => anyhow::bail!("MA Client is no longer installed. Select it again."),
            Trigger::Install => (),
        }
    } else {
        ensure!(
            trigger != Trigger::Install,
            "MA Client is already installed. Select it again."
        );
    }
    ensure!(
        !control.cancel.load(Ordering::Relaxed),
        "Operation cancelled."
    );
    let result = request();
    ensure!(
        !control.cancel.load(Ordering::Relaxed),
        "Operation cancelled."
    );
    let Some(installed) = installed else {
        let plan = result?.ok_or_else(|| anyhow::anyhow!("MA Client check was skipped."))?;
        ensure!(
            plan.is_first_install(),
            "Installed MA Client changed. Select it again."
        );
        return ma_update::install(&plan, control).map(Outcome::Selected);
    };
    match result {
        Ok(Some(plan)) if plan.can_auto_update() => {
            Ok(Outcome::Update(Box::new(Offer { plan, installed })))
        }
        Ok(None) => Ok(Outcome::Existing(installed.1, None)),
        Ok(Some(plan)) if plan.is_current() => Ok(Outcome::Existing(installed.1, None)),
        Ok(Some(_)) => anyhow::bail!("MA Client changed. Select it again."),
        Err(error) => Ok(Outcome::Existing(
            installed.1,
            Some(format!(
                "Using installed MA Client {}. Update check failed. {error:#}",
                installed.0.release
            )),
        )),
    }
}

struct Job {
    step: Progress<'static>,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<(usize, usize)>>,
    result: mpsc::Receiver<Result<Outcome>>,
}

impl Job {
    fn start(
        step: Progress<'static>,
        run: impl FnOnce(&Control<'_>) -> Result<Outcome> + Send + 'static,
    ) -> Result<Self> {
        let (tx, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new((0, 0)));
        let stop = cancel.clone();
        let state = progress.clone();
        std::thread::Builder::new().spawn(move || {
            let result = run(&Control {
                cancel: &stop,
                progress: &|done, total| {
                    *state.lock().unwrap() = (done, total);
                },
            });
            let _ = tx.send(result);
        })?;
        Ok(Self {
            step,
            cancel,
            progress,
            result,
        })
    }

    fn poll(&self, ctx: &egui::Context) -> Option<Result<Outcome>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                "MA Client operation stopped unexpectedly."
            ))),
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                None
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Answer {
    Cancel,
    Keep,
    Update,
}

fn prompt(
    ctx: &egui::Context,
    trigger: Trigger,
    current: &str,
    release: &str,
    size: u64,
    notes: &str,
) -> Option<Answer> {
    let launch = trigger == Trigger::Launch;
    let id = egui::Id::new("ma-update");
    let opening = ctx.memory(|mem| mem.top_modal_layer().is_none_or(|layer| layer.id != id));
    let modal = egui::Modal::new(id).show(ctx, |ui| {
        ui.set_width(440.);
        ui.heading(format!("Update MA Client to {release}?"));
        ui.label(format!(
            "Installed {current}  ·  Download {:.1} MiB",
            size as f64 / 1048576.
        ));
        if !notes.is_empty() {
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 200.).max(60.))
                .show(ui, |ui| {
                    ui.label(notes);
                });
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            let cancel = ui.button("Cancel");
            if opening {
                cancel.request_focus();
            }
            let keep = ui.button(if launch {
                "Launch installed version"
            } else {
                "Keep installed version"
            });
            let update = ui.button(if launch {
                "Update and launch"
            } else {
                "Update"
            });
            if cancel.clicked() {
                Some(Answer::Cancel)
            } else if keep.clicked() && !keep.double_clicked() && !keep.triple_clicked() {
                Some(Answer::Keep)
            } else if update.clicked() && !update.double_clicked() && !update.triple_clicked() {
                Some(Answer::Update)
            } else {
                None
            }
        })
        .inner
    });
    if modal.should_close()
        || ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested())
    {
        Some(Answer::Cancel)
    } else if modal.is_top_modal && !modal.any_popup_open {
        modal.inner
    } else {
        None
    }
}

#[derive(Default)]
pub(super) struct Dialog {
    // None is the advanced local selection and recovery dialog.
    trigger: Option<Trigger>,
    local_launch: bool,
    local: Option<Local>,
    offer: Option<Box<Offer>>,
    rollback: bool,
    job: Option<Job>,
    error: Option<String>,
    include_prereleases: Option<bool>,
    preference_error: Option<String>,
    recheck: bool,
}

impl Dialog {
    pub(super) fn open() -> Self {
        let mut dialog = Self::default();
        if !ma_update::configured() {
            return dialog;
        }
        match ma_update::include_prereleases() {
            Ok(value) => dialog.include_prereleases = Some(value),
            Err(error) => {
                dialog.preference_error =
                    Some(format!("Could not read update settings. {error:#}"));
            }
        }
        dialog.begin(Job::start(
            Progress::Pending("Verifying installed MA Client…"),
            |control| Local::read(control).map(Outcome::Local),
        ));
        dialog
    }

    pub(super) fn is_launch(&self) -> bool {
        self.trigger == Some(Trigger::Launch)
    }

    pub(super) fn is_local_launch(&self) -> bool {
        self.local_launch
    }

    pub(super) fn working(&self) -> bool {
        self.job.is_some()
    }

    pub(super) fn cancel(&self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    // The release index controls downloads. Keep verifying the installed
    // executable on the worker without polling the index or changing check times.
    pub(super) fn launch(updates_available: bool) -> Self {
        if updates_available {
            return Self::start(Trigger::Launch);
        }
        let mut dialog = Self {
            trigger: Some(Trigger::Launch),
            local_launch: true,
            ..Self::default()
        };
        dialog.begin(Job::start(
            Progress::Pending("Verifying installed MA Client…"),
            |control| {
                check(
                    Trigger::Launch,
                    ma_update::current(control)?,
                    control,
                    || Ok(None),
                )
            },
        ));
        dialog
    }

    pub(super) fn start(trigger: Trigger) -> Self {
        let mut dialog = Self {
            trigger: Some(trigger),
            ..Self::default()
        };
        let step = if trigger == Trigger::Install {
            Progress::Installing("Installing MA Client…")
        } else {
            Progress::Pending("Checking MA Client…")
        };
        dialog.begin(Job::start(step, move |control| {
            let installed = ma_update::current(control)?;
            let result = check(trigger, installed, control, || {
                if !ma_update::begin_check(trigger == Trigger::Launch)? {
                    return Ok(None);
                }
                ma_update::check_for_update(control, trigger == Trigger::Startup)
            });
            // A newer withdrawal cancels the offer. Only a pending launch
            // can continue, with a fresh local check and no download.
            if !matches!(ma_update::cached_availability(), Ok(Some(true))) {
                return Ok(Outcome::Unavailable);
            }
            result
        }));
        dialog
    }

    // Checking in the background never takes focus, installs or changes
    // selection. Only a signed upgrade needs a foreground decision.
    pub(super) fn startup_pending(&mut self, ctx: &egui::Context) -> bool {
        let Some(job) = &self.job else { return false };
        let Some(result) = job.poll(ctx) else {
            return true;
        };
        if !job.cancel.load(Ordering::Relaxed)
            && let Ok(Outcome::Update(offer)) = result
        {
            self.offer = Some(offer);
        }
        self.job = None;
        false
    }

    pub(super) fn has_offer(&self) -> bool {
        self.offer.is_some()
    }

    fn begin(&mut self, result: Result<Job>) {
        self.error = None;
        match result {
            Ok(job) => self.job = Some(job),
            Err(error) => self.error = Some(format!("{error:#}")),
        }
    }

    fn review(&mut self, ctx: &egui::Context, trigger: Trigger) -> Action {
        let Some(offer) = &self.offer else {
            return Action::Close;
        };
        let plan = &offer.plan;
        let Some(answer) = prompt(
            ctx,
            trigger,
            &offer.installed.0.release,
            plan.release(),
            plan.size(),
            plan.notes(),
        ) else {
            return Action::Stay;
        };
        let offer = self.offer.take().unwrap();
        match answer {
            Answer::Cancel => Action::Close,
            Answer::Keep => Action::Managed(offer.installed.1, trigger, None),
            Answer::Update => {
                self.begin(Job::start(
                    Progress::Installing("Updating MA Client…"),
                    move |control| ma_update::install(&offer.plan, control).map(Outcome::Selected),
                ));
                ctx.request_repaint();
                Action::Stay
            }
        }
    }

    fn answer(&mut self, approved: bool) {
        if !std::mem::take(&mut self.rollback) || !approved {
            return;
        }
        let Some(expected) = self.local.as_ref().and_then(|l| l.previous.clone()) else {
            return;
        };
        self.begin(Job::start(
            Progress::Installing("Restoring previous MA Client…"),
            move |control| {
                ensure!(
                    ma_update::previous()?.as_ref() == Some(&expected),
                    "The previous release changed. Reopen MA Client to review it again."
                );
                ma_update::rollback(control).map(Outcome::Selected)
            },
        ));
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        if let Some(yes) = confirmation(ctx, "Restore previous version", |ui| {
            ui.heading("Roll back MA Client?");
            if let Some(previous) = self.local.as_ref().and_then(|l| l.previous.as_ref()) {
                ui.label(format!("Verify and select version {}.", previous.release));
            }
        }) {
            self.answer(yes);
            ctx.request_repaint();
        }
    }

    fn close_choices(&self) -> Action {
        if self.recheck
            && self
                .local
                .as_ref()
                .is_some_and(|l| matches!(l.current, Ok(Some(_))))
        {
            Action::Recheck
        } else {
            Action::Close
        }
    }

    fn choices(
        &mut self,
        ui: &mut Ui,
        manual: Option<&Path>,
        save: impl FnOnce(bool) -> Result<()>,
    ) -> Action {
        if back_link(ui, true, true) {
            return self.close_choices();
        }
        ui.heading("MA Client");
        if !ma_update::configured() {
            ui.label("Use a local build for your system. Managed downloads are unavailable on this platform.");
        }
        if let Some(local) = &self.local
            && !matches!(local.current, Ok(None))
        {
            match &local.current {
                Ok(Some((asset, path))) => {
                    ui.colored_label(MINT, format!("Installed  ·  {} verified", asset.release));
                    super::Session::path_line(ui, path);
                }
                Err(error) => {
                    ui.colored_label(GOLD, format!("Installed MA Client unavailable. {error:#}"));
                }
                Ok(None) => {}
            }
            let mut selected = None;
            ui.horizontal_wrapped(|ui| {
                if let Ok(Some((_, path))) = &local.current
                    && primary(ui, "Use installed version", true)
                {
                    selected = Some(path.clone());
                }
                if let Some(previous) = &local.previous
                    && ui
                        .button(format!("Roll back to {}", previous.release))
                        .clicked()
                {
                    self.rollback = true;
                }
            });
            if let Some(path) = selected {
                return Action::Select(path, true);
            }
        }
        if let Some(error) = &self.error {
            ui.colored_label(GOLD, error);
        }
        if let Some(mut enabled) = self.include_prereleases {
            ui.separator();
            if ui.checkbox(&mut enabled, "Include pre-releases").changed() {
                match save(enabled) {
                    Ok(()) => {
                        self.include_prereleases = Some(enabled);
                        self.preference_error = None;
                        self.recheck = true;
                    }
                    Err(error) => {
                        self.preference_error =
                            Some(format!("Could not save update settings. {error:#}"));
                    }
                }
            }
            ui.colored_label(MUTED, "Turning this off won’t downgrade MA Client.");
        }
        if let Some(error) = &self.preference_error {
            ui.colored_label(GOLD, error);
        }
        ui.separator();
        if let Some(path) = manual {
            ui.label("Current local executable");
            super::Session::path_line(ui, path);
        }
        if ui.button("Choose a local executable").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .set_title("Choose a trusted MA Client executable")
                .pick_file()
        {
            return Action::Select(path, false);
        }
        ui.colored_label(
            MUTED,
            "Choose only a client you trust. Local files stay outside managed updates.",
        );
        Action::Stay
    }

    fn finish(&mut self, result: Result<Outcome>) -> Action {
        match result {
            Ok(Outcome::Unavailable) => return Action::Unavailable,
            Ok(Outcome::Local(local)) => self.local = Some(local),
            Ok(Outcome::Update(offer)) => self.offer = Some(offer),
            Ok(Outcome::Selected(path)) => {
                return match self.trigger {
                    Some(trigger) => Action::Managed(path, trigger, None),
                    None => Action::Select(path, true),
                };
            }
            Ok(Outcome::Existing(path, note)) => {
                return match self.trigger {
                    Some(trigger @ (Trigger::Switch | Trigger::Launch)) => {
                        Action::Managed(path, trigger, note)
                    }
                    _ => Action::Close,
                };
            }
            Ok(Outcome::Skip) => return Action::Close,
            Err(error) if self.trigger.is_some() => return Action::Error(format!("{error:#}")),
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        Action::Stay
    }

    pub(super) fn draw(&mut self, ctx: &egui::Context, manual: Option<&Path>) -> Action {
        if self.rollback {
            self.confirm(ctx);
            return Action::Stay;
        }
        if let Some(trigger) = self.trigger {
            if let Some(error) = self.error.take() {
                return Action::Error(error);
            }
            if self.offer.is_some() {
                return self.review(ctx, trigger);
            }
            if self.job.is_none() {
                return Action::Close;
            }
        }
        if let Some(job) = &self.job {
            let progress = *job.progress.lock().unwrap();
            super::install_progress(ctx, job.step, &job.cancel, progress);
            // Handle dismissal before a simultaneous successful launch check.
            let Some(result) = job.poll(ctx) else {
                return Action::Stay;
            };
            let cancelled = job.cancel.load(Ordering::Relaxed);
            self.job = None;
            ctx.request_repaint();
            if cancelled {
                return Action::Close;
            }
            return self.finish(result);
        }
        let modal = egui::Modal::new(egui::Id::new("ma-client")).show(ctx, |ui| {
            ui.set_width(440.);
            let available = (ctx.content_rect().height() - 80.).max(120.);
            egui::ScrollArea::vertical()
                .min_scrolled_height(available)
                .max_height(available)
                .show(ui, |ui| {
                    self.choices(ui, manual, ma_update::set_include_prereleases)
                })
                .inner
        });
        if ctx.input(|i| i.viewport().close_requested()) {
            return Action::Close;
        }
        if modal.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return self.close_choices();
        }
        modal.inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;

    fn asset(release: &str) -> Asset {
        Asset {
            release: release.into(),
            size: 10,
            sha256: "0".repeat(64),
            target: "synthetic".into(),
        }
    }

    fn local_dialog() -> Dialog {
        Dialog {
            local: Some(Local {
                current: Ok(Some((asset("1.0.1"), "synthetic-client.exe".into()))),
                previous: Some(asset("1.0.0")),
            }),
            ..Default::default()
        }
    }

    fn frame(s: &mut Session, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(585., 450.),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                assert_eq!(
                    s.draw(ui, "Not checked", None, None),
                    crate::session::Action::Stay
                );
            },
        );
        out.textures_delta.clear();
        out
    }

    fn click(output: &egui::FullOutput, label: &str) -> Vec<egui::Event> {
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("visible action");
        let mut events = vec![egui::Event::PointerMoved(pos)];
        events.extend([true, false].map(|pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }));
        events
    }

    fn accept_risk(s: &mut Session, ctx: &egui::Context) {
        for _ in 0..3 {
            frame(s, ctx, vec![]);
        }
        let out = frame(s, ctx, vec![]);
        assert!(s.native.is_none() && !s.active() && s.proxy_child.is_none());
        let label = match s.selection {
            Some(super::super::ClientSelection::Install) => "Accept and install",
            _ => "Accept and use",
        };
        frame(s, ctx, click(&out, label));
    }

    #[test]
    fn disabled_downloads_ignore_clicks_until_a_refresh() {
        let mut s = Session::default();
        s.downloads.proxy_listed = true;
        let ctx = egui::Context::default();
        crate::view::theme(&ctx);
        frame(&mut s, &ctx, vec![]);
        let out = frame(&mut s, &ctx, vec![]);
        frame(&mut s, &ctx, click(&out, "MA Client"));
        assert!(s.selection.is_none() && s.ma_dialog.is_none());
        frame(&mut s, &ctx, click(&out, "Install"));
        assert!(s.proxy_child.is_none() && s.managed.is_none());
        s.downloads.ma = true;
        let enabled = frame(&mut s, &ctx, vec![]);
        frame(&mut s, &ctx, click(&enabled, "MA Client"));
        assert!(s.selection.is_some());
        s.set_downloads(Default::default());
        assert!(s.selection.is_none());
        s.downloads.ma = true;
        s.client_action(Dialog::default().finish(Ok(Outcome::Unavailable)));
        assert!(!s.downloads.ma && !s.active());
    }

    #[test]
    fn prereleases_save_on_click_and_only_recheck_on_return() {
        let ctx = egui::Context::default();
        crate::view::theme(&ctx);
        let mut dialog = local_dialog();
        let mut saved = Vec::new();
        let mut render = |dialog: &mut Dialog, events, fail: bool| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        crate::DEFAULT_SIZE,
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let action = dialog.choices(ui, None, |value| {
                        ensure!(!fail, "read only");
                        saved.push(value);
                        Ok(())
                    });
                    assert!(matches!(action, Action::Stay));
                },
            );
            out.textures_delta.clear();
            out
        };
        dialog.include_prereleases = Some(false);
        let label = "Include pre-releases";
        let out = render(&mut dialog, vec![], false);
        render(&mut dialog, click(&out, label), true);
        assert_eq!(dialog.include_prereleases, Some(false));
        assert!(dialog.preference_error.is_some());
        assert!(matches!(dialog.close_choices(), Action::Close));
        for enabled in [true, false] {
            dialog.recheck = false;
            let out = render(&mut dialog, vec![], false);
            render(&mut dialog, click(&out, label), false);
            assert_eq!(dialog.include_prereleases, Some(enabled));
            assert!(dialog.preference_error.is_none());
            assert!(dialog.job.is_none() && !dialog.rollback);
            assert!(matches!(dialog.close_choices(), Action::Recheck));
        }
        assert_eq!(saved, [true, false]);
        dialog.local.as_mut().unwrap().current = Ok(None);
        assert!(matches!(dialog.close_choices(), Action::Close));
    }

    #[test]
    fn prerelease_change_leaves_manual_executable_alone() {
        let manual = PathBuf::from("custom-client.exe");
        let mut s = Session {
            visible: true,
            native: Some(manual.clone()),
            ma_dialog: Some(local_dialog()),
            ..Default::default()
        };
        s.downloads.ma = true;
        s.client_action(Action::Recheck);
        assert_eq!(s.native.as_ref(), Some(&manual));
        assert!(s.automatic.is_none() && s.ma_dialog.is_none() && !s.active());
    }

    #[test]
    fn short_progress_view_does_not_clip_the_client_actions() {
        let mut s = Session {
            ma_dialog: Some(local_dialog()),
            native: Some("custom-client.exe".into()),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        crate::view::theme(&ctx);
        let (_tx, result) = mpsc::channel();
        s.ma_dialog.as_mut().unwrap().include_prereleases = Some(false);
        s.ma_dialog.as_mut().unwrap().job = Some(Job {
            step: Progress::Pending("Checking"),
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new((0, 0))),
            result,
        });
        for _ in 0..4 {
            frame(&mut s, &ctx, vec![]);
        }
        s.ma_dialog.as_mut().unwrap().job = None;
        for _ in 0..4 {
            frame(&mut s, &ctx, vec![]);
        }
        let output = frame(&mut s, &ctx, vec![]);
        for label in [
            "Use installed version",
            "Include pre-releases",
            "Current local executable",
            "custom-client.exe",
            "Choose a local executable",
        ] {
            assert!(
                output.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(t) if t.galley.text() == label
                    && shape.clip_rect.contains_rect(t.visual_bounding_rect())
                )),
                "Clipped {label}"
            );
        }
    }

    #[test]
    fn selecting_installed_copy_uses_p99_without_launching_or_confirming_sso() {
        let mut s = Session {
            ma_dialog: Some(local_dialog()),
            offline: true,
            ..Default::default()
        };
        assert!(s.launch_game().is_err());
        let ctx = egui::Context::default();
        crate::view::theme(&ctx);
        frame(&mut s, &ctx, vec![]);
        let output = frame(&mut s, &ctx, vec![]);
        frame(&mut s, &ctx, click(&output, "Use installed version"));
        accept_risk(&mut s, &ctx);
        assert!(s.ma_dialog.is_none());
        assert_eq!(s.native, Some("synthetic-client.exe".into()));
        assert!(!s.offline && !s.active() && s.proxy_child.is_none());
    }

    #[test]
    #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
    fn missing_or_corrupt_current_allows_only_reviewed_recovery() -> Result<()> {
        use eq_install::ma_store;
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let previous = Asset {
            release: "1.0.0".into(),
            target: ma_store::host_target()?.into(),
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        };
        let next = Asset {
            release: "1.0.1".into(),
            ..previous.clone()
        };
        let old = ma_store::install(root, &previous, &b"abc"[..], &control)?;
        let active = ma_store::install(root, &next, &b"abc"[..], &control)?;
        for missing in [false, true] {
            if missing {
                std::fs::remove_file(&active)?;
            } else {
                std::fs::write(&active, b"bad")?;
            }
            let current = ma_store::current(root, &control);
            assert!(current.is_err());
            let mut s = Session {
                ma_dialog: Some(Dialog {
                    local: Some(Local {
                        current,
                        previous: Some(previous.clone()),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let ctx = egui::Context::default();
            crate::view::theme(&ctx);
            frame(&mut s, &ctx, vec![]);
            let output = frame(&mut s, &ctx, vec![]);
            assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text() == "Use installed version"
            )));
            frame(&mut s, &ctx, click(&output, "Roll back to 1.0.0"));
            let dialog = s.ma_dialog.as_mut().unwrap();
            assert!(dialog.rollback);
            dialog.answer(false);
            assert!(dialog.job.is_none() && s.native.is_none());
            assert!(ma_store::current(root, &control).is_err());
        }
        assert_eq!(ma_store::rollback(root, &control)?, old);
        Ok(())
    }

    #[test]
    fn declining_rollback_keeps_the_verified_copy_and_starts_no_work() {
        let mut dialog = local_dialog();
        dialog.rollback = true;
        dialog.answer(false);
        assert!(dialog.job.is_none() && !dialog.rollback);
        assert_eq!(
            dialog.local.unwrap().current.unwrap().unwrap().0.release,
            "1.0.1"
        );
    }

    #[test]
    fn worker_reports_progress_and_honors_cancellation() -> Result<()> {
        let (tx, rx) = mpsc::channel();
        let job = Job::start(Progress::Pending("test"), move |control| {
            (control.progress)(128, 1024);
            tx.send(())?;
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            while !control.cancel.load(Ordering::Relaxed) {
                ensure!(
                    std::time::Instant::now() < deadline,
                    "Cancellation timed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(Outcome::Skip)
        })?;
        rx.recv_timeout(Duration::from_secs(2))?;
        assert_eq!(*job.progress.lock().unwrap(), (128, 1024));
        job.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            job.result.recv_timeout(Duration::from_secs(2))??,
            Outcome::Skip
        ));
        Ok(())
    }

    #[test]
    fn missing_client_only_checks_after_install_consent_and_cancellation_precedes_check() {
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|_, _| {},
        };
        let skip = || panic!("unexpected release check");
        assert!(matches!(
            check(Trigger::Startup, None, &control, skip),
            Ok(Outcome::Skip)
        ));
        assert!(check(Trigger::Launch, None, &control, skip).is_err());
        assert!(check(Trigger::Switch, None, &control, skip).is_err());
        assert!(
            check(
                Trigger::Install,
                Some((asset("1.0.0"), "existing.exe".into())),
                &control,
                skip,
            )
            .is_err()
        );
        let mut requested = false;
        assert!(
            check(Trigger::Install, None, &control, || {
                requested = true;
                anyhow::bail!("offline")
            })
            .is_err()
        );
        assert!(requested);
        cancel.store(true, Ordering::Relaxed);
        assert!(check(Trigger::Install, None, &control, skip).is_err());
    }

    #[test]
    fn offline_or_recent_check_preserves_verified_copy_and_launch_intent() {
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let exe = PathBuf::from("synthetic-client.exe");
        for trigger in [Trigger::Startup, Trigger::Switch, Trigger::Launch] {
            for offline in [false, true] {
                let result = check(
                    trigger,
                    Some((asset("1.0.0"), exe.clone())),
                    &control,
                    || {
                        ensure!(!offline, "offline");
                        Ok(None)
                    },
                );
                let mut dialog = Dialog {
                    trigger: Some(trigger),
                    ..Default::default()
                };
                match dialog.finish(result) {
                    Action::Close => assert_eq!(trigger, Trigger::Startup),
                    Action::Managed(path, why, note) => {
                        assert_ne!(trigger, Trigger::Startup);
                        assert_eq!(why, trigger);
                        assert_eq!(path, exe);
                        assert_eq!(note.is_some(), offline);
                    }
                    _ => panic!("unexpected action"),
                }
                assert!(!dialog.has_offer() && dialog.job.is_none());
            }
        }
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[ignore = "Downloads the signed Windows MA Client to a temporary profile. Never runs it."]
    fn live_ma_client_switch_and_startup() -> Result<()> {
        use eq_install::{config_dir, transfer_settings_path, transfers};
        use std::{env, fs, process::Command, thread, time::Instant};

        // Set LOCALAPPDATA on the child only, before any settings are read.
        const CHILD: &str = "EQ_MA_DIALOG_TEST_ROOT";
        let Some(dir) = env::var_os(CHILD) else {
            let temp = tempfile::tempdir()?;
            let status = Command::new(env::current_exe()?)
                .args([
                    "--ignored",
                    "--exact",
                    "session::ma_client::tests::live_ma_client_switch_and_startup",
                    "--nocapture",
                ])
                .env(CHILD, temp.path())
                .env("LOCALAPPDATA", temp.path())
                .status()?;
            ensure!(status.success());
            ensure!(
                temp.path()
                    .join("eq-launcher/ma-client/stable.json")
                    .is_file()
            );
            return Ok(());
        };
        let dir = PathBuf::from(dir);
        ensure!(dir.is_absolute() && config_dir()? == dir.join("eq-launcher"));
        ensure!(
            fs::read_dir(&dir)?.next().is_none(),
            "Expected an empty test profile"
        );
        transfers::save(
            &transfer_settings_path()?,
            transfers::Settings {
                max_download_mb_per_sec: 60,
                ..Default::default()
            },
        )?;
        let store = config_dir()?.join("ma-client");
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        ensure!(ma_update::current(&control)?.is_none());
        let mut session = Session::default();
        session.downloads.ma = ma_update::refresh_availability(&control)?;
        // The availability check already cached the signed index. Accepting
        // the risk must precede any installation or client download.
        ensure!(session.downloads.ma && store.join("stable.json").is_file());
        let entries = || -> std::io::Result<std::collections::BTreeSet<_>> {
            fs::read_dir(&store)?
                .map(|e| e.map(|entry| entry.file_name()))
                .collect()
        };
        let before = entries()?;
        let ctx = egui::Context::default();
        crate::view::theme(&ctx);
        frame(&mut session, &ctx, vec![]);
        let out = frame(&mut session, &ctx, vec![]);
        frame(&mut session, &ctx, click(&out, "MA Client"));
        ensure!(session.selection.is_some() && session.ma_dialog.is_none());
        ensure!(entries()? == before && ma_update::current(&control)?.is_none());
        accept_risk(&mut session, &ctx);
        let deadline = Instant::now() + Duration::from_secs(300);
        while let Some(dialog) = &session.ma_dialog {
            ensure!(
                !dialog.has_offer() && dialog.job.is_some(),
                "Unexpected first-install prompt"
            );
            ensure!(Instant::now() < deadline, "MA Client download timed out");
            thread::sleep(Duration::from_millis(50));
            frame(&mut session, &ctx, vec![]);
        }
        ensure!(
            session.managed_client && !session.active() && session.proxy_child.is_none(),
            "MA Client setup failed: {:?}",
            session.message
        );
        let installed = ma_update::current(&control)?.expect("verified first installation");
        ensure!(session.native.as_ref() == Some(&installed.1));
        ensure!(
            store.join("stable.json").is_file(),
            "Expected the live signed index"
        );
        let stamp = store.join("last-check.json");
        let first = fs::read(&stamp)?;
        thread::sleep(Duration::from_millis(1050));
        // Reopen Play with Titanium selected. Startup checks installed MA
        // releases independently of whichever client the player uses.
        let mut startup = Session {
            visible: true,
            downloads: session.downloads,
            ..Default::default()
        };
        startup.start_auto_update();
        let deadline = Instant::now() + Duration::from_secs(60);
        while startup.automatic.is_some() {
            ensure!(Instant::now() < deadline, "Startup check timed out");
            thread::sleep(Duration::from_millis(50));
            frame(&mut startup, &ctx, vec![]);
            ensure!(startup.ma_dialog.is_none() && startup.selection.is_none());
            ensure!(startup.native.is_none() && !startup.active());
        }
        ensure!(startup.message.is_none() && fs::read(stamp)? != first);
        ensure!(
            !ma_update::begin_check(true)?,
            "Expected recent launch check suppression"
        );
        ensure!(ma_update::previous()?.is_none());
        ensure!(ma_update::current(&control)?.as_ref() == Some(&installed));
        eprintln!(
            "Verified MA Client {} ({} bytes), silent startup and launch throttling.",
            installed.0.release, installed.0.size
        );
        Ok(())
    }

    #[test]
    fn startup_waits_quietly_and_discards_a_failed_check() {
        let ctx = egui::Context::default();
        let (tx, result) = mpsc::channel();
        let mut dialog = Dialog {
            trigger: Some(Trigger::Startup),
            job: Some(Job {
                step: Progress::Pending("Checking"),
                cancel: Arc::new(AtomicBool::new(false)),
                progress: Arc::new(Mutex::new((0, 0))),
                result,
            }),
            ..Default::default()
        };
        assert!(dialog.startup_pending(&ctx));
        assert!(!dialog.has_offer());
        tx.send(Err(anyhow::anyhow!("offline"))).unwrap();
        assert!(!dialog.startup_pending(&ctx));
        assert!(!dialog.has_offer() && dialog.error.is_none() && dialog.job.is_none());
        assert!(matches!(dialog.draw(&ctx, None), Action::Close));
    }

    #[test]
    fn cancellation_wins_over_a_completed_launch_check() {
        let (tx, result) = mpsc::channel();
        tx.send(Ok(Outcome::Existing("installed.exe".into(), None)))
            .unwrap();
        let mut dialog = Dialog {
            trigger: Some(Trigger::Launch),
            job: Some(Job {
                step: Progress::Pending("Checking"),
                cancel: Arc::new(AtomicBool::new(false)),
                progress: Arc::new(Mutex::new((0, 0))),
                result,
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut action = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                events: vec![key(egui::Key::Escape)],
                ..Default::default()
            },
            |ui| {
                if action.is_none() {
                    action = Some(dialog.draw(ui.ctx(), None));
                }
            },
        );
        out.textures_delta.clear();
        assert!(matches!(action, Some(Action::Close)));
    }

    #[test]
    fn launch_offer_distinguishes_cancellation_keep_and_explicit_update() {
        for (label, expected) in [
            ("Escape", Answer::Cancel),
            ("Enter", Answer::Cancel),
            ("Launch installed version", Answer::Keep),
            ("Update and launch", Answer::Update),
        ] {
            let ctx = egui::Context::default();
            crate::view::theme(&ctx);
            let mut answer = None;
            let mut show = |events| {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        answer = answer.or_else(|| {
                            prompt(ui.ctx(), Trigger::Launch, "1.0.0", "1.0.1", 4096, "notes")
                        });
                    },
                );
                out.textures_delta.clear();
                out
            };
            for _ in 0..3 {
                show(vec![]);
            }
            let output = show(vec![]);
            show(match label {
                "Escape" => vec![key(egui::Key::Escape)],
                "Enter" => vec![key(egui::Key::Enter)],
                _ => click(&output, label),
            });
            assert_eq!(answer, Some(expected), "{label}");
        }
    }
}
