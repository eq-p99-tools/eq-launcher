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

    pub(super) fn has_utility_rows(&self) -> bool {
        self.utilities.proxy
            || self.utilities.ninja
            || self.downloads.proxy_listed
            || self.downloads.ninja_listed
    }

    pub(super) fn utilities_ui(&mut self, ui: &mut Ui) {
        field(ui, "Utilities", |ui| {
            let checking = self.utility_check.is_some();
            let proxy = !self.active() && utility_setup::PROXY_SUPPORTED && self.downloads.proxy;
            if (self.downloads.proxy_listed || self.utilities.proxy)
                && utility_row(ui, "P99 Login Proxy", self.utilities.proxy, checking, proxy)
            {
                self.start_utility(if self.utilities.proxy {
                    Request::LaunchProxy
                } else {
                    Request::InstallProxy
                });
            }
            let bytes = self
                .downloads
                .ninjalooter
                .filter(|_| !self.active() && ninjalooter::supported());
            if (self.downloads.ninja_listed || self.utilities.ninja)
                && utility_row(
                    ui,
                    "NinjaLooter",
                    self.utilities.ninja,
                    checking,
                    bytes.is_some(),
                )
            {
                if self.utilities.ninja {
                    self.start_utility(Request::LaunchNinja);
                } else if let Some(bytes) = bytes {
                    self.start_utility(Request::InstallNinja(bytes));
                }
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

    pub(crate) fn launch_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let split =
                    self.utilities.proxy || self.utilities.ninja || self.alternate_name().is_some();
                let idle = self.can_refresh_inventory() && self.restoring.is_none();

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
            ui.add(
                egui::Button::new(egui::RichText::new("Launch").color(MINT))
                    .fill(ui.visuals().selection.bg_fill)
                    .stroke((1., MINT))
                    .min_size(egui::vec2(92., BUTTON_HEIGHT)),
            )
            .on_hover_text(format!("Launch {name} separately from EverQuest."))
            .clicked()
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
