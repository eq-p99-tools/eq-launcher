//! Local overrides change the review list, never the scanner's evidence.
use crate::view::{GOLD, MINT, MUTED, choice, file_count, state};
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

#[derive(PartialEq, Eq, Clone, Copy)]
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

    pub fn draw(&mut self, ui: &mut Ui, report: &Report, added: usize) {
        if added > 0 {
            ui.colored_label(
                MINT,
                format!(
                    "Repaired {} and checked the installation again.",
                    file_count(added)
                ),
            );
        }
        let mut different = Vec::new();
        let mut allowed = Vec::new();
        let mut verified = Vec::new();
        let mut outside = 0;
        for (i, f) in report.findings.iter().enumerate() {
            if matches!(f.state, State::Unexpected | State::Excluded) {
                outside += 1;
                continue;
            }
            match self.category(f) {
                Tab::Differences => different.push(i),
                Tab::Allowed => allowed.push(i),
                Tab::Verified => verified.push(i),
            }
        }
        ui.horizontal_wrapped(|ui| {
            for (tab, name, count) in [
                (Tab::Differences, "Differences", different.len()),
                (Tab::Allowed, "Allowed", allowed.len()),
                (Tab::Verified, "Verified", verified.len()),
            ] {
                let selected = self.tab == tab;
                if choice(ui, selected, format!("{name}  {count}")).clicked() && !selected {
                    self.tab = tab;
                    self.indices.clear();
                    self.message = None;
                }
            }
            ui.colored_label(MUTED, format!("Outside selection: {outside}"));
        });
        if let Err(e) = &self.rules {
            ui.colored_label(GOLD, format!("Local allowances unavailable. {e:#}"));
        }
        let rows = match self.tab {
            Tab::Differences => different,
            Tab::Allowed => allowed,
            Tab::Verified => verified,
        };
        let eligible = rows
            .iter()
            .filter(|i| report.findings[**i].actual.is_some())
            .count();
        if eligible > 0 && self.rules.is_ok() {
            ui.label(RichText::new("Allowances apply only to these exact bytes. Hover over a file to compare SHA-256 and size.").color(MUTED));
            let mut action = None;
            ui.horizontal_wrapped(|ui| {
                let title = if self.tab == Tab::Allowed {
                    "Revoke selected"
                } else {
                    "Allow selected"
                };
                if ui
                    .add_enabled(
                        !self.indices.is_empty(),
                        egui::Button::new(format!("{title} ({})", self.indices.len())),
                    )
                    .clicked()
                {
                    action = Some(false)
                }
                if self.tab == Tab::Differences
                    && ui.button(format!("Allow all ({eligible})")).clicked()
                {
                    action = Some(true)
                }
            });
            if let Some(all) = action {
                if let Err(e) = self.update(report, all) {
                    self.message = Some(format!("Could not save. {e:#}. Scan again to refresh."));
                }
                ui.ctx().request_repaint();
                return;
            }
        }
        if let Some(msg) = &self.message {
            ui.colored_label(GOLD, msg);
        }
        if rows.is_empty() {
            ui.label(match self.tab {
                Tab::Differences => "No remaining differences.",
                Tab::Allowed => "No current overrides allowed.",
                Tab::Verified => "No selected files matched the inventory.",
            });
        }
        egui::ScrollArea::vertical()
            .id_salt("review")
            .max_height(225.)
            .show_rows(ui, 24., rows.len(), |ui, range| {
                for index in &rows[range] {
                    let f = &report.findings[*index];
                    let (label, color) = if self.tab == Tab::Allowed {
                        ("Allowed", MINT)
                    } else {
                        state(f.state)
                    };
                    ui.push_id(*index, |ui| {
                        ui.horizontal(|ui| {
                            let mut selected = self.indices.contains(index);
                            if f.actual.is_some() && self.rules.is_ok() {
                                if ui
                                    .checkbox(&mut selected, "")
                                    .on_hover_text(&f.path)
                                    .changed()
                                {
                                    if selected {
                                        self.indices.insert(*index);
                                    } else {
                                        self.indices.remove(index);
                                    }
                                }
                            } else {
                                ui.add_space(20.);
                            }
                            ui.add_sized(
                                [95., 23.],
                                egui::Label::new(RichText::new(label).color(color))
                                    .halign(egui::Align::Min),
                            );
                            let details = self.expected.get(&f.path);
                            let mut line = f.path.clone();
                            if let (Some(actual), Some(expected)) = (&f.actual, details) {
                                line.push_str(&format!(
                                    "    {} to {} bytes",
                                    expected.size, actual.size
                                ));
                            }
                            let row = egui::Label::new(line)
                                .truncate()
                                .show_tooltip_when_elided(false);
                            ui.add(row).on_hover_ui(|ui| {
                                ui.strong(&f.path);
                                if let Some(e) = details {
                                    ui.label(format!(
                                        "Expected: {} bytes · {}",
                                        e.size, e.component
                                    ));
                                    ui.monospace(&e.sha256);
                                }
                                if let Some(a) = &f.actual {
                                    ui.label(format!("Installed: {} bytes", a.size));
                                    ui.monospace(&a.sha256);
                                }
                            });
                        })
                    });
                }
            });
    }
}
