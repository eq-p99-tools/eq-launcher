//! The worker reports steps in order. Only a new step or a successful finish
//! marks the previous step complete. Byte counts alone do not imply success.
use super::*;

#[derive(Clone, Default)]
pub(super) struct History {
    steps: Vec<Step>,
    finished: bool,
    iso_copies: usize,
}

#[derive(Clone)]
struct Step {
    title: String,
    done: usize,
    total: usize,
}

impl History {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn stage(&mut self, stage: &'static str) {
        if self.finished {
            return;
        }
        let title = if stage == "Copying and checking local discs" {
            // ISOs can be selected in any order. Count copies, not disc IDs.
            self.iso_copies += 1;
            format!("Copying and checking ISO {} of 5", self.iso_copies)
        } else {
            stage.to_owned()
        };
        // Retrying a physical disc does not mean the last attempt succeeded.
        if let Some(last) = self.steps.last_mut()
            && last.title == title
        {
            last.done = 0;
            last.total = 0;
            return;
        }
        self.steps.push(Step {
            title,
            done: 0,
            total: 0,
        });
    }

    pub(super) fn update(&mut self, done: usize, total: usize) {
        if !self.finished
            && let Some(step) = self.steps.last_mut()
        {
            step.done = done.min(total);
            step.total = total;
        }
    }

    pub(super) fn finish(&mut self) {
        self.finished = true;
    }

    pub(super) fn draw(&self, ui: &mut Ui) {
        let height = ui
            .available_height()
            .min(ui.clip_rect().bottom() - ui.cursor().top() - 8.)
            .clamp(90., 480.);
        let id = ui.make_persistent_id("last install step");
        let state = (self.steps.len(), self.finished);
        let changed = ui.data_mut(|d| {
            let old = d.get_temp::<(usize, bool)>(id);
            d.insert_temp(id, state);
            old != Some(state)
        });
        egui::ScrollArea::vertical()
            .id_salt("installation steps")
            .max_height(height)
            .min_scrolled_height(80.)
            .auto_shrink([false, false])
            .animated(false)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for (i, step) in self.steps.iter().enumerate() {
                    let active = !self.finished && i + 1 == self.steps.len();
                    card(ui, |ui| step.draw(ui, active));
                }
                // Let the user scroll back during a long transfer. Only bring
                // the latest card back into view on a transition.
                if changed {
                    ui.scroll_to_cursor(Some(egui::Align::Max));
                }
            });
    }
}

impl Step {
    fn draw(&self, ui: &mut Ui, active: bool) {
        ui.spacing_mut().interact_size.y = 20.;
        ui.horizontal(|ui| {
            if active {
                ui.add(egui::Spinner::new().size(18.).color(GOLD));
                ui.strong(&self.title);
            } else {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(18., 18.), egui::Sense::hover());
                let c = rect.center();
                ui.painter().circle_filled(c, 9., MINT);
                let stroke = egui::Stroke::new(2., INK);
                let joint = c + egui::vec2(-1., 3.);
                ui.painter()
                    .line_segment([c + egui::vec2(-5., -1.), joint], stroke);
                ui.painter()
                    .line_segment([joint, c + egui::vec2(5., -4.)], stroke);
                ui.colored_label(MUTED, &self.title);
            }
        });
        if active && self.total > 0 {
            ui.horizontal(|ui| {
                ui.add(
                    egui::ProgressBar::new(self.done as f32 / self.total as f32)
                        .desired_width((ui.available_width() - 172.).max(60.))
                        .show_percentage(),
                );
                ui.colored_label(MUTED, self.amount());
            });
        } else {
            let fraction = if active { 0. } else { 1. };
            ui.add(
                egui::ProgressBar::new(fraction)
                    .desired_height(5.)
                    .fill(if active { GOLD } else { MINT })
                    .animate(active),
            );
        }
    }

    fn amount(&self) -> String {
        // Media transfers are at least 500 KiB. Other counters count files.
        if self.total > 100_000 {
            transfer_amount(self.done, self.total)
        } else {
            format!("{} / {} files", self.done, self.total)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_reset_one_card_and_isos_keep_distinct_steps() {
        let mut history = History::new();
        history.update(1, 2);
        assert!(history.steps.is_empty());
        history.stage("Reading CD 1 of 5");
        history.update(1 << 20, 2 << 20);
        assert_eq!(history.steps[0].amount(), "1.0 / 2.0 MiB");
        history.stage("Reading CD 1 of 5");
        assert_eq!(history.steps.len(), 1);
        assert_eq!(history.steps[0].total, 0);
        for _ in 0..5 {
            history.stage("Copying and checking local discs");
        }
        assert_eq!(history.steps.len(), 6);
        assert_eq!(history.steps[5].title, "Copying and checking ISO 5 of 5");
    }

    #[test]
    fn compact_history_reveals_the_latest_card_and_finishes_without_a_live_counter() {
        let ctx = egui::Context::default();
        theme(&ctx);
        let frame = |history: &History| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(540., 164.),
                    )),
                    ..Default::default()
                },
                |ui| history.draw(ui),
            );
            out.textures_delta.clear();
            out
        };
        let visible = |out: &egui::FullOutput, text: &str| {
            out.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.text() == text && s.clip_rect.contains_rect(t.visual_bounding_rect()))
            })
        };
        let mut history = History::new();
        for name in [
            "Checking space",
            "Checking ZIP",
            "Reading cabinets",
            "Extracting files",
        ] {
            history.stage(name);
            frame(&history);
        }
        history.stage("Verifying installation");
        history.update(5, 10);
        frame(&history);
        let out = frame(&history);
        assert!(visible(&out, "Verifying installation"));
        assert!(visible(&out, "5 / 10 files"));
        assert!(!visible(&out, "Checking space"));
        history.finish();
        history.stage("Late callback");
        assert_eq!(history.steps.len(), 5);
        frame(&history);
        let out = frame(&history);
        assert!(visible(&out, "Verifying installation"));
        assert!(!visible(&out, "5 / 10 files"));
    }
}
