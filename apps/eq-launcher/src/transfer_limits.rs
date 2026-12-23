//! One editor for setup, Play and Files & packs. Reload on each opening so
//! changes made on another screen are reflected without polling the disk.
use crate::view::{GOLD, MUTED, field, transfer_fields};
use anyhow::Result;
use eframe::egui::{self, Ui};
use eq_install::transfers::{self, Settings};
use std::path::PathBuf;

#[cfg(test)]
mod pointer_tests;

pub(crate) struct Editor {
    path: Result<PathBuf>,
    pub values: Settings,
    saved: Option<Settings>,
    error: Option<String>,
}

impl Editor {
    pub fn load(path: Result<PathBuf>) -> Self {
        let stored = path
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e:#}"))
            .and_then(|p| transfers::load(p));
        let (saved, error) = match stored {
            Ok(value) => (Some(value), None),
            Err(e) => (None, Some(format!("Cannot read transfer limits. {e:#}"))),
        };
        Self {
            path,
            values: saved.unwrap_or_default(),
            saved,
            error,
        }
    }

    pub fn ready(&self) -> bool {
        self.saved == Some(self.values) && self.error.is_none()
    }

    fn save(&mut self) -> bool {
        match self
            .path
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e:#}"))
            .and_then(|path| transfers::save(path, self.values))
        {
            Ok(()) => {
                self.saved = Some(self.values);
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(format!("Could not save transfer limits. {e:#}"));
                false
            }
        }
    }

    fn draw(&mut self, ui: &mut Ui, show_connections: bool) -> bool {
        let mut commit = ui
            .horizontal_wrapped(|ui| transfer_fields(ui, &mut self.values, show_connections))
            .inner;
        if let Some(error) = &self.error {
            ui.colored_label(GOLD, error);
            commit |= ui.button("Retry save").clicked();
        }
        commit && !self.ready() && self.save()
    }

    pub fn inline(&mut self, ui: &mut Ui) {
        field(ui, "Transfer limits", |ui| self.draw(ui, false));
    }

    fn popup(&mut self, ui: &mut Ui) -> bool {
        ui.set_width(448.);
        ui.spacing_mut().interact_size.y = crate::view::BUTTON_HEIGHT;
        let saved = self.draw(ui, true);
        ui.colored_label(MUTED, "Press Enter or finish dragging to save. Changes apply to new transfers. Enter 0 for unlimited speed.");
        saved
    }
}

impl Default for Editor {
    fn default() -> Self {
        Self::load(eq_install::transfer_settings_path())
    }
}

pub(crate) fn play_menu(ui: &mut Ui, previous: Option<Editor>) -> Option<Editor> {
    use egui::containers::menu::{MenuConfig, SubMenuButton};
    SubMenuButton::new("Transfer limits")
        .config(MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside))
        .ui(ui, |ui| {
            let mut current = previous.unwrap_or_default();
            current.popup(ui);
            current
        })
        .1
        .map(|shown| shown.inner)
}

pub(crate) fn files_header(
    ui: &mut Ui,
    play: bool,
    idle: bool,
    editor: &mut Option<Editor>,
) -> (bool, bool) {
    ui.allocate_ui_with_layout(
        egui::vec2(
            ui.available_width(),
            ui.text_style_height(&egui::TextStyle::Body),
        ),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let back = crate::view::back_link(ui, play, idle);
            let saved = ui
                .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    files_link(ui, idle, editor)
                })
                .inner;
            (back, saved)
        },
    )
    .inner
}

fn files_link(ui: &mut Ui, idle: bool, editor: &mut Option<Editor>) -> bool {
    let link = crate::view::menu_trigger(ui, "Transfer limits", idle);
    let previous = editor.take();
    idle && egui::Popup::menu(&link)
        .align(egui::RectAlign::BOTTOM_END)
        .gap(5.)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let mut current = previous.unwrap_or_default();
            let saved = current.popup(ui);
            *editor = Some(current);
            saved
        })
        .is_some_and(|response| response.inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_explains_connection_limit_and_saving_without_a_save_button() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("limits.json");
        let mut editor = Editor::load(Ok(path.clone()));
        let ctx = egui::Context::default();
        crate::view::theme(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!editor.popup(ui));
        });
        out.textures_delta.clear();
        for label in [
            "Max torrent connections",
            "Press Enter",
            "new transfers",
            "0 for unlimited",
        ] {
            assert!(
                out.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text().contains(label))
                }),
                "Missing {label}"
            );
        }
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn unreadable_limits_cannot_be_replaced_by_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("limits.json");
        std::fs::write(&path, "bad settings")?;
        let mut editor = Editor::load(Ok(path.clone()));
        assert!(!editor.ready() && editor.error.is_some());
        editor.values.max_torrent_connections = 20;
        assert!(!editor.save());
        assert!(!editor.ready() && editor.error.is_some());
        assert_eq!(std::fs::read_to_string(path)?, "bad settings");
        Ok(())
    }
}
