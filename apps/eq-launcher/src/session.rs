//! Explicit Play and standalone proxy handoff. No credentials or automatic login.
use crate::{job::Downloads, utility_setup::Job, view::*};
use anyhow::{Result, ensure};
use eframe::egui::{self, Ui};
use eq_install::play;
use eq_install::play::choice::Choice;
use std::{
    path::{Path, PathBuf},
    process::Child,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

mod ma_client;
mod remembered;
#[cfg(test)]
mod tests;
mod utilities;

#[derive(Clone, Copy)]
pub(super) enum Progress<'a> {
    Pending(&'a str),
    Installing(&'a str),
}

pub(super) fn install_progress(
    ctx: &egui::Context,
    step: Progress<'_>,
    cancel: &AtomicBool,
    (done, total): (usize, usize),
) {
    let (Progress::Pending(title) | Progress::Installing(title)) = step;
    let closing = ctx.input(|i| i.viewport().close_requested());
    if closing {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
    }
    let modal = egui::Modal::new(egui::Id::new("play-install")).show(ctx, |ui| {
        ui.set_width(440.);
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(title);
            if cancel.load(Ordering::Relaxed) {
                ui.label("Cancelling…");
            } else if ui.button("Cancel").clicked() {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        if total > 0 {
            ui.add(
                egui::ProgressBar::new(done as f32 / total as f32)
                    .text(transfer_amount(done, total)),
            );
        }
    });
    // Escape can still dismiss a pending launch check, including on its
    // first frame. Once we're installing, leave the transfer running.
    let escape = matches!(step, Progress::Pending(_))
        && !modal.any_popup_open
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if closing || modal.backdrop_response.clicked() || escape {
        cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Stay,
    Seeding,
    Files,
    Change,
    Install,
}

enum ClientSelection {
    Install,
    Managed,
    Local(PathBuf, bool),
}

#[derive(Default)]
pub struct Session {
    pub(super) tool_section: eq_install::manifest::v2::ToolSection,
    pub(super) client_section: eq_install::manifest::v2::ClientRow,
    pub visible: bool,
    pub(super) downloads: Downloads,
    pub(super) checking_ma: bool,
    root: PathBuf,
    updates: crate::server_files::Updates,
    updating: bool,
    transfer_editor: Option<crate::transfer_limits::Editor>,
    native: Option<PathBuf>,
    client_file: Option<PathBuf>,
    restoring: Option<remembered::Load>,
    managed_client: bool,
    manual_saved: bool,
    alternate: Option<Choice>,
    ma_dialog: Option<ma_client::Dialog>,
    automatic: Option<ma_client::Dialog>,
    selection: Option<ClientSelection>,
    offline: bool,
    utilities: utilities::Installed,
    utility_check: Option<utilities::Check>,
    managed: Option<Job>,
    proxy_child: Option<Child>,
    ninja_child: Option<Child>,
    game: Option<Child>,
    message: Option<String>,
}

impl Session {
    pub(super) fn set_downloads(&mut self, downloads: Downloads) {
        // Versions are not part of Downloads. Even an identical refresh can
        // change an offer, including while the initial check is still running.
        if self.utility_check.is_some() || self.utilities.proxy || self.utilities.ninja {
            self.check_utilities();
        }
        self.downloads = downloads;
        if !downloads.ma {
            self.automatic = None;
            if !self
                .ma_dialog
                .as_ref()
                .is_some_and(ma_client::Dialog::is_local_launch)
            {
                self.ma_dialog = None;
            }
            self.selection = None;
        }
    }

    fn launch_notice(&self) -> Option<&str> {
        self.message.as_deref().or_else(|| {
            (self.is_ma() && !self.downloads.ma).then_some(if self.checking_ma {
                "Checking MA Client availability…"
            } else {
                "MA Client downloads are paused. You can still play the installed version."
            })
        })
    }

    pub(super) fn can_restart(&self) -> bool {
        self.can_refresh_inventory()
            && self.automatic.is_none()
            && self.restoring.is_none()
            && self.transfer_editor.is_none()
            && !self.updates.visible()
    }

    pub fn start_auto_update(&mut self) {
        if self.downloads.ma
            && eq_install::ma_update::configured()
            && self.visible
            && !self.active()
            && (self.native.is_none() || self.managed_client)
        {
            self.automatic = Some(ma_client::Dialog::start(ma_client::Trigger::Startup));
        }
    }

    pub(super) fn can_refresh_inventory(&self) -> bool {
        !self.updating
            && self.ma_dialog.is_none()
            && self.selection.is_none()
            && self.managed.is_none()
    }

    fn select_client(&mut self, path: PathBuf) {
        self.native = Some(path);
        self.offline = false;
        self.message = None;
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn is_ma(&self) -> bool {
        self.native.is_some()
    }

    pub(super) fn managed_updated(&mut self, path: PathBuf) {
        self.automatic = None;
        if self.managed_client {
            self.native = Some(path);
        }
    }

    pub fn manual_client(&self, root: &Path) -> Option<PathBuf> {
        if self.root == root && !self.managed_client {
            self.native.clone()
        } else {
            None
        }
    }

    pub fn show(&mut self, root: &Path) {
        self.enter(root);
        self.updates.open(&self.root);
    }

    /// Restore a remembered installation without contacting the update site.
    pub fn resume(&mut self, root: &Path) {
        self.enter(root);
        self.updates.resume(&self.root);
    }

    fn enter(&mut self, root: &Path) {
        if self.root != root {
            if let Some(child) = self.ninja_child.take() {
                utilities::detach(child);
            }
            *self = Self {
                root: root.to_owned(),
                downloads: self.downloads,
                checking_ma: self.checking_ma,
                tool_section: self.tool_section.clone(),
                client_section: self.client_section.clone(),
                ..Default::default()
            };
        }
        self.updating = false;
        self.visible = true;
    }

    pub fn take_inventory_change(&mut self) -> bool {
        std::mem::take(&mut self.updates.changed)
    }

    pub fn active(&self) -> bool {
        self.game.is_some()
    }

    pub(super) fn working(&self) -> bool {
        self.managed.is_some()
            || self
                .ma_dialog
                .as_ref()
                .is_some_and(ma_client::Dialog::working)
    }

    pub(super) fn cancel_work(&mut self) {
        if let Some(task) = &self.managed {
            task.cancel();
        }
        if let Some(dialog) = &self.ma_dialog {
            dialog.cancel();
        }
    }

    #[cfg(test)]
    pub(super) fn set_managed_for_test(&mut self, job: Option<Job>) {
        self.managed = job;
    }

    #[cfg(test)]
    pub(super) fn managed_cancelled_for_test(&self) -> bool {
        self.managed.as_ref().is_some_and(Job::cancelled)
    }

    fn preview_game(&self) -> Result<play::Plan> {
        self.check_remembered_client()?;
        ensure!(!self.active(), "A game launch is already active.");
        if let Some(client) = &self.native {
            let mode = if self.offline {
                play::NativeMode::Offline
            } else {
                play::NativeMode::P99
            };
            play::preview_native(&self.root, client, mode)
        } else {
            play::preview(&self.root, None)
        }
    }

    fn launch_game(&mut self) -> Result<()> {
        self.launch_plan(self.preview_game()?)
    }

    fn launch_plan(&mut self, plan: play::Plan) -> Result<()> {
        ensure!(
            self.can_refresh_inventory() && self.restoring.is_none() && !self.active(),
            "Finish the current setup first."
        );
        eq_install::titanium::profile::check_launch(plan.root(), plan.native_mode(), false)?;
        self.game = Some(play::launch(&plan)?);
        self.message = Some("Game started. You can leave the launcher open.".into());
        Ok(())
    }

    fn alternate_name(&self) -> Option<&'static str> {
        if self.is_ma() {
            Some("Launch Titanium Client")
        } else if self.alternate.is_some() {
            Some("Launch MA Client")
        } else {
            None
        }
    }

    fn launch_alternate(&mut self) -> Result<()> {
        ensure!(
            self.can_refresh_inventory() && !self.active() && self.restoring.is_none(),
            "Finish the current setup first."
        );
        if self.is_ma() {
            return self.launch_plan(play::preview(&self.root, None)?);
        }
        match &self.alternate {
            Some(Choice::Managed) => {
                self.automatic = None;
                // Launch verifies the installed release and never installs a missing client.
                self.ma_dialog = Some(ma_client::Dialog::launch(self.downloads.ma));
                Ok(())
            }
            Some(Choice::Manual(path)) => {
                let Some(file) = &self.client_file else {
                    anyhow::bail!("Select MA Client again.")
                };
                ensure!(
                    play::choice::alternate(file, &self.root)?
                        == Some(Choice::Manual(path.canonicalize()?)),
                    "Saved client changed. Select the executable again."
                );
                self.launch_plan(play::preview_native(
                    &self.root,
                    path,
                    play::NativeMode::P99,
                )?)
            }
            _ => anyhow::bail!("Select MA Client and accept the warning first."),
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        use eq_install::manifest::v2::Tool;
        for (child, tool) in [
            (&mut self.game, None),
            (&mut self.proxy_child, Some(Tool::Proxy)),
            (&mut self.ninja_child, Some(Tool::NinjaLooter)),
        ] {
            let Some(running) = child else { continue };
            match running.try_wait() {
                Ok(None) => ctx.request_repaint_after(Duration::from_millis(700)),
                Ok(Some(status)) => {
                    *child = None;
                    if let Some(tool) = tool {
                        self.utilities.exited(tool, self.utility_check.as_mut());
                    } else {
                        self.message = Some(format!("The game exited ({status})."));
                    }
                }
                Err(err) => self.message = Some(format!("Check the running application. {err}")),
            }
        }
        self.poll_utilities(ctx);
    }

    fn select_ma(&mut self, selection: ClientSelection) {
        self.automatic = None;
        self.selection = Some(selection);
    }

    fn confirm_client(&mut self, ctx: &egui::Context) {
        let install = matches!(self.selection, Some(ClientSelection::Install));
        let action = if install {
            "Accept and install"
        } else {
            "Accept and use"
        };
        let Some(accept) = confirmation(ctx, action, |ui| {
            ui.heading("Use MA Client at your own risk");
            ui.add_space(8.);
            ui.colored_label(GOLD,"MA Client is a third-party client. Do not assume it or any other third-party client is safe.");
            ui.add_space(8.);
            ui.label("You could lose access to your characters or accounts, including through suspension or a permanent ban.");
            ui.add_space(8.);
            ui.strong("You accept all risk. We are in no way responsible for what happens to your characters or accounts.");
            ui.add_space(8.);
            ui.label(if install {
                "The launcher will download and install MA Client. You can switch back to Titanium at any time."
            } else {
                "You can switch back to Titanium at any time."
            });
        }) else {
            return;
        };
        let Some(selection) = self.selection.take() else {
            return;
        };
        if accept {
            match selection {
                ClientSelection::Install => {
                    self.ma_dialog = Some(ma_client::Dialog::start(ma_client::Trigger::Install))
                }
                ClientSelection::Managed => {
                    self.ma_dialog = Some(ma_client::Dialog::start(ma_client::Trigger::Switch))
                }
                ClientSelection::Local(path, managed) => {
                    self.select_client(path.clone());
                    self.remember(if managed {
                        Choice::Managed
                    } else {
                        Choice::Manual(path)
                    });
                }
            }
        }
    }

    fn client_action(&mut self, action: ma_client::Action) {
        use ma_client::{Action, Trigger};
        if matches!(action, Action::Stay) {
            return;
        }
        let prior = self.ma_dialog.take();
        match action {
            Action::Stay | Action::Close => (),
            Action::Recheck => self.start_auto_update(),
            Action::Unavailable => {
                self.set_downloads(Downloads {
                    ma: false,
                    ..self.downloads
                });
                if prior.is_some_and(|dialog| dialog.is_launch()) {
                    // The index changed during a launch check. No game has started.
                    self.ma_dialog = Some(ma_client::Dialog::launch(false));
                } else if !self.is_ma() {
                    self.message = Some("MA Client downloads are unavailable.".into());
                }
            }
            Action::Error(message) => self.message = Some(message),
            Action::Select(path, managed) => self.select_ma(ClientSelection::Local(path, managed)),
            Action::Managed(path, trigger, notice) => {
                if trigger == Trigger::Launch && !self.is_ma() {
                    if self.alternate == Some(Choice::Managed)
                        && let Err(error) =
                            play::preview_native(&self.root, &path, play::NativeMode::P99)
                                .and_then(|plan| self.launch_plan(plan))
                    {
                        self.message = Some(format!("{error:#}"));
                    }
                    return;
                }
                if matches!(trigger, Trigger::Install | Trigger::Switch) {
                    self.select_client(path);
                    self.remember(Choice::Managed);
                } else if self.managed_client {
                    self.native = Some(path);
                } else {
                    return;
                }
                if trigger == Trigger::Launch
                    && let Err(error) = self.launch_game()
                {
                    self.message = Some(format!("{error:#}"));
                    return;
                }
                if notice.is_some() {
                    self.message = notice;
                }
            }
        }
    }

    fn path_line(ui: &mut Ui, path: &Path) {
        short_path(ui, path);
    }

    fn titanium_choice(&mut self, ui: &mut Ui) {
        let button = choice(ui, self.native.is_none(), TITANIUM_CLIENT);
        if button
            .on_hover_text("Use the original EverQuest client (eqgame.exe) in this game folder.")
            .clicked()
        {
            self.select_titanium();
        }
    }

    // Choosing a client is also how an empty folder gets set up.
    // Executable and Wine checks belong to launch.
    fn select_titanium(&mut self) {
        self.native = None;
        self.remember(Choice::Original);
        self.offline = false;
    }

    fn ma_choice(&mut self, ui: &mut Ui) {
        let button = ui.add_enabled(self.downloads.ma, |ui: &mut Ui| {
            choice(ui, self.is_ma(), MA_CLIENT)
        });
        let tooltip = "Use a third-party client for Project 1999 or explore zones offline. Downloads MA Client if needed.";
        let disabled = if self.checking_ma {
            "Checking MA Client availability\u{2026}"
        } else {
            "No MA Client download is available for this system."
        };
        if button
            .on_hover_text(tooltip)
            .on_disabled_hover_text(disabled)
            .clicked()
        {
            match eq_install::ma_update::has_installation() {
                Ok(true) => self.select_ma(ClientSelection::Managed),
                Ok(false) => self.select_ma(ClientSelection::Install),
                Err(error) => self.message = Some(format!("Could not check MA Client. {error:#}")),
            }
        }
    }

    fn client_ui(&mut self, ui: &mut Ui) {
        use eq_install::manifest::v2::ClientAction;
        let row = self.client_section.clone();
        field(ui, &row.section.label, |ui| {
            ui.horizontal_wrapped(|ui| {
                for &index in &row.section.entries {
                    match row.actions[index] {
                        ClientAction::Titanium => self.titanium_choice(ui),
                        ClientAction::Ma => self.ma_choice(ui),
                        ClientAction::MaUnavailable(reason) => {
                            ui.add_enabled(
                                false,
                                egui::Label::new(format!("{MA_CLIENT} ({reason})")),
                            );
                        }
                        ClientAction::Unavailable(reason) => {
                            ui.add_enabled(false, egui::Label::new(reason));
                        }
                    }
                }
            });
        });
        if self.is_ma() {
            field(ui, "Start in", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if choice(ui, !self.offline, "Project 1999").clicked() {
                        self.offline = false;
                    }
                    if choice(ui, self.offline, "Offline viewer")
                        .on_hover_text(
                            "Explore zones without logging in. The P99 Login Proxy is not used.",
                        )
                        .clicked()
                    {
                        self.offline = true;
                    }
                })
            });
        }
    }

    pub fn draw(
        &mut self,
        ui: &mut Ui,
        health: &str,
        seeding: Option<&str>,
        release: Option<&eq_install::manifest::P99Release>,
    ) -> Action {
        self.poll(ui.ctx());
        let restoring = self.loading_choice(ui);
        ui.spacing_mut().item_spacing.y = 11.;
        let idle = !restoring && !self.active() && self.can_refresh_inventory();
        if idle
            && let Some(task) = &mut self.automatic
            && !task.startup_pending(ui.ctx())
        {
            let task = self.automatic.take().unwrap();
            if task.has_offer() {
                self.ma_dialog = Some(task);
            }
        }
        let enabled = !restoring
            && !self.active()
            && self.ma_dialog.is_none()
            && self.selection.is_none()
            && self.managed.is_none();
        let can_navigate = enabled && !self.updating;
        let mut action = Action::Stay;
        ui.horizontal(|ui| {
            ui.heading("Play EverQuest");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_share = seeding.is_some() && (can_navigate || self.active());
                let previous = self.transfer_editor.take();
                more_menu(ui, can_navigate || can_share, |ui| {
                    if let Some(status) = seeding
                        && ui.button("Seeding").on_hover_text(status).clicked()
                    {
                        action = Action::Seeding;
                        ui.close();
                    }
                    if !can_navigate {
                        return;
                    }
                    self.transfer_editor = crate::transfer_limits::play_menu(ui, previous);
                    if ui
                        .add_enabled(self.downloads.ma, egui::Button::new("MA Client options"))
                        .clicked()
                    {
                        self.automatic = None;
                        self.ma_dialog = Some(ma_client::Dialog::open());
                        ui.close();
                    }
                    #[cfg(embedded_notices)]
                    if ui.button("Save licenses").clicked() {
                        ui.close();
                        if let Err(error) = crate::notices::save() {
                            self.message = Some(format!("Could not save licenses. {error}"));
                        }
                    }
                    if ui
                        .button("Switch game folder")
                        .on_hover_text("Choose another existing EverQuest installation.")
                        .clicked()
                    {
                        action = Action::Change;
                        ui.close();
                    }
                    if ui
                        .button("Install another copy")
                        .on_hover_text("Set up a new Titanium installation in a different folder.")
                        .clicked()
                    {
                        action = Action::Install;
                        ui.close();
                    }
                });
            });
        });
        Self::path_line(ui, &self.root);
        form_card(ui, |ui| {
            field(ui, "Installation health", |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(can_navigate, egui::Button::new("Files & packs"))
                        .clicked()
                    {
                        action = Action::Files;
                    }
                    ui.add(egui::Label::new(egui::RichText::new(health).color(MUTED)).truncate());
                })
            });
        });
        // The header reflects the last frame. Check this frame's exclusive
        // update state before navigating or enabling launch controls.
        self.updating = !self.active()
            && self.updates.visible()
            && ui
                .add_enabled_ui(enabled, |ui| {
                    self.updates
                        .draw(ui, &self.root, self.proxy_child.is_none(), release)
                })
                .inner;
        if self.updating {
            return Action::Stay;
        }
        if action == Action::Seeding || (can_navigate && action != Action::Stay) {
            return action;
        }
        ui.add_enabled_ui(enabled, |ui| {
            form_card(ui, |ui| {
                if restoring {
                    field(ui, "Game client", |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Verifying the saved game client…");
                        });
                    });
                } else {
                    self.client_ui(ui);
                }
            });
        });
        if self.has_utility_rows() {
            ui.add_enabled_ui(self.can_refresh_inventory(), |ui| {
                form_card(ui, |ui| self.utilities_ui(ui));
            });
        }
        self.dialogs(ui, enabled);
        Action::Stay
    }

    pub(super) fn poll_outside_play(&mut self, ui: &mut Ui) {
        self.poll(ui.ctx());
        self.loading_choice(ui);
        self.dialogs(ui, false);
    }

    fn dialogs(&mut self, ui: &mut Ui, enabled: bool) {
        if let Some(task) = &self.managed {
            // Only finish on a frame with Play disabled. Handle dismissal first,
            // even when the worker has already reported a successful setup.
            task.draw(ui.ctx());
            if !enabled && let Some(result) = task.poll() {
                self.finish_utility(result);
                ui.ctx().request_repaint();
            }
        } else if self.selection.is_some() {
            self.confirm_client(ui.ctx());
        } else if let Some(dialog) = &mut self.ma_dialog {
            let manual = self.native.as_deref().filter(|_| !self.managed_client);
            let action = dialog.draw(ui.ctx(), manual);
            self.client_action(action);
        }
    }
}
