//! Explicit, client-specific choices. Downloading a pack never grants
//! permission to overwrite files in the installation.
use crate::{torrents::Bundle, view::*};
use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Ui};
use eq_install::{
    Control,
    repair::{graphics, maps},
    space::VolumeBudget,
};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activation {
    // None leaves the installation alone. Some(None) restores originals.
    pub maps: Option<Option<String>>,
    pub graphics: Option<Option<String>>,
}

impl Activation {
    pub fn pending(&self) -> bool {
        self.maps.is_some() || self.graphics.is_some()
    }

    pub fn preview(
        &self,
        root: &Path,
        bundle: Option<&Bundle>,
        control: &Control<'_>,
    ) -> Result<Box<Plan>> {
        let Some(Bundle::Signed(data)) = bundle else {
            anyhow::bail!("Refresh the file list before switching Titanium packs.");
        };
        ensure!(self.pending(), "Choose a Titanium pack first.");
        let graphics = self
            .graphics
            .as_ref()
            .map(|pack| graphics::preview_pack(root, data, pack.as_deref(), control))
            .transpose()?;
        let maps = self
            .maps
            .as_ref()
            .map(|pack| maps::preview(root, data, pack.as_deref(), control))
            .transpose()?;
        // Both switches write under the same installation. Reserve both
        // costs before either one starts, even if the margins overlap.
        let mut budget: Option<VolumeBudget> = None;
        for volume in graphics
            .iter()
            .flat_map(|p| p.budgets())
            .chain(maps.iter().flat_map(|p| p.budgets()))
        {
            if let Some(total) = &mut budget {
                total.required = total
                    .required
                    .checked_add(volume.required)
                    .context("Pack sizes overflow")?;
                total.available = total.available.min(volume.available);
                ensure!(
                    total.required <= total.available,
                    "Free more disk space before switching both packs."
                );
            } else {
                budget = Some(volume.clone());
            }
        }
        Ok(Box::new(Plan {
            maps,
            graphics,
            budget,
        }))
    }
}

#[derive(Debug)]
pub struct Plan {
    maps: Option<maps::Plan>,
    graphics: Option<graphics::Plan>,
    budget: Option<VolumeBudget>,
}

impl Plan {
    pub fn apply(&self, root: &Path, control: &Control<'_>) -> Result<usize> {
        let target = root.canonicalize()?;
        ensure!(
            self.graphics.as_ref().is_none_or(|p| p.target() == target)
                && self.maps.as_ref().is_none_or(|p| p.target() == target),
            "Installation changed. Review the packs again."
        );
        let mut count = 0;
        if let Some(plan) = &self.graphics {
            count += graphics::apply(plan, control)?;
        }
        if let Some(plan) = &self.maps {
            count += maps::apply(plan, control).context(if count > 0 {
                "Graphics were updated. Review the remaining map changes"
            } else {
                "Could not switch maps"
            })?;
        }
        Ok(count)
    }

    pub fn review(&self, ui: &mut Ui) -> Option<bool> {
        let maps = self.maps.as_ref().map_or(&[][..], |p| p.changes());
        let graphics = self.graphics.as_ref().map_or(&[][..], |p| p.changes());
        if maps.is_empty() && graphics.is_empty() {
            ui.colored_label(MINT, "Titanium already uses these files.");
            return None;
        }
        ui.strong("Review Titanium changes");
        ui.label("Close EQ before applying. The launcher saves originals so you can switch back.");
        for (name, changes) in [("Maps", maps), ("Graphics", graphics)] {
            if !changes.is_empty() {
                egui::CollapsingHeader::new(format!("{name} ({})", changes.len())).show(ui, |ui| {
                    review_files(ui, name, changes.len(), |i| changes[i].clone());
                });
            }
        }
        if let Some(budget) = &self.budget {
            storage(ui, std::slice::from_ref(budget), None);
        }
        download_actions(ui, "Apply changes", true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_activation_without_explicit_choice_or_signed_data() {
        let mut change = Activation::default();
        assert!(!change.pending());
        change.maps = Some(None);
        assert!(change.pending());
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let control = Control {
            cancel: &cancel,
            progress: &|_, _| {},
        };
        assert!(change.preview(Path::new("."), None, &control).is_err());
    }
}
