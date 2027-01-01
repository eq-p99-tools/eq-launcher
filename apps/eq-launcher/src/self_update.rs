//! Optional startup offer for the launcher itself. No game session or MA
//! Client settings are involved. The user must approve every installation.
use crate::view::capacity;
use eframe::egui;
use eq_install::{
    Control,
    launcher_update::{self, Offer},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};
use std::time::Duration;

#[derive(Default)]
pub struct Updates {
    check: Option<Receiver<Option<Offer>>>,
    offer: Option<Offer>,
    transfer: Option<Transfer>,
    message: Option<String>,
    restarting: bool,
}
struct Transfer {
    cancel: Arc<AtomicBool>,
    bytes: Arc<AtomicUsize>,
    size: u64,
    result: Receiver<anyhow::Result<()>>,
}
impl Drop for Transfer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Updates {
    pub fn working(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn cancel(&mut self) {
        if let Some(job) = &self.transfer {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(super) fn cancel_requested(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(|job| job.cancel.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(super) fn pending_transfer() -> (Self, mpsc::Sender<anyhow::Result<()>>) {
        let (tx, result) = mpsc::channel();
        let updates = Self {
            transfer: Some(Transfer {
                cancel: Arc::new(AtomicBool::new(false)),
                bytes: Arc::new(AtomicUsize::new(0)),
                size: 10,
                result,
            }),
            ..Self::default()
        };
        (updates, tx)
    }

    pub fn start(&mut self, ctx: egui::Context) {
        // Only release-workflow builds should offer to overwrite themselves.
        if option_env!("EQ_LAUNCHER_COMMIT").is_none() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.check = Some(rx);
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let result = launcher_update::check(&Control {
                cancel: &cancel,
                progress: &|_, _| {},
            });
            let _ = tx.send(result.unwrap_or_default());
            ctx.request_repaint();
        });
    }

    fn install(&mut self, offer: Offer, ctx: egui::Context) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let bytes = Arc::new(AtomicUsize::new(0));
        self.transfer = Some(Transfer {
            cancel: cancel.clone(),
            bytes: bytes.clone(),
            size: offer.size(),
            result: rx,
        });
        std::thread::spawn(move || {
            let result = offer.install(&Control {
                cancel: &cancel,
                progress: &|n, _| {
                    bytes.store(n, Ordering::Relaxed);
                },
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    pub fn draw(&mut self, ctx: &egui::Context, idle: bool) {
        if let Some(rx) = &self.check {
            match rx.try_recv() {
                Ok(value) => {
                    self.offer = value;
                    self.check = None;
                }
                Err(TryRecvError::Disconnected) => self.check = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(job) = &self.transfer {
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                job.cancel.store(true, Ordering::Relaxed);
            }
            match job.result.try_recv() {
                Ok(Ok(())) => self.restarting = true,
                Ok(Err(e)) if !job.cancel.load(Ordering::Relaxed) => {
                    self.message = Some(format!("Could not install the launcher update. {e:#}"))
                }
                Ok(Err(_)) => {}
                Err(TryRecvError::Disconnected) => {
                    self.message = Some("The update stopped unexpectedly.".into())
                }
                Err(TryRecvError::Empty) => {
                    egui::Modal::new("launcher-transfer".into()).show(ctx, |ui| {
                        ui.set_width(380.);
                        let n = job.bytes.load(Ordering::Relaxed) as u64;
                        ui.heading(if n < job.size {
                            "Downloading EQ Launcher"
                        } else {
                            "Verifying EQ Launcher"
                        });
                        ui.add(
                            egui::ProgressBar::new(n as f32 / job.size as f32).show_percentage(),
                        );
                        if ui
                            .add_enabled(
                                !job.cancel.load(Ordering::Relaxed),
                                egui::Button::new("Cancel"),
                            )
                            .clicked()
                        {
                            job.cancel.store(true, Ordering::Relaxed);
                        }
                    });
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
            }
            self.transfer = None;
        }
        if self.restarting {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if let Some(message) = &self.message {
            let modal = egui::Modal::new("launcher-error".into()).show(ctx, |ui| {
                ui.set_width(400.);
                ui.label(message);
                ui.button("Close").clicked()
            });
            if modal.inner || modal.should_close() {
                self.message = None;
            }
        } else if idle && let Some(offer) = &self.offer {
            let mut approve = false;
            let mut dismiss = false;
            let id = egui::Id::new("launcher-offer");
            let opening = ctx.memory(|m| m.top_modal_layer().is_none_or(|layer| layer.id != id));
            let modal=egui::Modal::new(id).show(ctx,|ui|{
                ui.set_width(400.);
                ui.heading(format!("Update EQ Launcher to {}?",offer.release()));
                ui.label(format!("Installed {}  ·  Download {}",env!("CARGO_PKG_VERSION"),capacity(offer.size())));
                ui.label("The launcher will restart after the update. Your game files and settings stay in place.");
                ui.horizontal(|ui|{
                    approve=ui.button("Update and restart").clicked();
                    dismiss=ui.button("Later").clicked();
                });
            });
            if !opening {
                if dismiss || modal.should_close() {
                    self.offer = None;
                } else if approve && let Some(offer) = self.offer.take() {
                    self.install(offer, ctx.clone());
                }
            }
        }
    }
}
