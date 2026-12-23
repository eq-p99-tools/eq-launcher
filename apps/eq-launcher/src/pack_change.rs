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
    pub cursor: Option<String>,
    // None leaves the installation alone. Some(None) restores originals.
    pub maps: Option<Option<String>>,
    pub graphics: Option<Option<String>>,
    // Full set of add-ons to compose when graphics is Some, even on stock.
    pub overlays: Vec<String>,
}

impl Activation {
    pub fn pending(&self) -> bool {
        self.maps.is_some() || self.graphics.is_some() || self.cursor.is_some()
    }

    pub fn restoring(&self) -> bool {
        (self.maps.is_some() || self.graphics.is_some())
            && self.maps.as_ref().is_none_or(Option::is_none)
            && self.graphics.as_ref().is_none_or(Option::is_none)
            && self.overlays.is_empty()
    }

    #[cfg(test)]
    pub fn preview(
        &self,
        root: &Path,
        bundle: Option<&Bundle>,
        downloads: &[eq_install::Entry],
        control: &Control<'_>,
    ) -> Result<Box<Plan>> {
        self.build(root, bundle, downloads, None, control)
    }

    pub fn preview_changes(
        &self,
        root: &Path,
        bundle: Option<&Bundle>,
        plan: &eq_install::repair::torrent::Plan,
        control: &Control<'_>,
    ) -> Result<Box<Plan>> {
        self.build(root, bundle, plan.additions(), Some(plan), control)
    }

    fn build(
        &self,
        root: &Path,
        bundle: Option<&Bundle>,
        downloads: &[eq_install::Entry],
        plan: Option<&eq_install::repair::torrent::Plan>,
        control: &Control<'_>,
    ) -> Result<Box<Plan>> {
        let Some(Bundle::Signed(data)) = bundle else {
            anyhow::bail!("Reopen Files & packs before applying pack changes.");
        };
        ensure!(self.pending(), "Choose a pack first.");
        let cursor = self
            .cursor
            .as_ref()
            .map(|id| -> Result<_> {
                let bytes = data.manifest();
                let profiles = eq_install::manifest::profiles(bytes)?;
                let profile = profiles.first().context("No pack list available")?;
                let file = eq_install::manifest::resolve(bytes, profile, std::slice::from_ref(id))?
                    .files
                    .into_iter()
                    .find(|e| &e.component == id && eq_install::manifest::is_cursor(e))
                    .context("This cursor is no longer available")?;
                let plan = eq_install::cursors::preview(root, &file, downloads)?;
                Ok((file.path, plan))
            })
            .transpose()?;
        let graphics = self
            .graphics
            .as_ref()
            .map(|pack| match plan {
                Some(plan) => graphics::preview_changes_with_overlays(
                    root,
                    data,
                    pack.as_deref(),
                    &self.overlays,
                    plan,
                    control,
                ),
                None => graphics::preview_install_with_overlays(
                    root,
                    data,
                    pack.as_deref(),
                    &self.overlays,
                    downloads,
                    control,
                ),
            })
            .transpose()?;
        let maps = self
            .maps
            .as_ref()
            .map(|pack| match plan {
                Some(plan) => maps::preview_changes(root, data, pack.as_deref(), plan, control),
                None => maps::preview_install(root, data, pack.as_deref(), downloads, control),
            })
            .transpose()?;
        // Both switches write under the same installation. Reserve both
        // costs before either one starts, even if the margins overlap.
        let mut budget: Option<VolumeBudget> = if let Some((_, plan)) = &cursor
            && plan.required_bytes() > 0
        {
            eq_install::space::check(&eq_install::space::Plan {
                additions: vec![eq_install::space::Allocation {
                    directory: root.to_owned(),
                    bytes: plan.required_bytes(),
                    present: 0,
                }],
                ..Default::default()
            })?
            .into_iter()
            .next()
        } else {
            None
        };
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
                    "Free more disk space before applying the pack changes."
                );
            } else {
                budget = Some(volume.clone());
            }
        }
        let labels = eq_install::manifest::component_labels(data.manifest())?;
        let name = |pick: &Option<Option<String>>, original: &str| {
            pick.as_ref().map(|id| match id {
                Some(id) => labels.get(id).unwrap_or(id).clone(),
                None => original.to_string(),
            })
        };
        let mut graphics_name = name(&self.graphics, "Original graphics");
        if let Some(title) = graphics_name.as_mut() {
            for id in &self.overlays {
                title.push_str(" + ");
                title.push_str(labels.get(id).unwrap_or(id));
            }
        }
        Ok(Box::new(Plan {
            cursor,
            map_name: name(&self.maps, "Original maps"),
            graphics_name,
            restoring: self.restoring(),
            maps,
            graphics,
            budget,
        }))
    }
}

#[derive(Debug)]
pub struct Plan {
    cursor: Option<(String, eq_install::cursors::Plan)>,
    maps: Option<maps::Plan>,
    graphics: Option<graphics::Plan>,
    pub budget: Option<VolumeBudget>,
    map_name: Option<String>,
    graphics_name: Option<String>,
    restoring: bool,
}

impl Plan {
    pub fn apply(
        &self,
        root: &Path,
        control: &Control<'_>,
        status: &dyn Fn(crate::job::Phase),
    ) -> Result<usize> {
        let target = root.canonicalize()?;
        ensure!(
            self.graphics.as_ref().is_none_or(|p| p.target() == target)
                && self.maps.as_ref().is_none_or(|p| p.target() == target),
            "Installation changed. Review the packs again."
        );
        // Check both destinations before the first write. Each apply also checks under its lock.
        if self.graphics.is_some()
            && let Some(plan) = &self.maps
        {
            maps::recheck(plan, control)?;
        }
        let mut count = 0;
        if let Some(plan) = &self.graphics {
            status(crate::job::Phase::Installing(
                self.graphics_name.clone().unwrap_or_default(),
            ));
            count += graphics::apply(plan, control)?;
        }
        if let Some(plan) = &self.maps {
            status(crate::job::Phase::Installing(
                self.map_name.clone().unwrap_or_default(),
            ));
            count += maps::apply(plan, control).context(if count > 0 {
                "Graphics were updated. Review the remaining map changes"
            } else {
                "Could not switch maps"
            })?;
        }
        if let Some((path, plan)) = &self.cursor {
            ensure!(
                !control.cancel.load(std::sync::atomic::Ordering::Relaxed),
                "cancelled"
            );
            status(crate::job::Phase::Installing("UI cursor".into()));
            count += plan.apply(&target, &target.join(path))?;
        }
        Ok(count)
    }

    pub fn details(&self, ui: &mut Ui) -> bool {
        let maps = self.maps.as_ref().map_or(&[][..], |p| p.changes());
        let graphics = self.graphics.as_ref().map_or(&[][..], |p| p.changes());
        if let Some((_, plan)) = &self.cursor {
            let paths: Vec<_> = plan.paths().collect();
            if !paths.is_empty() {
                let count = paths.len();
                let skins = if count == 1 { "skin" } else { "skins" };
                let backups = plan.backup_count();
                let mut label = format!("Cursor in {count} UI {skins}");
                if backups > 0 {
                    let noun = if backups == 1 {
                        "original"
                    } else {
                        "originals"
                    };
                    label.push_str(&format!(" · Keep {backups} {noun} as backups"));
                }
                egui::CollapsingHeader::new(file_group(label))
                    .id_salt("cursor changes")
                    .show(ui, |ui| {
                        review_files(ui, "UI cursor", count, |i| paths[i].to_owned())
                    });
                if maps.is_empty() && graphics.is_empty() {
                    ui.colored_label(MUTED, "Close EQ before applying changes.");
                    return true;
                }
            }
            if self.maps.is_none() && self.graphics.is_none() {
                return !paths.is_empty();
            }
        }
        if maps.is_empty() && graphics.is_empty() {
            ui.colored_label(MINT, "Titanium already uses these files.");
            return self.has_changes();
        }
        ui.label(review_title("Titanium files"));
        ui.label(if self.restoring { "Close EQ first. Your saved originals will be copied back." } else {
            "Close EQ first. We'll back up the originals and copy these files into your game folder."
        });
        for (name, changes) in [
            (self.map_name.as_deref().unwrap_or("Maps"), maps),
            (
                self.graphics_name.as_deref().unwrap_or("Graphics"),
                graphics,
            ),
        ] {
            if !changes.is_empty() {
                egui::CollapsingHeader::new(file_group(format!("{name} ({})", changes.len())))
                    .show(ui, |ui| {
                        review_files(ui, name, changes.len(), |i| changes[i].clone());
                    });
            }
        }
        true
    }

    pub fn has_changes(&self) -> bool {
        self.cursor
            .as_ref()
            .is_some_and(|(_, p)| p.paths().next().is_some())
            || self.maps.as_ref().is_some_and(|p| !p.changes().is_empty())
            || self
                .graphics
                .as_ref()
                .is_some_and(|p| !p.changes().is_empty())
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
        assert!(change.preview(Path::new("."), None, &[], &control).is_err());
    }
}
