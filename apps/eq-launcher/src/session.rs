//! Explicit Play and standalone proxy handoff. No credentials or automatic login.
use crate::{job::Downloads, proxy_setup::Job, view::*};
use anyhow::{Result, ensure};
use eframe::egui::{self, Ui};
use eq_install::play::choice::Choice;
use eq_install::{play, sso};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Child,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

mod ma_client;
mod ninja;
mod remembered;
#[cfg(test)]
mod tests;

pub(super) fn install_progress(
    ctx: &egui::Context,
    title: &str,
    cancel: &AtomicBool,
    (done, total): (usize, usize),
) {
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
    if closing || modal.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Stay,
    Seeding,
    Files,
    Verify,
    Change,
    Refresh,
    Install,
}

enum ClientSelection {
    Install,
    Managed,
    Local(PathBuf, bool),
}

#[derive(Default)]
pub struct Session {
    pub visible: bool,
    pub(super) downloads: Downloads,
    root: PathBuf,
    updates: crate::server_files::Updates,
    updating: bool,
    transfer_editor: Option<crate::transfer_limits::Editor>,
    native: Option<PathBuf>,
    client_file: Option<PathBuf>,
    restoring: Option<remembered::Load>,
    managed_client: bool,
    manual_saved: bool,
    ma_dialog: Option<ma_client::Dialog>,
    automatic: Option<ma_client::Dialog>,
    selection: Option<ClientSelection>,
    offline: bool,
    use_sso: bool,
    ninja: ninja::Utility,
    managed: Option<Job>,
    launch_after_proxy: bool,
    proxy_child: Option<Child>,
    other_proxy: Option<crate::proxy_setup::Monitor>,
    proxy_quit_deadline: Option<Instant>,
    game: Option<Child>,
    message: Option<String>,
}

impl Session {
    pub(super) fn set_downloads(&mut self, downloads: Downloads) {
        self.downloads = downloads;
        if !downloads.ma {
            self.automatic = None;
            self.ma_dialog = None;
            self.selection = None;
        }
    }

    // Never silently switch a saved client or bypass the selected login route.
    fn unavailable_selection(&self) -> Option<&'static str> {
        if self.native.is_some() && !self.downloads.ma {
            Some(
                "MA Client is unavailable. Select Titanium Client or use More → Refresh download list.",
            )
        } else if self.use_sso && !self.downloads.proxy {
            Some("P99 Login Proxy is unavailable. Turn it off or use More → Refresh download list.")
        } else {
            None
        }
    }

    fn check_downloads(&self) -> Result<()> {
        if let Some(reason) = self.unavailable_selection() {
            anyhow::bail!(reason);
        }
        Ok(())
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
            && !self.ninja_busy()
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
            *self = Self {
                root: root.to_owned(),
                downloads: self.downloads,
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

    fn preview_game(&self) -> Result<play::Plan> {
        self.check_downloads()?;
        self.check_remembered_client()?;
        ensure!(!self.active(), "A game launch is already active.");
        ensure!(
            !self.use_sso || !self.offline,
            "Turn off offline mode to use SSO."
        );
        if let Some(client) = &self.native {
            let mode = if self.use_sso {
                // The proxy owns its settings. Read the game's local login address
                // for MA, which does not consume eqhost.txt itself.
                play::NativeMode::Proxy(sso::game_endpoint(&self.root).map_err(|_| anyhow::anyhow!(
                    "Finish setup in P99 Login Proxy for this EQ folder, then choose Launch EQ again."
                ))?)
            } else if self.offline {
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
        self.check_downloads()?;
        ensure!(
            self.can_refresh_inventory() && !self.active(),
            "Finish the current setup first."
        );
        if self.use_sso && !sso::detected()? {
            self.begin_proxy(true)?;
            return Ok(());
        }
        self.start_game()
    }

    fn start_game(&mut self) -> Result<()> {
        let plan = self.preview_game()?;
        eq_install::titanium::profile::check_launch(plan.root(), plan.native_mode(), self.use_sso)?;
        self.game = Some(play::launch(&plan)?);
        self.message = Some("Game started. You can leave the launcher open.".into());
        Ok(())
    }

    fn begin_proxy(&mut self, launch: bool) -> Result<()> {
        ensure!(self.downloads.proxy, "P99 Login Proxy is unavailable.");
        self.message = None;
        self.managed = Some(Job::managed(self.root.clone())?);
        self.other_proxy = None;
        self.proxy_quit_deadline = None;
        self.launch_after_proxy = launch;
        Ok(())
    }

    // Called only by explicit proxy opt-out. Closing Play, switching folders
    // or going offline must never stop an independent proxy.
    fn turn_off_proxy(&mut self) {
        self.use_sso = false;
        self.other_proxy = None;
        let Some(child) = &mut self.proxy_child else {
            return;
        };
        if self.proxy_quit_deadline.is_some() {
            return;
        }
        let now = Instant::now();
        self.proxy_quit_deadline = match child.try_wait() {
            Ok(Some(_)) => {
                self.proxy_child = None;
                None
            }
            Ok(None)
                if child
                    .stdin
                    .take()
                    .is_some_and(|mut pipe| pipe.write_all(b"quit\n").is_ok()) =>
            {
                Some(now + Duration::from_secs(5))
            }
            // A previous release can ignore the request or close its pipe.
            Ok(None) | Err(_) => Some(now),
        };
    }

    fn finish_proxy(&mut self, result: Result<Option<Child>>) {
        let cancelled = self.managed.take().is_some_and(|task| task.cancelled());
        let launch = std::mem::take(&mut self.launch_after_proxy);
        if cancelled {
            self.use_sso = false;
            // A proxy that already started still belongs to the user.
            if let Ok(Some(child)) = result {
                self.proxy_child = Some(child);
            }
            return;
        }
        match result {
            Err(error) => {
                self.use_sso = false;
                self.message = Some(format!("Could not start P99 Login Proxy. {error:#}"));
            }
            Ok(child) => {
                if let Some(child) = child {
                    self.proxy_child = Some(child);
                } else if self.proxy_child.is_none() {
                    self.other_proxy = Some(crate::proxy_setup::Monitor::detected());
                }
                if launch
                    && self.use_sso
                    && let Err(error) = self.start_game()
                {
                    self.message = Some(format!("{error:#}"));
                }
            }
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        for (child, game) in [(&mut self.game, true), (&mut self.proxy_child, false)] {
            let Some(running) = child else { continue };
            match running.try_wait() {
                Ok(None) => ctx.request_repaint_after(Duration::from_millis(700)),
                Ok(Some(status)) => {
                    *child = None;
                    if game {
                        self.message = Some(format!("The game exited ({status})."));
                    }
                }
                Err(err) => self.message = Some(format!("Check the running application. {err}")),
            }
        }
        if self.proxy_child.is_none() {
            self.proxy_quit_deadline = None;
        }
        if !self.use_sso {
            self.other_proxy = None;
        } else if let Some(monitor) = &mut self.other_proxy {
            monitor.poll(ctx);
        }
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
        self.ma_dialog = None;
        match action {
            Action::Stay | Action::Close => (),
            Action::Unavailable => {
                self.downloads.ma = false;
                self.message =
                    Some("MA Client is unavailable. Use More → Refresh download list.".into());
            }
            Action::Error(message) => self.message = Some(message),
            Action::Select(path, managed) => self.select_ma(ClientSelection::Local(path, managed)),
            Action::Managed(path, trigger, notice) => {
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

    fn client_ui(&mut self, ui: &mut Ui) {
        field(ui, "Game client", |ui| {
            ui.horizontal_wrapped(|ui| {
                if choice(ui, self.native.is_none(), TITANIUM_CLIENT).on_hover_text("Use the original EverQuest client (eqgame.exe) in this game folder.").clicked() {
                    self.native = None;
                    self.remember(Choice::Original);
                    self.offline = false;
                }
                if ui
                    .add_enabled(self.downloads.ma, |ui: &mut Ui| {
                        choice(ui, self.is_ma(), MA_CLIENT)
                    })
                    .on_hover_text("Use a third-party client for Project 1999 or explore zones offline. Downloads MA Client if needed.")
                    .on_disabled_hover_text("No MA Client download is available for this system.")
                    .clicked()
                {
                    match eq_install::ma_update::has_installation() {
                        Ok(true) => self.select_ma(ClientSelection::Managed),
                        Ok(false) => self.select_ma(ClientSelection::Install),
                        Err(error) => self.message = Some(format!("Could not check MA Client. {error:#}")),
                    }
                }
            });
        });
        if self.is_ma() && self.downloads.ma {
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
                        self.use_sso = false;
                    }
                })
            });
        }
    }

    fn utilities_ui(&mut self, ui: &mut Ui) {
        field(ui, "Utilities", |ui| {
            ui.horizontal(|ui| {
            let available = self.downloads.proxy && crate::proxy_setup::SUPPORTED;
            let quitting = self
                .proxy_quit_deadline
                .is_some_and(|deadline| Instant::now() < deadline);
            if ui
                .add_enabled(
                    available && !self.offline && !quitting,
                    egui::Checkbox::new(&mut self.use_sso, "Use P99 Login Proxy"),
                )
                .on_hover_text("Check to install P99 Login Proxy in this game folder if missing and start it in the tray for Project 1999 sign-in.")
                .on_disabled_hover_text(if quitting {
                    "Waiting for P99 Login Proxy to quit."
                } else if available {
                    "Offline viewer skips sign-in and does not use the proxy."
                } else {
                    "No P99 Login Proxy download is available for this system."
                })
                .changed()
            {
                if !self.use_sso {
                    self.turn_off_proxy();
                } else if let Err(error) = self.begin_proxy(false) {
                    self.finish_proxy(Err(error));
                }
            }
            if self.use_sso && !available {
                if ui.button("Turn off proxy").clicked() {
                    self.turn_off_proxy();
                }
            } else if let Some((label, color)) = self.proxy_status(quitting) {
                ui.add(egui::Label::new(egui::RichText::new(label).color(color)).truncate())
                    .on_hover_text("This shows whether the proxy is running. Check sign-in in its tray menu.");
            }
            });
            #[cfg(target_os = "macos")]
            ui.small(
                "Choose this EQ folder in the proxy on first use. Mac proxy settings are shared.",
            );
            self.ninja_checkbox(ui);
        });
    }

    fn proxy_status(&self, quitting: bool) -> Option<(&'static str, egui::Color32)> {
        if self.offline {
            return Some(("Not used offline", MUTED));
        }
        if quitting {
            return Some(("Stopping", MUTED));
        }
        if !self.use_sso {
            return None;
        }
        if self.managed.is_some() {
            return Some(("Starting", MUTED));
        }
        if self.proxy_child.is_some() {
            return Some(("Running", MINT));
        }
        Some(match self.other_proxy.as_ref().map(|p| p.running) {
            Some(Some(true)) => ("Running", MINT),
            Some(None) => ("Status unavailable", MUTED),
            _ => ("Starts on launch", MUTED),
        })
    }

    fn launch_ui(&mut self, ui: &mut Ui) {
        ui.add_space(4.);
        let unavailable = self.unavailable_selection();
        if let Some(reason) = unavailable {
            ui.colored_label(GOLD, reason);
        }
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.active()
                    && primary(
                        ui,
                        "Launch EQ",
                        unavailable.is_none() && self.can_refresh_inventory(),
                    )
                {
                    if self.managed_client {
                        self.automatic = None;
                        self.ma_dialog = Some(ma_client::Dialog::start(ma_client::Trigger::Launch));
                    } else if let Err(error) = self.launch_game() {
                        self.message = Some(format!("{error:#}"));
                    }
                }
                self.ninja_button(ui);
            });
        });
    }

    pub fn draw(
        &mut self,
        ui: &mut Ui,
        health: &str,
        can_verify: bool,
        seeding: Option<&str>,
        release: Option<&eq_install::manifest::P99Release>,
    ) -> Action {
        self.poll(ui.ctx());
        if self.loading_choice(ui) {
            return Action::Stay;
        }
        ui.spacing_mut().item_spacing.y = 11.;
        let idle = !self.active() && self.can_refresh_inventory();
        if idle
            && let Some(task) = &mut self.automatic
            && !task.startup_pending(ui.ctx())
        {
            let task = self.automatic.take().unwrap();
            if task.has_offer() {
                self.ma_dialog = Some(task);
            }
        }
        let enabled = !self.active()
            && !self.ninja_busy()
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
                    if can_navigate && ui.button("Files & packs").clicked() {
                        action = Action::Files;
                        ui.close();
                    }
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
                    if ui.button("Refresh download list").on_hover_text("Check which downloads are available. This leaves installed files unchanged.").clicked() {
                        action = Action::Refresh;
                        ui.close();
                    }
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
                    if ui.button("Switch game folder").on_hover_text("Choose another existing EverQuest installation.").clicked() {
                        action = Action::Change;
                        ui.close();
                    }
                    if ui.button("Install another copy").on_hover_text("Set up a new Titanium installation in a different folder.").clicked() {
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
                    let label = if can_verify {
                        "Verify files"
                    } else {
                        "Manage files"
                    };
                    if ui
                        .add_enabled(can_navigate, egui::Button::new(label))
                        .clicked()
                    {
                        action = if can_verify {
                            Action::Verify
                        } else {
                            Action::Files
                        };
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
            form_card(ui, |ui| self.client_ui(ui));
            form_card(ui, |ui| self.utilities_ui(ui));
        });
        ui.add_enabled_ui(enabled || self.active(), |ui| {
            self.launch_ui(ui);
        });
        if let Some(msg) = &self.message {
            ui.colored_label(GOLD, msg);
        }
        if self
            .proxy_quit_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            ui.colored_label(
                GOLD,
                "To close P99 Login Proxy, choose Exit from its tray menu.",
            );
        }
        if let Some(task) = &self.managed {
            // Only finish on a frame with Play disabled. Handle dismissal first,
            // even when the worker has already reported a successful setup.
            task.draw(ui.ctx());
            if !enabled && let Some(result) = task.poll() {
                self.finish_proxy(result);
                ui.ctx().request_repaint();
            }
        } else if self.selection.is_some() {
            self.confirm_client(ui.ctx());
        } else if let Some(dialog) = &mut self.ma_dialog {
            let manual = self.native.as_deref().filter(|_| !self.managed_client);
            let action = dialog.draw(ui.ctx(), manual);
            self.client_action(action);
        }
        Action::Stay
    }
}
