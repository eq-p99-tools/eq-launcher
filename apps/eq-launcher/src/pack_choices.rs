//! Installation choices are independent of requests to change Titanium's
//! loose files. Binding a client or reading a receipt never requests a switch.
use super::*;
use crate::pack_change::Activation;
use eq_install::manifest::detect::Detected;
use eq_install::repair::{graphics, maps};

pub(super) struct Client {
    root: PathBuf,
    ma: bool,
    stock: BTreeSet<String>,
    protected: bool,
    requested: Activation,
    touched: BTreeSet<String>,
    detected: Option<Detected>,
}

fn loose_map(path: &str) -> bool {
    path.split_once('/')
        .is_some_and(|(dir, name)| dir.eq_ignore_ascii_case("maps") && !name.contains('/'))
}

impl Catalog {
    pub(super) fn bind_client(&mut self, root: &Path, ma: bool) {
        if self.name != torrents::NAME
            || self
                .client
                .as_ref()
                .is_some_and(|c| c.root == root && c.ma == ma)
        {
            return;
        }
        if let Err(error) = self.load_client(root, ma) {
            self.client = None;
            self.conflict = Some(error.to_string());
        }
    }

    fn load_client(&mut self, root: &Path, ma: bool) -> Result<()> {
        let profile = self.profiles.first().context("No pack list available")?;
        if profile != &self.profile {
            self.switch_profile(profile.clone())?;
        }
        // Both clients download from the primary profile. Identify stock
        // components by their destinations, not publisher names or order.
        let ids: Vec<_> = self
            .options
            .iter()
            .filter(|o| o.kind == Kind::Map)
            .map(|o| o.id.clone())
            .collect();
        let stock: BTreeSet<_> = manifest::resolve(&self.bytes, &self.profile, &ids)?
            .files
            .into_iter()
            .filter(|f| loose_map(&f.path))
            .map(|f| f.component)
            .collect();

        let active = maps::active_pack(root);
        let protected = !matches!(active, Ok(None)) || maps::pending(root).unwrap_or(true);
        let maps = active.ok().flatten();
        let graphics = (!ma)
            .then(|| graphics::active_pack(root).ok().flatten())
            .flatten();
        let overlays = if ma {
            Vec::new()
        } else {
            graphics::active_overlays(root).unwrap_or_default()
        };
        for option in &self.options {
            if option.cursor {
                self.extras.remove(&option.id);
                continue;
            }
            if !option.graphics && option.kind != Kind::Map {
                continue;
            }
            // Leave Content and UI skins alone. Never carry a pending switch
            // between clients or treat MA's installed packs as active.
            self.extras.remove(&option.id);
            let selected = if option.overlay {
                overlays.contains(&option.id)
            } else if option.graphics {
                graphics.as_ref() == Some(&option.id)
            } else {
                maps.as_ref() == Some(&option.id)
            };
            if !ma && selected {
                self.extras.insert(option.id.clone());
            }
        }
        self.client = Some(Client {
            root: root.to_owned(),
            ma,
            stock,
            protected,
            requested: Activation::default(),
            touched: BTreeSet::new(),
            detected: None,
        });
        self.conflict = self.selection().err().map(|e| e.to_string());
        Ok(())
    }

    pub(super) fn mark_choice(&mut self, index: usize) {
        if let Some(client) = &mut self.client {
            let id = &self.options[index].id;
            client.touched.insert(id.clone());
        }
    }

    pub(super) fn explicit(&self, id: &str) -> bool {
        self.client.as_ref().is_some_and(|c| c.touched.contains(id))
    }

    pub(super) fn needs_detection(&self) -> bool {
        self.client.as_ref().is_some_and(|c| c.detected.is_none())
    }

    pub(super) fn recognize(&mut self, mut found: Detected) {
        let Some(client) = &self.client else { return };
        let keep_maps = client.requested.maps.is_some()
            || client.protected
            || !matches!(maps::active_pack(&client.root), Ok(None))
            || maps::pending(&client.root).unwrap_or(true);
        let keep_graphics = client.requested.graphics.is_some()
            || !matches!(graphics::active_pack(&client.root), Ok(None))
            || !matches!(graphics::active_overlays(&client.root), Ok(ids) if ids.is_empty())
            || !matches!(graphics::pending(&client.root), Ok(p) if p.is_empty());
        if client.ma && keep_graphics {
            found.discard_loose_graphics();
        }
        // An explicit choice (including "stock") or a managed switch is
        // authoritative. Inferring an existing pack never requests a switch.
        found.selected.retain(|id| {
            self.options.iter().any(|o| {
                &o.id == id
                    && self.show_choice(o)
                    && !client.touched.contains(id)
                    && !(o.graphics && keep_graphics && !client.ma)
                    && !(o.kind == Kind::Map && !client.ma && keep_maps)
            })
        });
        if !client.ma {
            found.projected.retain(|id, _| found.selected.contains(id));
        }
        self.extras.extend(found.selected.iter().cloned());
        self.client.as_mut().unwrap().detected = Some(found);
        self.conflict = self.selection().err().map(|e| e.to_string());
    }

    pub(super) fn detected(&self) -> Option<&Detected> {
        self.client.as_ref()?.detected.as_ref()
    }

    // Imported Titanium folders can contain only the loose files. Check
    // those files in place. Never offer to repair the missing launcher cache
    // or overwrite an inferred installation with the underlying stock bytes.
    pub(super) fn with_imports(&self, selection: Selection, inspect: bool) -> Selection {
        let Some(client) = &self.client else {
            return selection;
        };
        let Some(found) = &client.detected else {
            return selection;
        };
        found.with_imports(selection, &self.extras, &client.touched, inspect)
    }

    pub(super) fn inspection(&self) -> Result<Selection> {
        Ok(self.with_imports(self.selection()?, true))
    }

    pub(super) fn cursor_controls(&mut self, ui: &mut egui::Ui) -> bool {
        if self.client.is_none() || !self.options.iter().any(|o| o.cursor) {
            return false;
        }
        let mut change = None;
        field(ui, "Cursor", |ui| {
            ui.horizontal_wrapped(|ui| {
                for (i, option) in self.options.iter().enumerate().filter(|(_, o)| o.cursor) {
                    let mut selected = self.extras.contains(&option.id);
                    if ui.checkbox(&mut selected, &option.label).changed() {
                        change = Some((i, selected));
                    }
                }
                ui.colored_label(MUTED, "Apply to all installed UI skins");
            });
        });
        if let Some((index, checked)) = change {
            if self.set_extra(index, checked) {
                ui.ctx().request_discard("Refresh cursor selection");
            }
            return true;
        }
        false
    }

    pub(super) fn activation(&self) -> Activation {
        let mut request = self
            .client
            .as_ref()
            .map(|c| c.requested.clone())
            .unwrap_or_default();
        request.cursor = self
            .options
            .iter()
            .find(|o| o.cursor && self.extras.contains(&o.id))
            .map(|o| o.id.clone());
        request
    }

    pub(super) fn activation_done(&mut self) {
        // A cursor is a one-time copy to the skins reviewed for this install.
        for option in self.options.iter().filter(|o| o.cursor) {
            self.extras.remove(&option.id);
        }
        if let Some(client) = &mut self.client {
            if let Some(maps) = client.requested.maps.take() {
                client.protected = maps.is_some();
            }
            if client.requested.graphics.take().is_some()
                && let Some(found) = &mut client.detected
            {
                // The managed switch supersedes the loose installation we
                // detected earlier. Never reuse its fingerprints for repairs.
                for item in self.options.iter().filter(|o| o.graphics) {
                    found.projected.remove(&item.id);
                    found.selected.remove(&item.id);
                }
            }
            client.requested.overlays.clear();
        }
    }

    pub(super) fn titanium_choices(&self) -> bool {
        self.client.as_ref().is_some_and(|c| !c.ma)
    }

    pub(super) fn show_choice(&self, item: &manifest::Choice) -> bool {
        !self
            .client
            .as_ref()
            .is_some_and(|c| c.stock.contains(&item.id) && (!c.ma || c.protected))
    }

    pub(super) fn request_pack(&mut self, graphics: bool, id: Option<String>) {
        let Some(client) = &mut self.client else {
            return;
        };
        if client.ma {
            return;
        }
        for item in &self.options {
            if (graphics && item.graphics && !item.overlay) || (!graphics && item.kind == Kind::Map)
            {
                if let Some(found) = &mut client.detected {
                    found.projected.remove(&item.id);
                    found.selected.remove(&item.id);
                }
                self.extras.remove(&item.id);
                if Some(&item.id) == id.as_ref()
                    || (!graphics
                        && id.is_none()
                        && !client.protected
                        && client.stock.contains(&item.id))
                {
                    self.extras.insert(item.id.clone());
                }
            }
        }
        if graphics {
            self.request_graphics();
        } else {
            client.requested.maps = Some(id);
        }
    }

    // Only a click requests a switch. Changing the base keeps the selected
    // add-ons, and toggling an add-on keeps the base (including stock).
    pub(super) fn request_graphics(&mut self) {
        let Some(client) = &mut self.client else {
            return;
        };
        if client.ma {
            return;
        }
        let selected = self
            .options
            .iter()
            .filter(|o| o.graphics && self.extras.contains(&o.id));
        // A requested composition needs each selected input's named files
        // even if the initial scan found an unmanaged loose copy.
        client
            .touched
            .extend(selected.clone().map(|o| o.id.clone()));
        client.requested.graphics =
            Some(selected.clone().find(|o| !o.overlay).map(|o| o.id.clone()));
        client.requested.overlays = selected
            .filter(|o| o.overlay)
            .map(|o| o.id.clone())
            .collect();
        client.requested.overlays.sort();
    }

    pub(super) fn protect_maps(&self, selection: &mut Selection) {
        let Some(client) = &self.client else { return };
        if !selection.files.iter().any(|file| loose_map(&file.path)) {
            return;
        }
        // A second launcher may have switched packs after this view opened.
        // An unreadable record is never permission to replace loose maps.
        if client.protected
            || matches!(client.requested.maps, Some(Some(_)))
            || !matches!(maps::active_pack(&client.root), Ok(None))
            || maps::pending(&client.root).unwrap_or(true)
        {
            selection.files.retain(|file| {
                if loose_map(&file.path) {
                    selection.excluded.push(file.path.clone());
                    false
                } else {
                    true
                }
            });
            selection.excluded.sort();
        }
    }
}
