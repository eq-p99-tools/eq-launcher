//! Local overrides change the review list, never the scanner's evidence.
use crate::view::{BUTTON_HEIGHT, GOLD, MINT, MUTED, choice, primary, state};
use anyhow::{Context, Result};
use eframe::egui::{self, RichText, Ui};
use eq_install::{Entry, Finding, Report, Selection, State, allow::Rules};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

pub fn config_path() -> Result<PathBuf> {
    Ok(eq_install::config_dir()?.join("allowed-files.json"))
}

/// Missing-only plans cannot write over a local difference. A replacement
/// plan must be able to consult the installation's allowances first.
pub fn repair_config(path: Result<PathBuf>, include_damaged: bool) -> Result<Option<PathBuf>> {
    if include_damaged {
        Ok(Some(path.context(
            "Cannot check local allowances for replacement",
        )?))
    } else {
        Ok(path.ok())
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Hash, Debug)]
enum Tab {
    Differences,
    Allowed,
    Verified,
}

pub struct Review {
    rules: Result<Rules>,
    expected: BTreeMap<String, Entry>,
    indices: BTreeSet<usize>,
    tab: Tab,
    message: Option<String>,
}

impl Review {
    pub fn load(config: Result<PathBuf>, root: &Path, selection: Selection) -> Self {
        Self {
            rules: config.and_then(|path| Rules::load(&path, root, &selection)),
            expected: selection
                .files
                .into_iter()
                .map(|e| (e.path.clone(), e))
                .collect(),
            indices: BTreeSet::new(),
            tab: Tab::Differences,
            message: None,
        }
    }

    pub fn ignored(&self, f: &Finding) -> bool {
        self.category(f) == Tab::Allowed
    }

    fn category(&self, f: &Finding) -> Tab {
        if f.state == State::Verified {
            Tab::Verified
        } else if f.actual.is_some() && self.rules.as_ref().is_ok_and(|r| r.allows(f)) {
            Tab::Allowed
        } else {
            Tab::Differences
        }
    }

    fn update(&mut self, report: &Report, all: bool) -> Result<()> {
        let allow = self.tab == Tab::Differences;
        anyhow::ensure!(
            allow || self.tab == Tab::Allowed,
            "Select a difference first"
        );
        let files: Vec<_> = report
            .findings
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                (f.actual.is_some()
                    && self.category(f) == self.tab
                    && (all || self.indices.contains(&i)))
                .then_some(f)
            })
            .collect();
        anyhow::ensure!(!files.is_empty(), "No eligible differences");
        self.rules
            .as_mut()
            .map_err(|e| anyhow::anyhow!("{e:#}"))?
            .set(&files, allow)?;
        self.indices.clear();
        self.message = None;
        Ok(())
    }

    fn row(&mut self, ui: &mut Ui, index: usize, f: &Finding, can_select: bool) {
        ui.horizontal(|ui| {
            let height = ui.spacing().interact_size.y;
            ui.set_height(height);
            if can_select {
                ui.allocate_ui(egui::vec2(26., height), |ui| {
                    ui.set_width(26.);
                    if f.actual.is_some() {
                        let mut selected = self.indices.contains(&index);
                        if ui
                            .checkbox(&mut selected, "")
                            .on_hover_text(&f.path)
                            .changed()
                        {
                            if selected {
                                self.indices.insert(index);
                            } else {
                                self.indices.remove(&index);
                            }
                        }
                    }
                });
            }
            let (label, color) = if self.tab == Tab::Allowed {
                ("Ignored", MUTED)
            } else {
                state(f.state)
            };
            let width = (ui.available_width() - 104. - ui.spacing().item_spacing.x).max(0.);
            ui.allocate_ui(egui::vec2(width, height), |ui| {
                ui.set_width(width);
                let name = egui::Label::new(&f.path)
                    .truncate()
                    .show_tooltip_when_elided(false);
                ui.add(name).on_hover_ui(|ui| {
                    ui.strong(&f.path);
                    if let Some(expected) = self.expected.get(&f.path) {
                        ui.label(format!("Expected · {} bytes", expected.size));
                        ui.monospace(format!("SHA-256 {}", expected.sha256));
                    }
                    if let Some(actual) = &f.actual {
                        ui.label(format!("Installed · {} bytes", actual.size));
                        ui.monospace(format!("SHA-256 {}", actual.sha256));
                    }
                });
            });
            ui.colored_label(color, label);
        });
    }

    pub fn draw(
        &mut self,
        ui: &mut Ui,
        report: &Report,
        include_modified: &mut bool,
        repair: bool,
    ) -> bool {
        let mut different = Vec::new();
        let mut ignored = Vec::new();
        let mut verified = Vec::new();
        for (index, f) in report.findings.iter().enumerate() {
            if matches!(f.state, State::Unexpected | State::Excluded) {
                continue;
            }
            match self.category(f) {
                Tab::Differences => different.push(index),
                Tab::Allowed => ignored.push(index),
                Tab::Verified => verified.push(index),
            }
        }
        let modified = different
            .iter()
            .filter(|&&i| report.findings[i].actual.is_some())
            .count();
        let has_differences = !different.is_empty();
        ui.horizontal(|ui| {
            for (tab, name, count) in [
                (Tab::Differences, "Differences", different.len()),
                (Tab::Allowed, "Ignored changes", ignored.len()),
                (Tab::Verified, "Verified", verified.len()),
            ] {
                let selected = self.tab == tab;
                if choice(ui, selected, format!("{name}  {count}")).clicked() && !selected {
                    self.tab = tab;
                    self.indices.clear();
                    self.message = None;
                }
            }
        });
        let rows = match self.tab {
            Tab::Differences => different,
            Tab::Allowed => ignored,
            Tab::Verified => verified,
        };
        let can_select = self.rules.is_ok()
            && match self.tab {
                Tab::Differences => modified > 0,
                Tab::Allowed => !rows.is_empty(),
                Tab::Verified => false,
            };
        if let Some(message) = &self.message {
            ui.add(egui::Label::new(RichText::new(message).color(GOLD)).truncate());
        } else if let Err(e) = &self.rules {
            ui.colored_label(GOLD, "Couldn’t load ignored changes.")
                .on_hover_text(format!("{e:#}"));
        } else if can_select {
            ui.colored_label(MUTED,if self.tab==Tab::Allowed {
                "These files are kept as they are. Select files to check them again."
            } else {
                "Want to keep your edits? Ignore them here. We’ll flag them again if they change."
            });
        }
        ui.separator();
        let gap = ui.spacing().item_spacing.y;
        let available = (ui.available_height() - BUTTON_HEIGHT - 3. * gap - 1.).max(32.);
        let row_height = 26.;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), available),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_min_height(available);
                if rows.is_empty() {
                    ui.colored_label(
                        if self.tab == Tab::Differences {
                            MINT
                        } else {
                            MUTED
                        },
                        match self.tab {
                            Tab::Differences => "No remaining differences.",
                            Tab::Allowed => "No changes ignored.",
                            Tab::Verified => "No matching files found.",
                        },
                    );
                    return;
                }
                ui.spacing_mut().item_spacing.y = 3.;
                ui.spacing_mut().interact_size.y = row_height;
                egui::ScrollArea::vertical()
                    .id_salt(("scan", self.tab))
                    .max_height(available)
                    .show_rows(ui, row_height, rows.len(), |ui, range| {
                        for &index in &rows[range] {
                            let finding = &report.findings[index];
                            ui.push_id(index, |ui| self.row(ui, index, finding, can_select));
                        }
                    });
            },
        );
        ui.separator();
        let mut action = None;
        let mut preview = false;
        ui.horizontal(|ui| {
            if can_select {
                let title = if self.tab == Tab::Allowed { "Stop ignoring" } else { "Ignore selected" };
                let button=egui::Button::new(format!("{title} ({})",self.indices.len()));
                if ui.add_enabled(!self.indices.is_empty(), button).clicked() {
                    action = Some(false);
                }
                if self.tab == Tab::Differences && ui.button(format!("Ignore all modified ({modified})")).clicked() {
                    action = Some(true);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                preview = primary(ui, "Preview repair", repair && has_differences);
                if modified > 0 && repair {
                    ui.checkbox(include_modified, "Include modified files")
                        .on_hover_text("Preview replacements for edited files too. Ignored changes will be kept.");
                }
            });
        });
        if let Some(all) = action {
            if let Err(e) = self.update(report, all) {
                self.message = Some(format!(
                    "Couldn’t save your choices. Verify files again. {e:#}"
                ));
            }
            ui.ctx().request_repaint();
            return false;
        }
        preview
    }
}
