//! Installation and explicit launch only. Both utilities own their settings and updates.
use super::{Session, ma_client};
use crate::{
    utility_setup::{self, Job, Request},
    view::*,
};
use anyhow::Result;
use eframe::egui::{self, Ui};
use eq_install::{Control, ninjalooter, proxy_install};
use std::{path::Path, process::Child, sync::atomic::AtomicBool, time::Duration};

#[derive(Default)]
pub(super) struct Installed {
    pub(super) proxy: bool,
    pub(super) ninja: bool,
}

impl Installed {
    // This can migrate old, locally verified receipts. Never consult the network.
    fn check(game: &Path) -> Self {
        let control = Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        };
        let proxy = utility_setup::PROXY_SUPPORTED
            && (proxy_install::enrolled(game).unwrap_or(false)
                || matches!(proxy_install::existing(game, &control), Ok(Some(_))));
        let ninja = ninjalooter::supported() && ninjalooter::enrolled(game).unwrap_or(false);
        Self { proxy, ninja }
    }
}

impl Session {
    pub(crate) fn check_utilities(&mut self) {
        let root = self.root.clone();
        self.utility_check = std::thread::Builder::new()
            .name("installed-utilities".into())
            .spawn(move || Installed::check(&root))
            .ok();
    }

    pub(super) fn poll_utilities(&mut self, ctx: &egui::Context) {
        if let Some(task) = &self.utility_check {
            if task.is_finished() {
                self.utilities = self
                    .utility_check
                    .take()
                    .unwrap()
                    .join()
                    .unwrap_or_default();
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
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
            self.proxy_child = Some(child);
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
            Request::InstallProxy => self.utilities.proxy = true,
            Request::InstallNinja(_) => self.utilities.ninja = true,
            Request::LaunchProxy => {
                self.message = Some("P99 Login Proxy is already running.".into())
            }
            Request::LaunchNinja => (),
        }
    }

    pub(super) fn utilities_ui(&mut self, ui: &mut Ui) {
        field(ui, "Utilities", |ui| {
            let checking = self.utility_check.is_some();
            let proxy = utility_setup::PROXY_SUPPORTED && self.downloads.proxy;
            if utility_row(ui, "P99 Login Proxy", self.utilities.proxy, checking, proxy) {
                self.start_utility(Request::InstallProxy);
            }
            let bytes = self
                .downloads
                .ninjalooter
                .filter(|_| ninjalooter::supported());
            if utility_row(
                ui,
                "NinjaLooter",
                self.utilities.ninja,
                checking,
                bytes.is_some(),
            ) && let Some(bytes) = bytes
            {
                self.start_utility(Request::InstallNinja(bytes));
            }
        });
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
        egui::Popup::menu(&arrow)
            .align(egui::RectAlign::TOP_END)
            .gap(5.)
            .show(|ui| {
                ui.set_min_width(168.);
                if self.utilities.proxy && ui.button("Launch Proxy").clicked() {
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

    pub(super) fn launch_ui(&mut self, ui: &mut Ui) {
        ui.add_space(4.);
        let unavailable = self.unavailable_selection();
        if let Some(reason) = unavailable {
            ui.colored_label(GOLD, reason);
        }
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let split = self.utilities.proxy || self.utilities.ninja;
                let idle = self.can_refresh_inventory();

                ui.spacing_mut().item_spacing.x = 0.;
                if split {
                    ui.add_enabled_ui(idle && self.utility_check.is_none(), |ui| {
                        self.launch_menu(ui)
                    });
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
                    idle && !self.active() && unavailable.is_none(),
                    egui::Button::new(egui::RichText::new("Launch EQ").strong().color(INK))
                        .fill(GOLD)
                        .corner_radius(radius)
                        .min_size(egui::vec2(if split { 132. } else { 168. }, BUTTON_HEIGHT)),
                );
                if launch.clicked() {
                    if self.managed_client {
                        self.automatic = None;
                        self.ma_dialog = Some(ma_client::Dialog::start(ma_client::Trigger::Launch));
                    } else if let Err(error) = self.launch_game() {
                        self.message = Some(format!("{error:#}"));
                    }
                }
            });
        });
    }
}

fn utility_row(ui: &mut Ui, name: &str, installed: bool, checking: bool, available: bool) -> bool {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(152., BUTTON_HEIGHT),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_size(egui::vec2(152., BUTTON_HEIGHT));
                ui.label(name);
            },
        );
        if installed {
            ui.colored_label(MINT, "Installed")
                .on_hover_text("Use the arrow beside Launch EQ to open this app.");
            false
        } else if checking {
            ui.colored_label(MUTED, "Checking");
            false
        } else {
            ui.add_enabled(
                available,
                egui::Button::new("Install").min_size(egui::vec2(92., BUTTON_HEIGHT)),
            )
            .on_hover_text(format!(
                "Install {name} in this game folder and add it to the launch menu."
            ))
            .on_disabled_hover_text(format!("{name} is unavailable for this system."))
            .clicked()
        }
    })
    .inner
}
