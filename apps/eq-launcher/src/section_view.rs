//! Draw the ordered profile sections without inferring membership from file names.
use super::*;
use manifest::sections::{ChoiceKind, EntryType, Presentation, Section, SectionId};

impl Catalog {
    pub(super) fn draw_section(
        &mut self,
        ui: &mut Ui,
        section: &Section,
        show_detection_hint: &mut bool,
    ) -> bool {
        let swatches = section.presentation == Presentation::Swatches;
        let single = matches!(section.kind, ChoiceKind::One { .. });
        let normal_height = ui.spacing().interact_size.y;
        if !swatches {
            ui.spacing_mut().interact_size.y = 22.;
        }
        let mut toggles = Vec::new();
        let mut requested = None;
        field(ui, &section.label, |ui| {
            ui.horizontal_wrapped(|ui| {
                if !swatches {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                }
                if let ChoiceKind::One { stock } = &section.kind {
                    let selected = !section
                        .entries
                        .iter()
                        .any(|&i| self.extras.contains(&self.options[i].id));
                    if ui.radio(selected, stock).clicked() {
                        requested = Some(None);
                    }
                }
                for &index in &section.entries {
                    let item = &self.options[index];
                    let mut enabled = self.extras.contains(&item.id);
                    if swatches {
                        let preview = crate::cursor_preview::texture(ui.ctx(), &item.id);
                        let texture = preview.as_ref().map(|image| image.id());
                        if pack_choices::cursor_swatch(ui, &item.label, texture, &mut enabled)
                            .changed()
                        {
                            toggles.clear();
                            toggles.push((index, enabled));
                        }
                        continue;
                    }
                    let name = if self.name == DEMO_NAME {
                        item.label.trim_end_matches(" (demo)")
                    } else {
                        &item.label
                    };
                    // Let the wrapping row allocate a whole checkbox, including
                    // its label. A nested UI can inherit only a few spare pixels.
                    let found = self
                        .detected()
                        .is_some_and(|d| d.selected.contains(&item.id));
                    let detected = enabled && found && !self.explicit(&item.id);
                    let response = if single {
                        ui.radio(enabled, name)
                    } else {
                        // Keep the row in place when the last dash is cleared.
                        *show_detection_hint |= found;
                        ui.add(egui::Checkbox::new(&mut enabled, name).indeterminate(detected))
                    };
                    let response = response.on_hover_ui(|ui| self.choice_hint(ui, item, detected));
                    if single && response.clicked() {
                        requested = Some(Some(item.id.clone()));
                    } else if response.changed() {
                        toggles.push((index, enabled));
                    }
                }

                for label in &section.unavailable {
                    ui.add_enabled(false, egui::Label::new(format!("{label} (unavailable)")));
                }
                if let Some(hint) = &section.hint {
                    ui.colored_label(MUTED, hint);
                }
            })
        });
        ui.spacing_mut().interact_size.y = normal_height;
        let changed = requested.is_some() || !toggles.is_empty();
        if let Some(pack) = requested {
            if self.titanium_choices()
                && matches!(section.id, SectionId::Maps | SectionId::Graphics)
            {
                self.request_pack(section.id == SectionId::Graphics, pack);
            } else {
                // A data-defined radio group only changes its own selections.
                for &index in &section.entries {
                    let selected = pack.as_ref() == Some(&self.options[index].id);
                    self.set_extra(index, selected);
                }
            }
            ui.ctx().request_discard("Refresh the active pack");
        }
        for (index, enabled) in toggles {
            if self.set_extra(index, enabled) {
                ui.ctx().request_discard("Refresh the previous selection");
            }
            if section.id == SectionId::Overlays {
                self.request_graphics();
            }
        }
        changed
    }

    fn choice_hint(&self, ui: &mut Ui, item: &manifest::Choice, detected: bool) {
        if detected {
            ui.label("Detected in this folder and included in the scan.");
        }
        if item.entry_type == EntryType::TextureAddon {
            ui.label(if self.titanium_choices() {
                "Applies to the selected graphics. Uncheck to remove the add-on from the game."
            } else {
                "Install here, then enable the add-on in MA Client."
            });
        }
        ui.label(&item.id);
        if self.name == torrents::NAME
            && let Some(source) = &item.publisher
        {
            ui.hyperlink_to("Publisher page", &source.page);
        }
        if !item.requires.is_empty() {
            ui.label(format!("Requires {}", item.requires.join(", ")));
        }
    }
}
