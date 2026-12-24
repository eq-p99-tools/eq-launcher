//! Local overrides change the review list, never the scanner's evidence.
use crate::file_groups::{FileGroup, file_groups};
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

#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Group(usize),
}

enum GroupKind {
    Install,
    Missing,
    Edits(Tab),
}

struct ScanGroup {
    files: FileGroup,
    expanded: bool,
    kind: GroupKind,
}

pub struct Review {
    pub verified: Option<std::sync::Arc<eq_install::repair::torrent::VerifiedFiles>>,
    rules: Result<Rules>,
    repairable: BTreeSet<String>,
    replaceable: BTreeSet<String>,
    previous: BTreeMap<String, Vec<(u64, String)>>,
    expected: BTreeMap<String, Entry>,
    single_installs: BTreeMap<usize, String>,
    groups: Vec<ScanGroup>,
    membership: Vec<Option<usize>>,
    indices: BTreeSet<usize>,
    tab: Tab,
    message: Option<String>,
}

impl Review {
    pub fn load(config: Result<PathBuf>, root: &Path, selection: Selection) -> Self {
        Self {
            verified: None,
            repairable: BTreeSet::new(),
            replaceable: BTreeSet::new(),
            previous: BTreeMap::new(),
            single_installs: BTreeMap::new(),
            groups: Vec::new(),
            membership: Vec::new(),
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

    pub fn load_with_sources(
        config: Result<PathBuf>,
        root: &Path,
        selection: Selection,
        bundle: Option<&crate::torrents::Bundle>,
        control: &eq_install::Control<'_>,
    ) -> Self {
        let publisher_paths =
            bundle.and_then(|b| crate::https_packs::publisher_paths(b, &selection).ok());
        let mut review = Self::load(config, root, selection);
        review.limit_repairs(bundle, control);
        if let Some(paths) = publisher_paths {
            for (path, replaceable) in paths {
                if replaceable {
                    review.replaceable.insert(path.clone());
                }
                review.repairable.insert(path);
            }
        }
        review
    }

    fn limit_repairs(
        &mut self,
        bundle: Option<&crate::torrents::Bundle>,
        control: &eq_install::Control<'_>,
    ) {
        use crate::torrents::Bundle;
        let Some(bundle) = bundle else { return };
        let Ok(release) = bundle.release(control) else {
            return;
        };
        for entry in release.catalog().available() {
            if self.expected.get(&entry.path).is_some_and(|expected| {
                expected.kind == entry.kind
                    && expected.sha256 == entry.sha256
                    && expected.size == entry.size
            }) {
                self.repairable.insert(entry.path.clone());
                if eq_install::repair::torrent::can_offer_replacement(
                    entry,
                    matches!(bundle, Bundle::Signed(_)),
                ) {
                    self.replaceable.insert(entry.path.clone());
                }
            }
        }
        if let Bundle::Signed(data) = bundle {
            for entry in data.previous_packs() {
                if matches!(entry.kind, eq_install::Kind::Map | eq_install::Kind::Skin)
                    && self.repairable.contains(&entry.path)
                {
                    self.previous
                        .entry(entry.path)
                        .or_default()
                        .push((entry.size, entry.sha256));
                }
            }
        }
    }

    // Keep edited files out of missing-pack groups even in the same folder.
    pub fn group_files(&mut self, report: &Report, labels: &BTreeMap<String, String>) {
        let missing = report.findings.iter().enumerate().filter_map(|(i, f)| {
            if f.state != State::Missing {
                return None;
            }
            self.expected.get(&f.path).map(|entry| (i, entry))
        });
        self.groups.clear();
        self.single_installs.clear();
        for files in file_groups(missing, labels) {
            let installable = files
                .indices
                .iter()
                .all(|&i| self.repairable.contains(&report.findings[i].path));
            if let [index] = files.indices.as_slice() {
                let entry = &self.expected[&report.findings[*index].path];
                let cursor = eq_install::manifest::is_cursor(entry);
                if installable && cursor {
                    self.single_installs
                        .insert(*index, crate::view::pack_label(&files.label, cursor));
                }
                continue;
            }
            self.groups.push(ScanGroup {
                files,
                expanded: false,
                kind: if installable {
                    GroupKind::Install
                } else {
                    GroupKind::Missing
                },
            });
        }
        self.group_edits(report);
    }

    // Rebuild after an ignore or undo. No folder rule is persisted. Each
    // selected file must still pass the normal exact-fingerprint checks.
    fn group_edits(&mut self, report: &Report) {
        self.groups
            .retain(|g| !matches!(g.kind, GroupKind::Edits(_)));
        let mut folders = BTreeMap::<(&str, bool), Vec<usize>>::new();
        for (i, f) in report.findings.iter().enumerate() {
            if matches!(
                f.state,
                State::HashMismatch | State::SizeMismatch | State::Customized
            ) && f.actual.is_some()
                && let Some((folder, _)) = f.path.rsplit_once('/')
            {
                folders
                    .entry((folder, self.ignored(f)))
                    .or_default()
                    .push(i);
            }
        }
        for ((folder, ignored), indices) in folders {
            if indices.len() > 1 {
                self.groups.push(ScanGroup {
                    files: FileGroup {
                        label: folder.into(),
                        indices,
                    },
                    expanded: false,
                    kind: GroupKind::Edits(if ignored {
                        Tab::Allowed
                    } else {
                        Tab::Differences
                    }),
                });
            }
        }
        self.membership = vec![None; report.findings.len()];
        for (index, group) in self.groups.iter().enumerate() {
            for &i in &group.files.indices {
                self.membership[i] = Some(index);
            }
        }
    }

    fn visible_rows(&self, indices: Vec<usize>) -> Vec<Row> {
        if self.tab == Tab::Verified || self.groups.is_empty() {
            return indices.into_iter().map(Row::File).collect();
        }
        let mut visible = Vec::new();
        for i in indices {
            let Some(&Some(group)) = self.membership.get(i) else {
                visible.push(Row::File(i));
                continue;
            };
            let item = &self.groups[group];
            if item.files.indices[0] == i {
                visible.push(Row::Group(group));
                if item.expanded {
                    visible.extend(item.files.indices.iter().copied().map(Row::File));
                }
            }
        }
        visible
    }

    fn repair_counts(&self, differences: &[usize], report: &Report) -> (usize, usize) {
        let mut standard = 0;
        let mut edited = 0;
        for &index in differences {
            let f = &report.findings[index];
            if !self.repairable.contains(&f.path) {
                continue;
            }
            if f.state == State::Missing {
                standard += 1;
            } else if let Some(actual) = &f.actual {
                if self.previous.get(&f.path).is_some_and(|known| {
                    known
                        .iter()
                        .any(|(size, hash)| *size == actual.size && *hash == actual.sha256)
                }) {
                    standard += 1;
                } else if self.replaceable.contains(&f.path) {
                    edited += 1;
                }
            }
        }
        (standard, edited)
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
        self.group_edits(report);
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
            let install = self.single_installs.get(&index);
            let (label, color) = if install.is_some() {
                ("To install", MINT)
            } else if self.tab == Tab::Allowed {
                ("Ignored", MUTED)
            } else {
                state(f.state)
            };
            let width = (ui.available_width() - 104. - ui.spacing().item_spacing.x).max(0.);
            ui.allocate_ui(egui::vec2(width, height), |ui| {
                ui.set_width(width);
                let name = egui::Label::new(install.unwrap_or(&f.path))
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
        switching: bool,
        updates: Option<(&mut crate::versions::Check, &mut crate::session::Session)>,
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
        let (standard, changed) = self.repair_counts(&different, report);
        let unavailable = different.len() - standard - changed;
        // Updates belong in the tab count but never in file actions or allowances.
        let updates_count = updates
            .as_ref()
            .map_or(0, |(check, _)| check.difference_count());
        ui.horizontal(|ui| {
            for (tab, name, count) in [
                (
                    Tab::Differences,
                    "Differences",
                    different.len() + updates_count,
                ),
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
        let managed_update = updates.as_ref().is_some_and(|(check, session)| {
            session.downloads.ma && check.managed_offer().is_some()
        });
        if self.tab == Tab::Differences
            && let Some((check, session)) = updates
        {
            check.draw_rows(ui, session);
        }
        let rows = self.visible_rows(match self.tab {
            Tab::Differences => different,
            Tab::Allowed => ignored,
            Tab::Verified => verified,
        });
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
            ui.colored_label(
                MUTED,
                if self.tab == Tab::Allowed {
                    "These files are kept as they are. Select files to check them again."
                } else {
                    "Check the edits you want to ignore. We’ll flag them again if they change."
                },
            );
        }
        ui.separator();
        if self.tab == Tab::Differences && unavailable > 0 && repair {
            ui.colored_label(
                MUTED,
                format!(
                    "{} can’t be repaired and will be left alone.",
                    crate::file_count(unavailable)
                ),
            );
        }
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
                            Tab::Differences if switching => {
                                "Files verified. Review your pack changes before applying them."
                            }
                            Tab::Differences => "No file differences.",
                            Tab::Allowed => "No changes ignored.",
                            Tab::Verified => "No matching files found.",
                        },
                    );
                    if self.tab == Tab::Allowed {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Choose edits to keep in");
                            if ui.link("Differences").clicked() {
                                self.tab = Tab::Differences;
                                self.indices.clear();
                                self.message = None;
                            }
                        });
                    }
                    return;
                }
                ui.spacing_mut().item_spacing.y = 3.;
                ui.spacing_mut().interact_size.y = row_height;
                egui::ScrollArea::vertical()
                    .id_salt(("scan", self.tab))
                    // Keep the floating scrollbar at the panel edge, clear of the status text.
                    .auto_shrink([false, true])
                    .max_height(available)
                    .show_rows(ui, row_height, rows.len(), |ui, range| {
                        for &row in &rows[range] {
                            match row {
                                Row::File(index) => {
                                    let finding = &report.findings[index];
                                    let child =
                                        self.membership.get(index).is_some_and(Option::is_some);
                                    ui.push_id(index, |ui| {
                                        if child {
                                            ui.horizontal(|ui| {
                                                ui.add_space(26.);
                                                self.row(ui, index, finding, can_select);
                                            });
                                        } else {
                                            self.row(ui, index, finding, can_select);
                                        }
                                    });
                                }
                                Row::Group(index) => {
                                    ui.push_id(("group", self.tab, index), |ui| {
                                        self.groups[index].draw(ui, can_select, &mut self.indices)
                                    });
                                }
                            }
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
                if self.tab == Tab::Differences && ui.button(format!("Ignore all ({modified})")).clicked() {
                    action = Some(true);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let count = standard + usize::from(managed_update) + if *include_modified {changed} else {0};
                // A switch can copy a pack from disk without any download.
                let label = if switching { "Review changes".into() } else { format!("Review changes ({count})") };
                preview = primary(ui, &label, managed_update || (repair && (count>0 || switching)));
                if changed > 0 && repair {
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

impl ScanGroup {
    fn draw(&mut self, ui: &mut Ui, can_select: bool, selected: &mut BTreeSet<usize>) {
        ui.horizontal(|ui| {
            let height = ui.spacing().interact_size.y;
            ui.set_height(height);
            if matches!(self.kind, GroupKind::Edits(_)) && can_select {
                let indices = &self.files.indices;
                let count = indices.iter().filter(|i| selected.contains(i)).count();
                let mut all = count == indices.len();
                let mixed = count > 0 && !all;
                ui.allocate_ui(egui::vec2(26., height), |ui| {
                    ui.set_width(26.);
                    if ui.add(egui::Checkbox::new(&mut all, "").indeterminate(mixed))
                        .on_hover_text(format!("Select the {} listed edits in this folder. Future changes will still be checked.", indices.len()))
                        .changed() {
                        if all {
                            selected.extend(indices.iter().copied());
                        } else {
                            for i in indices { selected.remove(i); }
                        }
                    }
                });
            }
            let width = (ui.available_width() - 104. - ui.spacing().item_spacing.x).max(0.);
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
            let title = self.files.title();
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &title));
            if response.clicked() {
                self.expanded = !self.expanded;
                ui.ctx().request_repaint();
            }
            if response.hovered() || response.has_focus() {
                ui.painter()
                    .rect_filled(rect, 4., ui.visuals().widgets.hovered.bg_fill);
            }
            let mut icon = response.clone();
            icon.rect = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 10., rect.center().y),
                egui::vec2(16., 16.),
            );
            egui::collapsing_header::paint_default_icon(ui, f32::from(self.expanded), &icon);
            let mut label = rect;
            label.min.x += 26.;
            let text = ui.painter().layout_no_wrap(
                title.clone(),
                egui::TextStyle::Body.resolve(ui.style()),
                MINT,
            );
            if text.size().x > label.width() {
                response.on_hover_text(title);
            }
            let pos = label.left_center() - egui::vec2(0., text.size().y * 0.5);
            ui.painter().with_clip_rect(label).galley(pos, text, MINT);
            let (color, label) = match self.kind {
                GroupKind::Install => (MINT, "To install"),
                GroupKind::Missing => (GOLD, "Missing"),
                GroupKind::Edits(Tab::Allowed) => (MUTED, "Ignored"),
                GroupKind::Edits(_) => (GOLD, "Modified"),
            };
            ui.colored_label(color, label);
        });
    }
}
