//! Installation choices are independent of requests to change Titanium's
//! loose files. Binding a client or reading a receipt never requests a switch.
use super::*;
use crate::pack_change::Activation;
use eq_install::manifest::detect::Detected;
use eq_install::repair::{graphics, maps};

// Absence means "detect again", distinct from a deliberate uncheck.
pub(super) type Remembered =
    std::collections::BTreeMap<(PathBuf, bool), std::collections::BTreeMap<String, bool>>;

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

pub(super) fn cursor_swatch(
    ui: &mut Ui,
    label: &str,
    texture: Option<egui::TextureId>,
    selected: &mut bool,
) -> egui::Response {
    // Leave the image at its native size, independent of button text metrics.
    let fallback = texture.is_none().then(|| {
        egui::WidgetText::from(label).into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            (ui.max_rect().width().min(160.) - 20.).max(0.),
            egui::TextStyle::Button,
        )
    });
    let width = fallback
        .as_ref()
        .map_or(44., |g| (g.size().x + 20.).max(44.));
    let (rect, mut response) = ui.allocate_exact_size(egui::vec2(width, 44.), egui::Sense::click());
    if response.clicked() {
        *selected = !*selected;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            ui.is_enabled(),
            *selected,
            label,
        )
    });
    if ui.is_rect_visible(rect) {
        let style = ui.style().interact_selectable(&response, *selected);
        let hover = response.hovered() || response.has_focus();
        let fill = if *selected || hover {
            style.bg_fill
        } else {
            INK
        };
        let stroke = if *selected {
            egui::Stroke::new(if hover { 3. } else { 2. }, MINT)
        } else {
            style.bg_stroke
        };
        let painter = ui.painter();
        painter.rect(rect, 6., fill, stroke, egui::StrokeKind::Inside);
        if let Some(id) = texture {
            painter.image(
                id,
                egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(32.)),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                egui::Color32::WHITE,
            );
        } else if let Some(text) = fallback {
            painter.galley(rect.center() - text.size() / 2., text, style.text_color());
        }
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("{label}\nApplies to all installed UI skins."))
}

impl Catalog {
    /// Keep the current client's own clicks for its next visit or a new list.
    pub(super) fn remember_clicks(&mut self) {
        if let Some(client) = &self.client {
            let clicks = client
                .touched
                .iter()
                .map(|id| (id.clone(), self.extras.contains(id)))
                .collect();
            self.remembered
                .insert((client.root.clone(), client.ma), clicks);
        }
    }

    pub(super) fn bind_client(&mut self, root: &Path, ma: bool) {
        if self.name != torrents::NAME
            || self
                .client
                .as_ref()
                .is_some_and(|c| c.root == root && c.ma == ma)
        {
            return;
        }
        self.remember_clicks();
        if let Some(previous) = &self.client {
            // Carry Content and skins into a new folder, but do not carry
            // inferred selections from a scan of the previous folder.
            if let Some(found) = &previous.detected {
                for item in &self.options {
                    if !item.default
                        && found.selected.contains(&item.id)
                        && !previous.touched.contains(&item.id)
                    {
                        self.extras.remove(&item.id);
                    }
                }
            }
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
        let mut touched = BTreeSet::new();
        if let Some(saved) = self.remembered.get(&(root.to_owned(), ma)) {
            // Restore checkboxes only. A client switch never authorizes activation.
            for item in &self.options {
                // A newer managed receipt supersedes any earlier visual choice.
                if (stock.contains(&item.id) && (!ma || protected))
                    || (!ma
                        && ((item.kind == Kind::Map && protected)
                            || (item.graphics && (graphics.is_some() || !overlays.is_empty()))))
                {
                    continue;
                }
                let checked = if let Some(&chosen) = saved.get(&item.id) {
                    touched.insert(item.id.clone());
                    chosen
                } else if !item.graphics && item.kind != Kind::Map && !item.cursor {
                    // A click in the other client must not overwrite a default
                    // here. Detection can still replace this starting value.
                    item.default
                } else {
                    continue;
                };
                if checked {
                    self.extras.insert(item.id.clone());
                } else {
                    self.extras.remove(&item.id);
                }
            }
        } else if let Some(previous) = &self.client {
            for item in &self.options {
                if !item.graphics
                    && item.kind != Kind::Map
                    && !item.cursor
                    && previous.touched.contains(&item.id)
                {
                    touched.insert(item.id.clone());
                }
            }
        }
        self.client = Some(Client {
            root: root.to_owned(),
            ma,
            stock,
            protected,
            requested: Activation::default(),
            touched,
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

    pub(super) fn section_client(&self) -> manifest::sections::Client<'_> {
        use manifest::sections::Client;
        match &self.client {
            None => Client::Unbound,
            Some(c) if c.ma => Client::Ma {
                stock: &c.stock,
                protected: c.protected,
            },
            Some(c) => Client::Titanium { stock: &c.stock },
        }
    }

    pub(super) fn show_choice(&self, item: &manifest::Choice) -> bool {
        if let Some(layout) = &self.layout {
            return layout
                .sections(&self.options, &self.profile, self.section_client())
                .iter()
                .any(|s| s.entries.iter().any(|&i| self.options[i].id == item.id));
        }
        self.section_client().visible(item)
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
                // A radio click also deselects the other members of the group.
                client.touched.insert(item.id.clone());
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

#[test]
fn cursor_preview_shows_native_image_and_toggles_in_one_click() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let texture = egui::TextureId::User(7);
    let mut selected = false;
    let mut tile = egui::Rect::NOTHING;
    for (click, expected) in [(false, false), (true, true), (true, false)] {
        let mut input = egui::RawInput::default();
        if click {
            let pos = tile.center();
            input.events.push(egui::Event::PointerMoved(pos));
            input
                .events
                .extend([true, false].map(|pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }));
        }
        let mut out = ctx.run_ui(input, |ui| {
            tile = cursor_swatch(ui, "Arrow", Some(texture), &mut selected).rect;
        });
        out.textures_delta.clear();
        assert_eq!(selected, expected);
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Mesh(mesh) if mesh.texture_id == texture
                && mesh.calc_bounds().size() == egui::Vec2::splat(32.))
        }));
    }
}

#[test]
fn cursor_without_preview_has_a_visible_name_and_wraps_to_fit() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let mut out = ctx.run_ui(Default::default(), |ui| {
        ui.set_width(180.);
        ui.horizontal_wrapped(|ui| {
            let first = cursor_swatch(ui, "Arrow", None, &mut false).rect;
            let next = cursor_swatch(ui, &"long name ".repeat(10), None, &mut false).rect;
            assert!(next.top() > first.bottom());
            assert!(next.right() <= first.left() + 180.);
        });
    });
    out.textures_delta.clear();
    assert!(
        out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(text) if text.galley.text() == "Arrow")
        })
    );
}

#[test]
fn ma_shows_stock_only_when_maps_are_unprotected() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut catalog = Catalog::load(
        include_bytes!("../../../fixtures/sections.json").to_vec(),
        torrents::NAME.into(),
    )?;
    catalog.bind_client(root.path(), true);
    for protected in [false, true] {
        catalog.client.as_mut().unwrap().protected = protected;
        let sections = manifest::sections::layout(
            &catalog.options,
            catalog.single_graphics,
            catalog.section_client(),
        );
        let maps = sections
            .iter()
            .find(|s| s.id == manifest::sections::SectionId::Maps)
            .unwrap();
        let ids: Vec<_> = maps
            .entries
            .iter()
            .map(|&i| catalog.options[i].id.as_str())
            .collect();
        assert_eq!(ids.contains(&"classic-stock-maps"), !protected);
        assert!(ids.contains(&"brewalls"));
    }
    Ok(())
}

#[test]
fn pack_choices_round_trip_without_writing_or_requesting_a_switch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut cat = Catalog::load(
        include_bytes!("../../../fixtures/sections.json").to_vec(),
        torrents::NAME.into(),
    )?;
    cat.bind_client(root.path(), false);
    cat.request_pack(true, Some("eq-classic-hd".into()));
    let first = cat.extras.clone();
    cat.bind_client(root.path(), true);
    let i = cat.options.iter().position(|o| o.id == "brewalls").unwrap();
    cat.set_extra(i, true);
    let content = cat.options.iter().position(|o| o.id == "luclin").unwrap();
    cat.set_extra(content, true);
    let second = cat.extras.clone();
    cat.bind_client(root.path(), false);
    assert_eq!(cat.extras, first);
    assert!(!cat.activation().pending());
    cat.bind_client(root.path(), true);
    assert_eq!(cat.extras, second);
    assert!(std::fs::read_dir(root.path())?.next().is_none());
    Ok(())
}

#[test]
fn upgrade_preserves_fresh_detected_and_p99_checkboxes() -> Result<()> {
    let Some(dir) = std::env::var_os("EQ_STAGED_DATA") else {
        return Ok(());
    };
    let root = tempfile::tempdir()?;
    let states = |version: &str| -> Result<Vec<BTreeSet<String>>> {
        let bytes = std::fs::read(Path::new(&dir).join(version).join("manifest.json"))?;
        let mut result = vec![];
        for ids in [&[][..], &["brewalls", "custom-arrow"][..], &["p99-v64"][..]] {
            let mut cat = Catalog::load(bytes.clone(), torrents::NAME.into())?;
            cat.bind_client(root.path(), true);
            let mut found = Detected::default();
            found.selected.extend(ids.iter().map(|s| s.to_string()));
            cat.recognize(found);
            assert!(ids.iter().all(|id| cat.extras.contains(*id)));
            for protected in [false, true] {
                cat.client.as_mut().unwrap().protected = protected;
                let stock = cat
                    .options
                    .iter()
                    .find(|o| o.id == "classic-stock-maps")
                    .unwrap();
                assert_eq!(cat.show_choice(stock), !protected);
            }
            result.push(cat.extras);
        }
        Ok(result)
    };
    assert_eq!(states("v2")?.len(), 3);
    Ok(())
}

#[test]
fn a_new_folder_keeps_content_and_skins() -> Result<()> {
    let first = tempfile::tempdir()?;
    let next = tempfile::tempdir()?;
    let mut cat = Catalog::load(
        include_bytes!("../../../fixtures/sections.json").to_vec(),
        torrents::NAME.into(),
    )?;
    cat.bind_client(first.path(), false);
    for id in ["luclin", "skin-duxaui"] {
        let i = cat.options.iter().position(|o| o.id == id).unwrap();
        cat.set_extra(i, true);
    }
    cat.bind_client(next.path(), false);
    for id in ["luclin", "skin-duxaui"] {
        assert!(cat.extras.contains(id) && cat.explicit(id));
    }
    Ok(())
}
