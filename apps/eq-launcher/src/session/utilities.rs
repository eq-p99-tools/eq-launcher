//! Installation and explicit launch only. Both utilities own their settings and updates.
use super::{Session, ma_client};
use crate::{
    utility_setup::{self, Job, Request},
    view::*,
};
use anyhow::Result;
use eframe::egui::{self, Ui};
use eq_install::{
    Control,
    manifest::v2::{Tool, ToolEntry},
    ninjalooter, proxy_install, resources,
};
use std::{path::Path, process::Child, sync::atomic::AtomicBool, time::Duration};

// Replacing the receiver invalidates all results from an earlier scan.
pub(super) struct Check {
    results: std::sync::mpsc::Receiver<Installed>,
    exited: Vec<Tool>,
}

// A second invocation focuses the existing instance. Neither that helper
// nor a process left in a previous game folder belongs to the current UI.
pub(super) fn detach(child: Child) {
    #[cfg(unix)]
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    #[cfg(not(unix))]
    drop(child);
}

#[derive(Default, Clone, Copy)]
pub(super) struct Installed {
    pub(super) proxy: bool,
    pub(super) ninja: bool,
    proxy_update: bool,
    ninja_update: bool,
}

impl Installed {
    // This can migrate old, locally verified receipts. Never consult the network.
    fn check(game: &Path, results: std::sync::mpsc::Sender<Self>) {
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let proxy = utility_setup::PROXY_SUPPORTED
            && (proxy_install::enrolled(game).unwrap_or(false)
                || matches!(proxy_install::existing(game, &control), Ok(Some(_))));
        let ninja = ninjalooter::supported() && ninjalooter::enrolled(game).unwrap_or(false);
        // Make Launch available before hashing images for version display.
        if results
            .send(Self {
                proxy,
                ninja,
                ..Default::default()
            })
            .is_err()
        {
            return;
        }
        let update = |tool| resources::tool_update_available(game, tool, &control).unwrap_or(false);
        let _ = results.send(Self {
            proxy,
            ninja,
            proxy_update: proxy && update(Tool::Proxy),
            ninja_update: ninja && update(Tool::NinjaLooter),
        });
    }

    pub(super) fn exited(&mut self, tool: Tool, check: Option<&mut Check>) {
        match tool {
            Tool::Proxy => self.proxy_update = false,
            Tool::NinjaLooter => self.ninja_update = false,
        }
        // A self-update may still be replacing the executable.
        if let Some(check) = check
            && !check.exited.contains(&tool)
        {
            check.exited.push(tool);
        }
    }
}

impl Session {
    pub(crate) fn check_utilities(&mut self) {
        let root = self.root.clone();
        let (tx, results) = std::sync::mpsc::channel();
        self.utility_check = std::thread::Builder::new()
            .name("installed-utilities".into())
            .spawn(move || Installed::check(&root, tx))
            .ok()
            .map(|_| Check {
                results,
                exited: Vec::new(),
            });
    }

    pub(super) fn poll_utilities(&mut self, ctx: &egui::Context) {
        let Some(check) = &self.utility_check else {
            return;
        };
        loop {
            match check.results.try_recv() {
                Ok(mut installed) => {
                    for &tool in &check.exited {
                        installed.exited(tool, None);
                    }
                    self.utilities = installed;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(50));
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.utility_check = None;
                    break;
                }
            }
        }
    }

    fn start_utility(&mut self, request: Request) {
        self.message = None;
        match Job::start(request, self.root.clone()) {
            Ok(task) => self.managed = Some(task),
            Err(error) => self.message = Some(format!("{error:#}")),
        }
    }

    pub(super) fn finish_utility(&mut self, result: Result<Option<Child>>) {
        let Some(task) = self.managed.take() else {
            return;
        };
        if let Ok(Some(child)) = result {
            if task.request == Request::LaunchNinja {
                if self.ninja_child.is_some() {
                    detach(child);
                } else {
                    self.ninja_child = Some(child);
                }
            } else {
                self.proxy_child = Some(child);
            }
            return;
        }
        if task.cancelled() {
            self.check_utilities();
            return;
        }
        if let Err(error) = result {
            self.message = Some(format!("{error:#}"));
            self.check_utilities();
            return;
        }
        match task.request {
            Request::InstallProxy => {
                self.utilities.proxy = true;
                self.check_utilities();
            }
            Request::InstallNinja(_) => {
                self.utilities.ninja = true;
                self.check_utilities();
            }
            Request::LaunchProxy => {
                self.message = Some("P99 Login Proxy is already running.".into())
            }
            Request::LaunchNinja => (),
        }
    }

    fn installed(&self, tool: Tool) -> bool {
        match tool {
            Tool::Proxy => self.utilities.proxy,
            Tool::NinjaLooter => self.utilities.ninja,
        }
    }

    fn running(&self, tool: Tool) -> bool {
        match tool {
            Tool::Proxy => self.proxy_child.is_some(),
            Tool::NinjaLooter => self.ninja_child.is_some(),
        }
    }

    pub(super) fn tool_state(&self, entry: &ToolEntry) -> (&'static str, Option<Request>) {
        let Some(tool) = entry.tool else {
            return ("Needs a newer launcher", None);
        };
        let (supported, update, install, launch) = match tool {
            Tool::Proxy => (
                utility_setup::PROXY_SUPPORTED,
                self.utilities.proxy_update,
                self.downloads.proxy.then_some(Request::InstallProxy),
                Request::LaunchProxy,
            ),
            Tool::NinjaLooter => (
                ninjalooter::supported(),
                self.utilities.ninja_update,
                self.downloads.ninjalooter.map(Request::InstallNinja),
                Request::LaunchNinja,
            ),
        };
        if !supported {
            return ("Not supported", None);
        }
        if self.running(tool) {
            return ("Running", (tool == Tool::NinjaLooter).then_some(launch));
        }
        if let Some(job) = &self.managed {
            match (tool, job.request) {
                (Tool::Proxy, Request::InstallProxy)
                | (Tool::NinjaLooter, Request::InstallNinja(_)) => return ("Installing", None),
                _ => {}
            }
        }
        if self.installed(tool) {
            let newer = update && install.is_some() && entry.unavailable.is_none();
            return (
                if newer {
                    "Update available"
                } else {
                    "Installed"
                },
                Some(launch),
            );
        }
        if self.utility_check.is_some() {
            return ("Checking", None);
        }
        if let Some(reason) = entry.unavailable {
            return (reason, None);
        }
        if install.is_none() {
            return ("Unavailable", None);
        }
        ("Not installed", if self.active() { None } else { install })
    }

    pub(super) fn has_utility_rows(&self) -> bool {
        !self.tool_section.entries.is_empty()
            && (self.utilities.proxy
                || self.utilities.ninja
                || self.downloads.proxy_listed
                || self.downloads.ninja_listed
                || self
                    .tool_section
                    .entries
                    .iter()
                    .any(|e| e.unavailable.is_some()))
    }

    pub(super) fn utilities_ui(&mut self, ui: &mut Ui) {
        let mut selected = None;
        field(ui, &self.tool_section.label, |ui| {
            for entry in &self.tool_section.entries {
                let (state, action) = self.tool_state(entry);
                let installed = entry.tool.is_some_and(|tool| self.installed(tool));
                if utility_row(ui, &entry.label, installed, state, action.is_some()) {
                    selected = action;
                }
            }
        });
        if let Some(request) = selected {
            self.start_utility(request)
        }
    }

    fn launch_menu(&mut self, ui: &mut Ui) {
        let arrow = ui.add(
            egui::Button::new("")
                .fill(GOLD)
                .corner_radius(egui::CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: 6,
                    se: 6,
                })
                .min_size(egui::vec2(36., BUTTON_HEIGHT)),
        );
        arrow.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Launch options")
        });
        let center = arrow.rect.center();
        ui.painter().vline(
            arrow.rect.left(),
            arrow.rect.y_range().shrink(5.),
            (1., INK),
        );
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                center + egui::vec2(-5., -2.),
                center + egui::vec2(5., -2.),
                center + egui::vec2(0., 4.),
            ],
            INK,
            egui::Stroke::NONE,
        ));
        if !arrow.enabled() {
            return;
        }
        egui::Popup::menu(&arrow)
            .align(egui::RectAlign::TOP_END)
            .gap(5.)
            .show(|ui| {
                ui.set_min_width(168.);
                if let Some(name) = self.alternate_name() {
                    if ui
                        .add_enabled(!self.active(), egui::Button::new(name))
                        .on_hover_text("Launch once without changing your selected client.")
                        .clicked()
                    {
                        if let Err(error) = self.launch_alternate() {
                            self.message = Some(format!("{error:#}"));
                        }
                        ui.close();
                    }
                    if self.utilities.proxy || self.utilities.ninja {
                        ui.separator();
                    }
                }
                if self.utilities.proxy
                    && ui
                        .add_enabled(
                            !self.running(Tool::Proxy),
                            egui::Button::new("Launch Proxy"),
                        )
                        .clicked()
                {
                    self.start_utility(Request::LaunchProxy);
                    ui.close();
                }
                if self.utilities.ninja && ui.button("Launch NinjaLooter").clicked() {
                    self.start_utility(Request::LaunchNinja);
                    ui.close();
                }
            });
        arrow.on_hover_text("Launch options");
    }

    pub(crate) fn launch_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let split =
                    self.utilities.proxy || self.utilities.ninja || self.alternate_name().is_some();
                let idle = self.can_refresh_inventory() && self.restoring.is_none();

                ui.spacing_mut().item_spacing.x = 0.;
                if split {
                    ui.add_enabled_ui(idle, |ui| self.launch_menu(ui));
                }
                let radius = if split {
                    egui::CornerRadius {
                        nw: 6,
                        sw: 6,
                        ne: 0,
                        se: 0,
                    }
                } else {
                    egui::CornerRadius::same(6)
                };
                let launch = ui.add_enabled(
                    idle && !self.active(),
                    egui::Button::new(egui::RichText::new("Launch EQ").strong().color(INK))
                        .fill(GOLD)
                        .corner_radius(radius)
                        .min_size(egui::vec2(if split { 132. } else { 168. }, BUTTON_HEIGHT)),
                );
                if launch.clicked() {
                    if self.managed_client {
                        self.automatic = None;
                        self.ma_dialog = Some(ma_client::Dialog::launch(self.downloads.ma));
                    } else if let Err(error) = self.launch_game() {
                        self.message = Some(format!("{error:#}"));
                    }
                }
                ui.add_space(12.);
                let message = self.launch_notice();
                let client = if self.is_ma() {
                    MA_CLIENT
                } else {
                    TITANIUM_CLIENT
                };
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if let Some(msg) = message {
                        // The fixed bar fits two lines. For longer errors, egui
                        // supplies a single tooltip with the full message.
                        let mut text = egui::text::LayoutJob::simple(
                            msg.into(),
                            egui::TextStyle::Body.resolve(ui.style()),
                            GOLD,
                            ui.available_width(),
                        );
                        text.wrap.max_rows = 2;
                        ui.add(egui::Label::new(text).wrap());
                    } else if self.restoring.is_none() {
                        ui.colored_label(MUTED, client);
                    }
                });
            });
        });
    }
}

fn utility_row(ui: &mut Ui, name: &str, installed: bool, state: &str, available: bool) -> bool {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(152., BUTTON_HEIGHT),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_size(egui::vec2(152., BUTTON_HEIGHT));
                ui.label(name);
            },
        );
        let clicked = if installed {
            ui.add_enabled(
                available,
                egui::Button::new(egui::RichText::new("Launch").color(MINT))
                    .fill(ui.visuals().selection.bg_fill)
                    .stroke((1., MINT))
                    .min_size(egui::vec2(92., BUTTON_HEIGHT)),
            )
            .on_hover_text(format!("Launch {name} separately from EverQuest."))
            .clicked()
        } else {
            ui.add_enabled(
                available,
                egui::Button::new("Install").min_size(egui::vec2(92., BUTTON_HEIGHT)),
            )
            .on_hover_text(format!(
                "Install {name} in this game folder and add it to the launch menu."
            ))
            .on_disabled_hover_text(state)
            .clicked()
        };
        ui.colored_label(MUTED, state);
        clicked
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(s: &mut Session) -> std::sync::mpsc::Sender<Installed> {
        let (tx, results) = std::sync::mpsc::channel();
        s.utility_check = Some(Check {
            results,
            exited: vec![],
        });
        tx
    }

    #[test]
    fn refresh_replaces_initial_and_installed_scans_even_when_flags_match() {
        let mut s = Session::default();
        for installed in [false, true] {
            s.utilities.proxy = installed;
            let old = pending(&mut s);
            s.set_downloads(s.downloads);
            assert!(old.send(Installed::default()).is_err());
            assert!(s.utility_check.is_some());
        }
    }

    #[test]
    fn install_supersedes_an_unfinished_presence_check() {
        let mut s = Session::default();
        let old = pending(&mut s);
        let (job, _tx) = Job::pending();
        s.managed = Some(job);
        s.finish_utility(Ok(None));
        assert!(old.send(Installed::default()).is_err());
        assert!(s.utility_check.is_some() && s.utilities.proxy);
    }

    #[test]
    fn presence_enables_launch_before_versions_arrive_and_exit_discards_stale_update() {
        if !utility_setup::PROXY_SUPPORTED {
            return;
        }
        let mut s = Session::default();
        let ctx = egui::Context::default();
        let tx = pending(&mut s);
        let entry = s.tool_section.entries[0].clone();
        s.downloads.proxy = true;
        assert_eq!(s.tool_state(&entry), ("Checking", None));
        let mut found = Installed {
            proxy: true,
            ..Default::default()
        };
        tx.send(found).unwrap();
        s.poll_utilities(&ctx);
        assert_eq!(
            s.tool_state(&entry),
            ("Installed", Some(Request::LaunchProxy))
        );
        found.proxy_update = true;
        tx.send(found).unwrap();
        s.poll_utilities(&ctx);
        assert_eq!(s.tool_state(&entry).0, "Update available");
        s.utilities.exited(Tool::Proxy, s.utility_check.as_mut());
        tx.send(found).unwrap();
        s.poll_utilities(&ctx);
        assert_eq!(s.tool_state(&entry).0, "Installed");
    }

    #[test]
    fn install_pause_and_update_never_launch_or_replace_a_tool() {
        let mut s = Session::default();
        let mut entry = s.tool_section.entries[0].clone();
        s.downloads.proxy = true;
        if !utility_setup::PROXY_SUPPORTED {
            assert_eq!(s.tool_state(&entry), ("Not supported", None));
            return;
        }
        assert_eq!(
            s.tool_state(&entry),
            ("Not installed", Some(Request::InstallProxy))
        );
        entry.unavailable = Some("Paused");
        assert_eq!(s.tool_state(&entry), ("Paused", None));
        entry.unavailable = None;
        let (job, _tx) = Job::pending();
        s.managed = Some(job);
        assert_eq!(s.tool_state(&entry), ("Installing", None));
        s.finish_utility(Ok(None));
        assert_eq!(
            s.tool_state(&entry),
            ("Installed", Some(Request::LaunchProxy))
        );
        s.utilities.proxy_update = true;
        assert_eq!(
            s.tool_state(&entry),
            ("Update available", Some(Request::LaunchProxy))
        );
        entry.unavailable = Some("Paused");
        assert_eq!(
            s.tool_state(&entry),
            ("Installed", Some(Request::LaunchProxy))
        );
        assert!(s.managed.is_none() && s.proxy_child.is_none() && !s.active());
    }

    #[test]
    fn missing_feed_keeps_installed_tools_and_never_offers_an_unknown_source() {
        let mut s = Session::default();
        let mut entry = s.tool_section.entries[1].clone();
        if ninjalooter::supported() {
            assert_eq!(s.tool_state(&entry), ("Unavailable", None));
            s.utilities.ninja = true;
            assert_eq!(
                s.tool_state(&entry),
                ("Installed", Some(Request::LaunchNinja))
            );
        } else {
            assert_eq!(s.tool_state(&entry), ("Not supported", None));
        }
        entry.tool = None;
        assert_eq!(s.tool_state(&entry), ("Needs a newer launcher", None));
    }
}
