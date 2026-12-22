//! The worker reports steps in order. Only a new step or a successful finish
//! marks the previous step complete. Byte counts alone do not imply success.
use super::*;

#[derive(Clone, Default)]
pub(super) struct History {
    steps: Vec<Step>,
    finished: bool,
}

#[derive(Clone)]
struct Step {
    title: &'static str,
    disc: Option<Disc>,
    done: usize,
    total: usize,
}

#[derive(Clone, Copy)]
enum Disc {
    Local(usize),
    Physical(usize),
    Archive,
}

impl Disc {
    fn progress(self, done: usize, total: usize) -> (usize, f32) {
        let (number, within, size) = match self {
            Self::Local(n) | Self::Physical(n) => (n, done as u64, total as u64),
            Self::Archive => {
                // The ZIP reader reports cumulative bytes. The five ISOs
                // differ in size, so advance at each actual image boundary.
                let mut remaining = done as u64;
                let mut images = titanium::disc_image_sizes().into_iter().enumerate();
                let Some((i, size)) = images.find(|(_, size)| {
                    if remaining <= *size {
                        return true;
                    }
                    remaining -= *size;
                    false
                }) else {
                    return (5, 1.);
                };
                (i + 1, remaining, size)
            }
        };
        let fraction = within as f32 / size.max(1) as f32;
        (number, ((number - 1) as f32 + fraction) / 5.)
    }
}

impl History {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn stage(&mut self, stage: &'static str) {
        if self.finished {
            return;
        }
        let disc = match stage {
            "Copying and checking local discs" => {
                // Local images can be selected in any order.
                let next = match self.steps.last().and_then(|s| s.disc) {
                    Some(Disc::Local(n)) => (n + 1).min(5),
                    _ => 1,
                };
                Some(Disc::Local(next))
            }
            "Extracting and verifying five discs" => Some(Disc::Archive),
            _ => stage
                .strip_prefix("Reading CD ")
                .and_then(|s| s.strip_suffix(" of 5"))
                .and_then(|n| n.parse().ok())
                .filter(|n| (1..=5).contains(n))
                .map(Disc::Physical),
        };
        let title = match (disc, stage) {
            (Some(Disc::Physical(_)), _) => "Reading CDs",
            (Some(_), _) => "Preparing disc images",
            (_, "Reading disc cabinets") => "Reading installation files",
            (_, "Checking ZIP integrity") => "Checking the Titanium download",
            (_, "Verifying installation") => "Checking the installed game",
            _ => stage,
        };
        // A repeated CD number is a retry, not a completed disc.
        if let Some(last) = self.steps.last_mut()
            && last.title == title
        {
            last.disc = disc;
            last.done = 0;
            last.total = 0;
            return;
        }
        self.steps.push(Step {
            title,
            disc,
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
                ui.strong(self.title);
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
                ui.colored_label(MUTED, self.title);
            }
        });
        if active && (self.total > 0 || self.disc.is_some()) {
            let (fraction, amount) = if let Some(disc) = self.disc {
                let (n, progress) = disc.progress(self.done, self.total);
                (progress, format!("Disc {n} of 5"))
            } else {
                (self.done as f32 / self.total as f32, self.amount())
            };
            ui.horizontal(|ui| {
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .desired_width((ui.available_width() - 172.).max(60.))
                        .show_percentage(),
                );
                ui.colored_label(MUTED, amount);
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
    fn local_discs_share_one_card_and_keep_other_steps() {
        let mut history = History::new();
        history.update(1, 2);
        assert!(history.steps.is_empty());
        history.stage("Downloading Project 1999 files");
        history.update(1 << 20, 2 << 20);
        assert_eq!(history.steps[0].amount(), "1.0 / 2.0 MiB");
        for i in 1..=5 {
            history.stage("Copying and checking local discs");
            let disc = history.steps[1].disc.unwrap();
            assert_eq!(disc.progress(0, 0), (i, (i - 1) as f32 / 5.));
            history.update(1, 2);
            assert_eq!(disc.progress(1, 2), (i, (i as f32 - 0.5) / 5.));
            history.update(2, 2);
            assert_eq!(disc.progress(2, 2), (i, i as f32 / 5.));
        }
        history.stage("Reading disc cabinets");
        assert_eq!(history.steps.len(), 3);
        assert_eq!(history.steps[1].title, "Preparing disc images");
        assert_eq!(history.steps[2].title, "Reading installation files");
    }

    #[test]
    fn physical_retry_only_resets_the_active_fifth() {
        let mut history = History::new();
        history.stage("Reading CD 1 of 5");
        history.update(5, 5);
        history.stage("Reading CD 2 of 5");
        history.update(1, 2);
        history.stage("Reading CD 2 of 5");
        assert_eq!(history.steps.len(), 1);
        let step = &history.steps[0];
        assert_eq!(step.disc.unwrap().progress(step.done, step.total), (2, 0.2));
    }

    #[test]
    fn archive_uses_equal_fifths_for_unequal_size_images() {
        let mut history = History::new();
        history.stage("Extracting and verifying five discs");
        let disc = history.steps[0].disc.unwrap();
        let sizes = titanium::disc_image_sizes();
        let total = sizes.iter().sum::<u64>() as usize;
        let mut done = 0;
        for (index, size) in sizes.into_iter().enumerate() {
            assert_eq!(
                disc.progress(done + size as usize / 2, total),
                (index + 1, (index as f32 + 0.5) / 5.)
            );
            done += size as usize;
            assert_eq!(
                disc.progress(done, total),
                (index + 1, (index + 1) as f32 / 5.)
            );
        }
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
        assert!(visible(&out, "Checking the installed game"));
        assert!(visible(&out, "5 / 10 files"));
        assert!(!visible(&out, "Checking space"));
        history.finish();
        history.stage("Late callback");
        assert_eq!(history.steps.len(), 5);
        frame(&history);
        let out = frame(&history);
        assert!(visible(&out, "Checking the installed game"));
        assert!(!visible(&out, "5 / 10 files"));
    }
}
