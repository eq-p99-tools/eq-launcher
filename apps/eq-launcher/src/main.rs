#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod brand;
mod cursor_preview;
mod file_groups;
mod https_packs;
mod install;
mod job;
mod keyboard_focus;
#[cfg(embedded_notices)]
mod notices;
mod pack_change;
mod review;
mod self_update;
mod server_files;
mod session;
mod sharing;
mod signed_inventory;
mod startup;
mod torrents;
mod transfer_limits;
mod utility_setup;
mod versions;
mod view;

#[cfg(test)]
mod graphics_choice_tests;
#[cfg(test)]
mod section_baseline;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use eframe::egui::{self, RichText, Ui};
use eq_install::{Kind, Selection, installation, manifest, titanium};
use job::{Job, Outcome, Request};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::mpsc::TryRecvError,
    time::Duration,
};
use view::*;

const DEFAULT_SIZE: egui::Vec2 = egui::vec2(832., 624.);

fn main() -> eframe::Result {
    if let Some(result) = eq_install::launcher_update::handle_args() {
        if result.is_err() {
            std::process::exit(1);
        }
        return Ok(());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!(
            "eq-launcher {} (git {}, {})",
            env!("CARGO_PKG_VERSION"),
            option_env!("EQ_LAUNCHER_COMMIT").unwrap_or("unknown"),
            env!("LAUNCHER_TARGET")
        );
        return Ok(());
    }
    #[cfg(embedded_notices)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--licenses")) {
        if notices::write_to(&mut std::io::stdout().lock()).is_err() {
            std::process::exit(1);
        }
        return Ok(());
    }
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(concat!("EQ Launcher v", env!("CARGO_PKG_VERSION")))
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../compass.png"))
                    .expect("Bundled compass icon"),
            )
            .with_inner_size(DEFAULT_SIZE)
            .with_min_inner_size(DEFAULT_SIZE),
        ..Default::default()
    };
    eframe::run_native(
        "EQ Launcher",
        opts,
        Box::new(|cc| {
            theme(&cc.egui_ctx);
            let loading = startup::Loading::start();
            let mut launcher = Launcher::startup(installation::settings_path())?;
            launcher.loading = loading;
            launcher.session.checking_ma = true;
            launcher.updates.start(cc.egui_ctx.clone());
            Ok(Box::new(launcher))
        }),
    )
}

const DEMO_NAME: &str = "Demo · synthetic files";

enum SelectionSource {
    Resume,
    Play,
    Installed,
    Health,
}

// The old synthetic pack demo is limited to a disposable empty or sample tree.
fn is_sample_target(root: &Path) -> bool {
    std::fs::read_dir(root).is_ok_and(|mut entries| {
        entries.all(|e| {
            e.is_ok_and(|f| {
                f.file_name()
                    .to_string_lossy()
                    .starts_with(".eq-launcher-repair-")
                    || matches!(
                        f.file_name().to_str(),
                        Some(
                            "core.dat"
                                | "classic.dat"
                                | "luclin.dat"
                                | "shared.dat"
                                | "local.ini"
                                | "maps"
                                | "uifiles"
                                | "graphics"
                                | "demo.dds"
                                | ".eq-launcher-graphics"
                        )
                    )
            })
        })
    })
}

struct Catalog {
    bytes: Vec<u8>,
    name: String,
    profiles: Vec<String>,
    client: Option<pack_choices::Client>,
    profile: String,
    single_graphics: bool,
    installed_profile: Option<titanium::profile::Profile>,
    options: Vec<manifest::Choice>,
    extras: BTreeSet<String>,
    conflict: Option<String>,
}

mod pack_choices;

impl Catalog {
    fn demo() -> Result<Self> {
        Self::load(
            include_bytes!("../../../fixtures/demo.json").to_vec(),
            DEMO_NAME.into(),
        )
    }
    fn profile_options(
        doc: &manifest::Parsed,
        profile: &str,
    ) -> Result<(Vec<manifest::Choice>, BTreeSet<String>)> {
        let mut options = doc.choices(profile)?;
        // Ranked choices come first, with profile order breaking ties.
        options.sort_by_key(|o| (o.order.is_none(), o.order));
        let defaults = options
            .iter()
            .filter(|o| o.default)
            .map(|o| o.id.clone())
            .collect();
        Ok((options, defaults))
    }
    fn load(bytes: Vec<u8>, name: String) -> Result<Self> {
        Ok(Self::load_with_release(bytes, name)?.0)
    }

    fn load_with_release(
        bytes: Vec<u8>,
        name: String,
    ) -> Result<(Self, Option<manifest::P99Release>)> {
        let doc = manifest::Parsed::parse(&bytes)?;
        let profiles = doc.profiles();
        let profile = profiles.first().context("No profiles available")?.clone();
        let (options, extras) = Self::profile_options(&doc, &profile)?;
        let single_graphics = doc.single_graphics(&profile)?;
        let selection = doc.resolve(&profile, &extras.iter().cloned().collect::<Vec<_>>());
        if name == torrents::NAME {
            ensure!(
                selection.as_ref().is_ok_and(|s| s.generation == "titanium"),
                "This pack source does not cover the Titanium installation"
            );
        }
        let catalog = Self {
            client: None,
            bytes,
            name,
            profiles,
            profile,
            single_graphics,
            installed_profile: None,
            options,
            extras,
            conflict: selection.err().map(|e| e.to_string()),
        };
        Ok((catalog, doc.into_p99_release()))
    }

    fn installed(root: &Path) -> Result<Option<Self>> {
        let Some(bytes) = titanium::read_inventory(root)? else {
            return Ok(None);
        };
        let profile = titanium::profile::inspect(&bytes)?;
        let mut catalog = Self::load(bytes, titanium::INVENTORY.into())?;
        catalog.installed_profile = Some(profile);
        Ok(Some(catalog))
    }

    fn unavailable() -> Self {
        Self {
            bytes: Vec::new(),
            name: String::new(),
            profiles: vec![],
            client: None,
            profile: String::new(),
            single_graphics: false,
            installed_profile: None,
            options: vec![],
            extras: BTreeSet::new(),
            conflict: Some("No matching file list is available for this installation.".into()),
        }
    }

    fn selection(&self) -> Result<Selection> {
        let extras: Vec<_> = self.extras.iter().cloned().collect();
        let mut selected = manifest::resolve(&self.bytes, &self.profile, &extras)?;
        if matches!(
            self.installed_profile,
            Some(titanium::profile::Profile::Project1999(_))
        ) {
            eq_install::resources::apply_p99_scope(&mut selected);
        }
        self.protect_maps(&mut selected);
        Ok(selected)
    }

    // Missing original files must be supplied as stock before a switch.
    // A loose replacement from a donor would leave nothing to restore.
    fn repair_selection(&self) -> Result<Selection> {
        if !self.single_graphics {
            return Ok(self.with_imports(self.selection()?, false));
        }
        let extras = self.extras.iter().cloned().collect::<Vec<_>>();
        let mut selection = self.selection()?;
        let originals = manifest::texture_changes(&self.bytes, &self.profile, &extras)?;
        let mut cache = std::collections::BTreeMap::new();
        // The first (native) profile owns downloadable pack files. Titanium
        // switches use those same bytes and must never stage them over stock.
        if self.name == torrents::NAME
            && let Some(id) = self
                .options
                .iter()
                .find(|o| o.graphics && self.extras.contains(&o.id))
                .and_then(|o| o.id.strip_prefix("legacy-"))
        {
            let native = manifest::resolve(&self.bytes, &self.profiles[0], &[id.into()])?;
            for file in native
                .files
                .into_iter()
                .filter(|entry| entry.component == id)
            {
                ensure!(
                    file.kind == Kind::Skin
                        && file.path.starts_with(&format!("graphics/packs/{id}/")),
                    "Expected a separate graphics pack"
                );
                cache.insert(file.path.clone(), file);
            }
            for change in &originals {
                let active = &change.desired;
                if *active != change.original {
                    let path = format!("graphics/packs/{id}/{}", active.path);
                    ensure!(
                        cache
                            .get(&path)
                            .is_some_and(|f| f.size == active.size && f.sha256 == active.sha256),
                        "The graphics pack does not match the selected Titanium files"
                    );
                }
            }
        }
        for change in originals {
            let index = selection
                .files
                .binary_search_by(|f| f.path.cmp(&change.original.path))
                .map_err(|_| anyhow::anyhow!("Missing original texture in selection"))?;
            selection.files[index] = change.original;
        }
        if !cache.is_empty() {
            selection.excluded.retain(|p| !cache.contains_key(p));
            selection.files.extend(cache.into_values());
            selection.files.sort_by(|a, b| a.path.cmp(&b.path));
        }
        Ok(selection)
    }

    fn switch_profile(&mut self, profile: String) -> Result<()> {
        let doc = manifest::Parsed::parse(&self.bytes)?;
        let (options, extras) = Self::profile_options(&doc, &profile)?;
        let single_graphics = doc.single_graphics(&profile)?;
        self.client = None;
        self.profile = profile;
        self.options = options;
        self.single_graphics = single_graphics;
        self.extras = extras;
        Ok(())
    }

    /// Return true when another checkbox also needs to be redrawn.
    fn set_extra(&mut self, index: usize, enabled: bool) -> bool {
        self.mark_choice(index);
        let item = &self.options[index];
        if !enabled {
            self.extras.remove(&item.id);
            return false;
        }
        let mut replaced = false;
        if item.cursor {
            for other in self.options.iter().filter(|o| o.cursor && o.id != item.id) {
                replaced |= self.extras.remove(&other.id);
            }
        }
        if self.single_graphics && item.graphics && !item.overlay {
            for other in &self.options {
                if other.graphics && !other.overlay && other.id != item.id {
                    replaced |= self.extras.remove(&other.id);
                }
            }
        }
        self.extras.insert(item.id.clone());
        replaced
    }

    fn controls(&mut self, ui: &mut Ui) -> Result<bool> {
        let mut changed = false;
        if self.profiles.is_empty() {
            field(ui, "Files", |ui| {
                ui.colored_label(
                    GOLD,
                    "No matching file list is available for this installation.",
                );
            });
            return Ok(false);
        }
        if self.name == DEMO_NAME {
            field(ui, "Demo", |ui| {
                ui.colored_label(GOLD, "Options use sample files only.")
            });
        }
        let mut show_detection_hint = false;
        for (kind, overlay, label) in [
            (Some(Kind::Required), false, "Content"),
            (Some(Kind::Map), false, "Map packs"),
            (Some(Kind::Skin), false, "UI skins"),
            (None, false, "Graphics packs"),
            (None, true, "Texture add-ons"),
        ] {
            let single =
                !overlay && self.titanium_choices() && matches!(kind, None | Some(Kind::Map));
            let mut options = self
                .options
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    if item.cursor || !self.show_choice(item) {
                        return false;
                    }
                    if item.graphics {
                        kind.is_none() && item.overlay == overlay
                    } else {
                        kind.as_ref() == Some(&item.kind)
                    }
                })
                .peekable();
            if !single && options.peek().is_none() {
                continue;
            }
            let normal_height = ui.spacing().interact_size.y;
            ui.spacing_mut().interact_size.y = 22.;
            let mut toggles = Vec::new();
            let mut requested = None;
            field(ui, label, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    if single {
                        let stock = if kind.is_none() {
                            "Original graphics"
                        } else {
                            "Stock maps"
                        };
                        let selected = !options
                            .clone()
                            .any(|(_, item)| self.extras.contains(&item.id));
                        if ui.radio(selected, stock).clicked() {
                            requested = Some(None);
                        }
                    }
                    for (index, item) in options {
                        let mut enabled = self.extras.contains(&item.id);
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
                            show_detection_hint |= found;
                            ui.add(egui::Checkbox::new(&mut enabled, name).indeterminate(detected))
                        };
                        let response = response.on_hover_ui(|ui| {
                            if detected {
                                ui.label("Detected in this folder and included in the scan.");
                            }
                            if item.overlay {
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
                        });
                        if single && response.clicked() {
                            requested = Some(Some(item.id.clone()));
                        } else if response.changed() {
                            toggles.push((index, enabled));
                        }
                    }
                    if kind.is_none() && self.single_graphics && !overlay {
                        ui.colored_label(MUTED, "Choose one or none");
                    }
                })
            });
            ui.spacing_mut().interact_size.y = normal_height;
            if let Some(pack) = requested {
                self.request_pack(kind.is_none(), pack);
                ui.ctx().request_discard("Refresh the active pack");
                changed = true;
            }
            for (index, enabled) in toggles {
                if self.set_extra(index, enabled) {
                    ui.ctx()
                        .request_discard("Refresh the previous graphics pack checkbox");
                }
                if overlay {
                    self.request_graphics();
                }
                changed = true;
            }
        }
        changed |= self.cursor_controls(ui);
        if show_detection_hint {
            field(ui, "", |ui| {
                ui.colored_label(
                    MUTED,
                    "A dash means detected. Both dashes and checkmarks include a pack in the scan.",
                )
            });
        }
        if changed {
            self.conflict = self.selection().err().map(|e| e.to_string());
        }
        if let Some(conflict) = &self.conflict {
            field(ui, "Conflict", |ui| ui.colored_label(GOLD, conflict));
        }
        Ok(changed)
    }
}

fn entry(
    ui: &mut Ui,
    icon: brand::Icon,
    title: &str,
    detail: &str,
    action: &str,
    featured: bool,
) -> bool {
    let mut clicked = false;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height((ui.ctx().content_rect().height() / 3. - 100.).clamp(58., 100.));
            brand::icon(ui, icon);
            ui.add_space(6.);
            let info_width = ui.available_width() - 168. - ui.spacing().item_spacing.x;
            ui.allocate_ui_with_layout(
                egui::vec2(info_width, 60.),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_min_width(info_width);
                    ui.add_space(3.);
                    ui.label(RichText::new(title).size(22.).strong());
                    ui.add(egui::Label::new(RichText::new(detail).color(MUTED)).truncate());
                },
            );
            let mut button = egui::Button::new(action);
            if featured {
                button = egui::Button::new(RichText::new(action).strong().color(INK)).fill(GOLD);
            }
            clicked = ui.add_sized([168., BUTTON_HEIGHT], button).clicked();
        });
    });
    clicked
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Screen {
    Home,
    Play,
    Files,
    Install,
    Results,
    Changes,
}

#[derive(Default)]
struct Navigation {
    screen: Option<Screen>,
    start: f64,
    direction: f32,
}

impl Navigation {
    fn offset(&mut self, page: Screen, time: f64, duration: f32) -> f32 {
        if self.screen != Some(page) {
            self.direction = match self.screen {
                None => 0.,
                Some(old) if old < page => 1.,
                Some(_) => -1.,
            };
            self.start = time;
            self.screen = Some(page);
        }
        if duration <= 0. {
            return 0.;
        }
        let remaining = (1. - ((time - self.start) as f32 / duration)).clamp(0., 1.);
        self.direction * 40. * remaining.powi(3)
    }

    fn body(&mut self, ui: &mut Ui, page: Screen) -> Ui {
        let duration = ui.style().animation_time.min(0.18);
        let x = self.offset(page, ui.input(|i| i.time), duration);
        if x.abs() >= 0.5 {
            ui.ctx().request_repaint();
        }
        let viewport = ui.available_rect_before_wrap();
        // Move layout and hit targets together. Never draw the old page a second time.
        let rect = viewport.translate(egui::vec2(x.round(), 0.));
        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        body.shrink_clip_rect(viewport);
        body
    }
}

struct Launcher {
    navigation: Navigation,
    loading: startup::Loading,
    cursor_previews: cursor_preview::Previews,
    scan_open: bool,
    updates: self_update::Updates,
    preferences: Option<PathBuf>,
    notice: Option<String>,
    files: bool,
    file_limits: Option<transfer_limits::Editor>,
    versions: Option<versions::Check>,
    reveal_results: bool,
    session: session::Session,
    install: Option<install::Wizard>,
    catalog: Catalog,
    // While checking the installation receipt, retain the user's pack choices.
    saved_packs: Option<Catalog>,
    managed_install: bool,
    bundle: Option<torrents::Bundle>,
    p99_release: Option<manifest::P99Release>,
    refresh: Option<signed_inventory::Pending>,
    scan_refresh: Option<Job>,
    scan_ma: Option<bool>,
    inventory_error: Option<String>,
    resources_error: Option<String>,
    sharing: Option<sharing::Sharing>,
    pending_sharing_setup: bool,
    target: Option<PathBuf>,
    include_damaged: bool,
    unfinished: Vec<String>,
    job: Option<Job>,
    closing: bool,
    output: Option<Outcome>,
    confirming: bool,
    review: Option<review::Review>,
    review_return: Option<Box<(Outcome, review::Review)>>,
    error: Option<String>,
    retry_repair: bool,
}

impl Launcher {
    fn new() -> Result<Self> {
        Ok(Self {
            navigation: Navigation::default(),
            loading: Default::default(),
            cursor_previews: Default::default(),
            scan_open: false,
            updates: Default::default(),
            preferences: None,
            notice: None,
            files: false,
            file_limits: None,
            versions: None,
            reveal_results: false,
            session: session::Session::default(),
            install: None,
            catalog: Catalog::demo()?,
            saved_packs: None,
            managed_install: false,
            bundle: None,
            p99_release: None,
            refresh: None,
            scan_refresh: None,
            scan_ma: None,
            inventory_error: None,
            resources_error: None,
            sharing: None,
            pending_sharing_setup: false,
            target: None,
            include_damaged: false,
            unfinished: Vec::new(),
            job: None,
            closing: false,
            output: None,
            confirming: false,
            review: None,
            review_return: None,
            error: None,
            retry_repair: false,
        })
    }

    #[cfg(test)]
    fn enable_torrents(&mut self, bundle: Option<torrents::Bundle>) -> Result<()> {
        if let Some(source) = &bundle {
            self.p99_release = source.p99_release()?;
        }
        if let Some(source) = &bundle
            && (self.catalog.name == DEMO_NAME || self.catalog.profiles.is_empty())
            && self.error.is_none()
        {
            self.catalog = source.inventory()?;
        }
        self.bundle = bundle;
        self.bind_sharing(false);
        Ok(())
    }

    fn bind_sharing(&mut self, setup: bool) {
        // The user can choose an installation before the first catalog arrives.
        self.pending_sharing_setup = setup && self.bundle.is_none();
        self.sharing = match (&self.preferences, self.bundle.clone(), self.session.visible) {
            (Some(file), Some(bundle), true) => Some(sharing::Sharing::open(
                file,
                self.session.root(),
                bundle,
                setup,
            )),
            _ => None,
        };
    }

    fn start(&mut self, request: Request) {
        // Keep the exact scan (including ignored edits and the active tab)
        // through the inventory refresh and review. Never restore it after a write.
        self.review_return =
            if matches!(request, Request::PreviewChanges(_)) && self.has_last_scan() {
                self.output.take().zip(self.review.take()).map(Box::new)
            } else {
                None
            };
        if matches!(request, Request::Scan) {
            // Scan the locally authenticated selection immediately. Reuse an
            // in-flight navigation check rather than queueing behind it.
            if self.checking_packs() {
                self.refresh = None;
                self.scan_refresh = self.job.take();
            } else if self.scan_refresh.is_none() && self.needs_refresh(&request) {
                self.scan_refresh = Some(Job::inventory());
            }
            self.start_checked(request);
            return;
        }
        self.scan_refresh = None;
        if self.needs_refresh(&request) {
            self.refresh_inventory(Some(request));
            return;
        }
        self.start_checked(request);
    }

    fn start_checked(&mut self, request: Request) {
        let after_repair = if matches!(&request, Request::ApplyChanges(p) if p.include_ma)
            && self.managed_offer().is_some()
        {
            self.versions.take()
        } else {
            None
        };
        self.scan_ma = Some(self.session.is_ma());
        self.scan_open = false;
        self.retry_repair = false;
        if self.review_return.is_none() {
            self.versions = None;
        }
        self.unfinished.clear();
        self.files = true;
        self.confirming = false;
        self.output = None;
        self.review = None;
        self.error = None;
        let Some(target) = self.target.clone() else {
            return;
        };
        if matches!(request, Request::Scan)
            && self.catalog.name == torrents::NAME
            && let Some(bundle) = self.bundle.clone()
        {
            let ma = self.session.is_ma();
            self.catalog.bind_client(&target, ma);
            if self.catalog.needs_detection() {
                self.job = Some(Job::detect(
                    bundle,
                    target,
                    self.catalog.profile.clone(),
                    ma,
                ));
                self.reveal_results = true;
                return;
            }
        }
        let selection = if matches!(&request, Request::PreviewChanges(_)) {
            self.catalog.repair_selection()
        } else {
            self.catalog.inspection()
        };
        match selection {
            Ok(selection) => {
                if matches!(
                    &request,
                    Request::ApplyChanges(_) | Request::ApplyGraphics(_)
                ) && (self.session.root() == target
                    || matches!(&request, Request::ApplyChanges(_)))
                    && let Some(sharing) = &mut self.sharing
                {
                    sharing.refresh();
                }
                if after_repair.is_none()
                    && self.preferences.is_some()
                    && matches!(
                        &request,
                        Request::Scan | Request::ApplyChanges(_) | Request::ApplyGraphics(_)
                    )
                {
                    self.versions = Some(versions::Check::start(
                        target.clone(),
                        self.session.manual_client(&target),
                        self.session.downloads,
                    ));
                }
                let mut job = Job::start(
                    request,
                    target,
                    selection,
                    job::PreviewOptions {
                        include_damaged: self.include_damaged,
                        verified: self
                            .review_return
                            .as_ref()
                            .and_then(|scan| scan.1.verified.clone()),
                    },
                    self.bundle.clone(),
                    self.catalog.name == torrents::NAME,
                    self.catalog.activation(),
                );
                job.after_repair = after_repair;
                self.job = Some(job);
                self.reveal_results = true;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    fn managed_offer(&self) -> Option<(&str, &str)> {
        if !self.session.downloads.ma {
            return None;
        }
        self.versions.as_ref()?.managed_offer()
    }

    fn ready_changes(&self) -> Option<&https_packs::Preview> {
        let Outcome::Changes(preview) = self.output.as_ref()? else {
            return None;
        };
        (self.target.is_some()
            && self.bundle.is_some()
            && self.job.is_none()
            && self.error.is_none()
            && if preview.has_changes() {
                !preview.budgets().is_empty()
            } else {
                preview.include_ma && self.managed_offer().is_some() && self.review_return.is_some()
            }
            && preview.space_error().is_none())
        .then_some(preview)
    }

    fn preview_graphics(&mut self) {
        let extras = self.catalog.extras.iter().cloned().collect::<Vec<_>>();
        if self.catalog.name == torrents::NAME
            && matches!(self.bundle, Some(torrents::Bundle::Signed(_)))
        {
            self.start(Request::PreviewGraphics(job::GraphicsChoice::Signed {
                profile: self.catalog.profile.clone(),
                extras,
            }));
            return;
        }
        match manifest::texture_changes(&self.catalog.bytes, &self.catalog.profile, &extras) {
            Ok(files) => self.start(Request::PreviewGraphics(job::GraphicsChoice::Local(files))),
            Err(e) => {
                self.output = None;
                self.confirming = false;
                self.error = Some(format!("{e:#}"));
            }
        }
    }

    fn ready_graphics(&self) -> Option<&eq_install::repair::graphics::Plan> {
        let Outcome::Graphics(plan) = self.output.as_ref()? else {
            return None;
        };
        (self.target.is_some()
            && self.catalog.single_graphics
            && self.job.is_none()
            && self.error.is_none()
            && !plan.changes().is_empty()
            && !plan.budgets().is_empty())
        .then_some(plan)
    }

    fn request_confirmation(&mut self) {
        self.confirming = self.ready_graphics().is_some();
    }

    fn answer_confirmation(&mut self, approved: bool) {
        if !std::mem::take(&mut self.confirming) || !approved {
            return;
        }
        if self.ready_graphics().is_some()
            && let Some(Outcome::Graphics(plan)) = self.output.take()
        {
            self.start(Request::ApplyGraphics(plan));
        }
    }

    fn cancel_preview(&mut self) {
        self.output = None;
        self.review = None;
        if let Some(scan) = self.review_return.take() {
            let (output, review) = *scan;
            self.output = Some(output);
            self.review = Some(review);
            self.scan_open = true;
        }
    }

    fn review_download(&mut self, ui: &mut Ui) {
        let ready = self.ready_changes().is_some();
        if apply_button(ui, "Apply changes", ready) {
            self.apply_reviewed();
        }
    }

    fn apply_reviewed(&mut self) {
        if self.ready_changes().is_none() {
            return;
        }
        if let Some(Outcome::Changes(plan)) = self.output.take() {
            if plan.has_changes() {
                self.start(Request::ApplyChanges(plan));
            } else {
                // No writes to the EQ folder. Keep the exact scan and its allowances.
                self.cancel_preview();
                if let Some(check) = &mut self.versions {
                    check.apply_managed();
                }
            }
        }
    }

    fn poll(&mut self) {
        self.poll_scan_refresh();
        let Some(job) = self.job.as_ref() else { return };
        if self.review_return.is_some() && job.cancelled() && !self.closing {
            // A read-only preview can be cancelled during either the list
            // refresh or planning, even if completion raced with the click.
            if !matches!(job.result.try_recv(), Err(TryRecvError::Empty)) {
                self.job = None;
                self.refresh = None;
                self.cancel_preview();
            }
            return;
        }
        if self.refresh.is_some() {
            self.poll_inventory();
            return;
        }
        match job.result.try_recv() {
            Ok(Ok((Outcome::Detected(found), _, _))) => {
                let cancelled = job.cancelled();
                self.job = None;
                self.reveal_results = false;
                if !self.closing && !cancelled {
                    // Let the user review the inferred selection before checking it.
                    self.catalog.recognize(*found);
                }
                return;
            }
            Ok(Ok((mut result, pending, review))) => {
                if let Outcome::Changes(plan) = &mut result {
                    plan.include_ma = self.managed_offer().is_some();
                }
                if job.repairing
                    && !job.cancelled()
                    && !self.closing
                    && let Some(mut check) =
                        self.job.as_mut().and_then(|job| job.after_repair.take())
                {
                    check.apply_managed();
                    self.versions = Some(check);
                }
                self.review = review;
                self.scan_open = self.review.is_some();
                self.unfinished = pending;
                if matches!(result, Outcome::Switched(..)) {
                    self.catalog.activation_done();
                }
                self.output = Some(match result {
                    Outcome::Scanned(report, 0)
                        if self.catalog.name == titanium::INVENTORY && self.bundle.is_some() =>
                    {
                        Outcome::Installed(report)
                    }
                    other => other,
                });
            }
            failure @ (Ok(Err(_)) | Err(TryRecvError::Disconnected)) => {
                self.review_return = None;
                let reason = if let Ok(Err(error)) = failure {
                    format!("{error:#}")
                } else {
                    "The operation stopped.".into()
                };
                if job.repairing {
                    self.retry_repair = true;
                    let message = match job.phase() {
                        job::Phase::Checking => {
                            "Changes finished, but the final check stopped. Verify files before playing."
                        }
                        job::Phase::Installing(_) => {
                            "Some files may have changed. Review the remaining changes before playing."
                        }
                        _ => "No game files changed. You can return to Play or try again.",
                    };
                    self.error = Some(format!("{message}\n{reason}"));
                } else {
                    self.error = Some(format!(
                        "{reason}\nCheck the folder and review the changes again."
                    ));
                }
            }
            Err(TryRecvError::Empty) => return,
        }
        self.job = None;
        self.reveal_results = true;
    }

    fn enter_pack_selection(&mut self) {
        self.enter_packs(false);
    }

    fn enter_packs(&mut self, just_refreshed: bool) {
        if self.inventory_error.is_some() || self.bundle.is_none() {
            return;
        }
        let Some(root) = &self.target else { return };
        if self.catalog.name == titanium::INVENTORY
            && let Some(bundle) = &self.bundle
        {
            let packs = self
                .saved_packs
                .take()
                .filter(|catalog| catalog.bytes == bundle.manifest());
            match packs.map_or_else(|| bundle.inventory(), Ok) {
                Ok(catalog) => self.catalog = catalog,
                Err(e) => {
                    self.error = Some(format!("{e:#}"));
                    return;
                }
            }
        }
        self.catalog.bind_client(root, self.session.is_ma());
        // A first scan detects only. Validation always needs the user's
        // explicit click after the inferred selection is visible.
        if self.catalog.needs_detection() && self.catalog.conflict.is_none() {
            if just_refreshed {
                self.start_checked(Request::Scan);
            } else {
                self.start(Request::Scan);
            }
        }
    }

    fn use_receipt(&mut self) -> bool {
        let Some(root) = &self.target else {
            return false;
        };
        match Catalog::installed(root) {
            Ok(Some(receipt)) => {
                if self.catalog.name == torrents::NAME {
                    self.saved_packs = Some(std::mem::replace(&mut self.catalog, receipt));
                } else {
                    self.catalog = receipt;
                }
                true
            }
            _ => {
                self.error = Some(
                    "The installation record is unavailable. Verify your selected packs instead."
                        .into(),
                );
                self.output = None;
                self.review = None;
                self.managed_install = false;
                self.scan_open = false;
                self.enter_pack_selection();
                false
            }
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        form_card(ui, |ui| {
            let mut selected = self.target.clone();
            if folder(ui, "Installation", &mut selected)
                && let Some(root) = selected
            {
                // File checks can also target empty folders and partial repairs.
                // Only recognize a game automatically during initial setup.
                if !self.session.visible
                    && (root.join(titanium::INVENTORY).is_file()
                        || root.join("eqgame.exe").is_file())
                {
                    if let Err(e) = self.select_game(&root, SelectionSource::Health) {
                        self.notice = Some(format!("Cannot open installation. {e:#}"));
                    }
                } else {
                    self.set_inventory(&root);
                    self.target = Some(root);
                }
                self.enter_pack_selection();
            }
            if let Some(root) = &self.target {
                self.catalog.bind_client(root, self.session.is_ma());
            }
            ui.separator();
            self.inventory_status(ui);
            if self.catalog.name == torrents::NAME {
                field(ui, "", |ui| {
                    ui.colored_label(
                        MUTED,
                        "Classic is included. Clearing a box leaves installed files in place.",
                    )
                });
            }
            let changed = match self.catalog.controls(ui) {
                Ok(c) => c,
                Err(e) => {
                    self.confirming = false;
                    self.output = None;
                    self.error = Some(format!("Could not load inventory. {e:#}"));
                    return;
                }
            };
            if changed {
                self.include_damaged = false;
                self.confirming = false;
                self.output = None;
                self.review = None;
                self.retry_repair = false;
                self.error = None;
            }
        });
        if self.catalog.detected().is_some_and(|d| d.ambiguous) {
            ui.colored_label(
                GOLD,
                "Multiple packs match the same files. Choose which one to use.",
            );
        }
        let original =
            self.catalog.single_graphics && self.catalog.options.iter().any(|item| item.graphics);
        if original {
            ui.label("Install the pack, then preview the switch. Clear the selection to restore originals.");
        }
        ui.horizontal_wrapped(|ui| {
            let ready = self.target.is_some()
                && self.catalog.conflict.is_none()
                && !self.catalog.profiles.is_empty()
                && (self.job.is_none() || self.checking_packs());
            let full_scan = self.managed_install && self.catalog.name == torrents::NAME;
            let receipt_cached = full_scan && self.has_last_scan() && matches!(self.output, Some(Outcome::Installed(_)));
            if self.has_last_scan() && !receipt_cached {
                if primary(ui, "View last scan", ready) {
                    self.view_last_scan();
                }
                if ui
                    .add_enabled(ready, egui::Button::new("Scan again"))
                    .clicked()
                {
                    self.start(Request::Scan);
                }
            } else if primary(ui, "Verify files", ready) {
                self.start(Request::Scan);
            }
            if full_scan && ui.add_enabled(
                ready,
                egui::Button::new(if receipt_cached { "View full scan" } else { "Verify full install" }),
            ).on_hover_text("Check the files recorded at installation instead of the pack selection above.")
                .clicked() && self.use_receipt()
            {
                if receipt_cached {
                    self.view_last_scan();
                } else {
                    self.start(Request::Scan);
                }
            }
            if original
                && ui
                    .add_enabled(
                        ready && !self.checking_packs(),
                        egui::Button::new("Preview graphics change")
                            .min_size(egui::vec2(172., BUTTON_HEIGHT)),
                    )
                    .clicked()
            {
                self.preview_graphics();
            }
        });
    }

    fn results(&mut self, ui: &mut Ui) {
        if !self.unfinished.is_empty() && self.output.is_some() {
            ui.colored_label(GOLD, "An earlier repair or pack change was interrupted. Preview and apply the remaining changes before playing.");
            egui::CollapsingHeader::new(format!("Unfinished files ({})", self.unfinished.len()))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("pending")
                        .max_height(100.)
                        .show_rows(ui, 22., self.unfinished.len(), |ui, range| {
                            for path in &self.unfinished[range] {
                                ui.label(path);
                            }
                        });
                });
        }
        if let Some(job) = &self.job {
            let (done, total) = job.progress();
            ui.horizontal(|ui| {
                ui.spinner();
                let phase = job.phase();
                // A publisher outage can change the total when a reviewed
                // ZIP is replaced by individual BitTorrent downloads.
                let bytes = total > 0
                    && match phase {
                        job::Phase::Downloading(_) => job.download_bytes.is_some(),
                        job::Phase::Preparing | job::Phase::Verifying => {
                            job.download_bytes == Some(total)
                        }
                        _ => false,
                    };
                let label = if self.closing || job.cancelled() {
                    "Cancelling and cleaning up".into()
                } else {
                    match phase {
                        job::Phase::Preparing if job.repairing && bytes && done == total => {
                            "Download complete · Checking files".into()
                        }
                        job::Phase::Preparing if job.repairing && bytes && done > 0 => {
                            "Downloading repair files".into()
                        }
                        job::Phase::Preparing => job.label.to_string(),
                        job::Phase::Downloading(name) => format!("Downloading {name}"),
                        job::Phase::Verifying => "Download complete · Checking files".into(),
                        job::Phase::Installing(name) => format!("Installing {name}"),
                        job::Phase::Checking if job.download_bytes.is_some() => {
                            "Download complete · Checking installed files".into()
                        }
                        job::Phase::Checking => job.label.to_string(),
                    }
                };
                ui.add(egui::Label::new(RichText::new(label).strong()).truncate());
                if total > 0 && self.review_return.is_none() {
                    let status = if bytes {
                        transfer_amount(done, total)
                    } else {
                        format!("{done} of {total} files")
                    };
                    ui.colored_label(MUTED, status);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        job.cancel();
                    }
                });
            });
            if total > 0 {
                ui.add(
                    egui::ProgressBar::new(done as f32 / total as f32)
                        .desired_height(20.)
                        .show_percentage(),
                );
            }
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        } else if let Some(error) = &self.error {
            if self.retry_repair {
                let (message, reason) = error.split_once('\n').unwrap_or((error, ""));
                ui.colored_label(GOLD, message);
                if self.bundle.is_some()
                    && ui
                        .button("Try again")
                        .on_hover_text("Check the files again and review the remaining changes.")
                        .clicked()
                {
                    self.start(Request::Scan);
                    return;
                }
                ui.collapsing("Details", |ui| ui.label(reason));
            } else {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
            }
        } else {
            match &mut self.output {
                None | Some(Outcome::Inventory(..) | Outcome::Detected(_)) => {}
                Some(
                    Outcome::Scanned(..)
                    | Outcome::ChangesApplied(..)
                    | Outcome::Installed(..)
                    | Outcome::GraphicsApplied(..)
                    | Outcome::Switched(..),
                ) => {}
                Some(Outcome::Graphics(plan)) => {
                    ui.label(review_title("Graphics preview"));
                    if plan.changes().is_empty() {
                        ui.colored_label(MINT, "No graphics changes needed.");
                    } else {
                        ui.label(
                            "No changes yet. Originals and packs will stay available locally.",
                        );
                        texture_list(ui, plan);
                        storage(ui, plan.budgets(), None);
                        let action = "Review graphics change";
                        if review_footer(ui, action, |ui| {
                            primary(ui, action, self.ready_graphics().is_some())
                        }) {
                            self.request_confirmation();
                        }
                    }
                }
                Some(Outcome::Changes(plan)) => {
                    change_summary(ui, plan);
                    let offer = self
                        .versions
                        .as_ref()
                        .and_then(versions::Check::managed_offer)
                        .filter(|_| self.session.downloads.ma);
                    if let Some((from, to)) = offer {
                        ui.separator();
                        ui.checkbox(
                            &mut plan.include_ma,
                            format!("Update MA Client from {from} to {to}"),
                        );
                        ui.colored_label(MUTED, "Close MA Client before updating it.");
                    }
                    if plan.has_changes() || offer.is_some() {
                        self.review_download(ui);
                    }
                }
            }
        }
    }

    // Keep setup out of the normal path once the user has chosen an installation.
    // Loading preferences never launches a program, checks a site or starts a scan.
    fn startup(settings: Result<PathBuf>) -> Result<Self> {
        let mut app = Self::new()?;
        let restored = settings.and_then(|file| {
            app.preferences = Some(file.clone());
            installation::load(&file)
        });
        match restored {
            Ok(Some(root)) => {
                if let Err(e) = app.select_game(&root, SelectionSource::Resume) {
                    app.notice = Some(format!(
                        "Saved folder unavailable: {}. Reconnect it or choose another folder. {e:#}",
                        root.display()
                    ));
                }
            }
            Ok(None) => (),
            Err(e) => app.notice = Some(format!("Cannot read the saved game folder. {e:#}")),
        }
        Ok(app)
    }

    fn set_inventory(&mut self, root: &Path) {
        self.review_return = None;
        self.saved_packs = None;
        self.managed_install = false;
        self.scan_refresh = None;
        self.versions = None;
        self.retry_repair = false;
        self.include_damaged = false;
        self.unfinished.clear();
        self.output = None;
        self.review = None;
        self.error = None;
        self.reveal_results = false;
        self.catalog = match Catalog::installed(root) {
            Ok(Some(catalog)) => {
                self.managed_install = true;
                catalog
            }
            Ok(None) if self.bundle.is_some() => {
                match self.bundle.as_ref().expect("configured").inventory() {
                    Ok(catalog) => catalog,
                    Err(e) => {
                        self.error = Some(format!("Cannot load zones and packs. {e:#}"));
                        Catalog::unavailable()
                    }
                }
            }
            Ok(None) if !self.session.visible && is_sample_target(root) => {
                Catalog::demo().expect("embedded demo validated at startup")
            }
            Ok(None) => Catalog::unavailable(),
            Err(e) => {
                self.error = Some(format!(
                    "Could not load the file list for this installation. {e:#}"
                ));
                Catalog::unavailable()
            }
        };
    }

    fn select_game(&mut self, root: &Path, source: SelectionSource) -> Result<()> {
        eq_install::space::existing_directory(root)
            .context("Choose an existing EQ folder without links")?;
        self.set_inventory(root);
        if self.catalog.name == DEMO_NAME {
            self.catalog = Catalog::unavailable();
        }
        self.target = Some(root.to_owned());
        if matches!(source, SelectionSource::Play) {
            self.session.show(root);
        } else {
            self.session.resume(root);
        }
        self.bind_sharing(!matches!(source, SelectionSource::Resume));
        if let Some(file) = &self.preferences {
            self.session
                .restore_client(file.with_file_name("clients.json"));
        }
        self.session.check_utilities();
        if !matches!(source, SelectionSource::Resume)
            && let Some(file) = &self.preferences
        {
            self.notice = installation::save(file, root)
                .err()
                .map(|e| format!("This folder is open, but could not be remembered. {e:#}"));
        }
        Ok(())
    }

    fn choose_game(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Installation")
            .pick_folder()
            && let Err(e) = self.select_game(&path, SelectionSource::Play)
        {
            self.notice = Some(format!("Cannot open that game folder. {e:#}"));
        }
    }

    fn health(&self) -> String {
        if self.loading.packs_pending() {
            return "Loading file list…".into();
        }
        if self.error.is_some() {
            return "Check file list or scan errors".into();
        }
        if self.catalog.name == DEMO_NAME {
            return "Sample files only".into();
        }
        if self.catalog.profiles.is_empty() {
            return "File list unavailable".into();
        }
        match &self.output {
            Some(
                Outcome::Scanned(report, _)
                | Outcome::ChangesApplied(report, _)
                | Outcome::GraphicsApplied(report, _)
                | Outcome::Switched(report, _)
                | Outcome::Installed(report),
            ) => {
                use eq_install::State;
                let verified = report
                    .findings
                    .iter()
                    .filter(|f| f.state == State::Verified)
                    .count();
                let differences = report
                    .findings
                    .iter()
                    .filter(|f| {
                        !matches!(
                            f.state,
                            State::Verified | State::Excluded | State::Unexpected
                        ) && !self.review.as_ref().is_some_and(|r| r.ignored(f))
                    })
                    .count();
                let unit = if differences == 1 {
                    "difference"
                } else {
                    "differences"
                };
                let scope = if self.catalog.name == torrents::NAME
                    && !matches!(self.output, Some(Outcome::Installed(_)))
                {
                    "Zones & packs only"
                } else {
                    "Last scan"
                };
                format!("{scope}   {verified} verified  ·  {differences} {unit}")
            }
            _ => "Not yet verified".into(),
        }
    }

    fn home(&mut self, ui: &mut Ui) {
        use brand::Icon;
        if entry(
            ui,
            Icon::Play,
            "Use existing folder",
            "Choose the folder where EverQuest is installed.",
            "Choose folder",
            true,
        ) {
            self.choose_game();
        }
        ui.add_space(6.);
        if entry(
            ui,
            Icon::Disc,
            "Install Titanium",
            "Get the game online or use your own discs.",
            "New install",
            false,
        ) {
            self.install = Some(install::Wizard::for_availability(
                self.session.downloads.archive,
                self.p99_release.clone(),
            ));
        }
        ui.add_space(6.);
        if entry(
            ui,
            Icon::Check,
            "Files & packs",
            "Check files, review repairs and select packs.",
            "Manage files",
            false,
        ) {
            self.open_files();
        }
    }

    fn installer_action(&mut self, action: install::Action) {
        let play = matches!(action, install::Action::Play(_));
        match action {
            install::Action::Back => self.install = None,
            install::Action::Installed(path) => {
                if let Err(e) = self.select_game(&path, SelectionSource::Installed) {
                    self.notice = Some(format!(
                        "Installed, but the folder could not be opened. {e:#}"
                    ));
                }
            }
            install::Action::Play(path) | install::Action::Verify(path) => {
                self.install = None;
                if self.target.as_ref() != Some(&path) {
                    self.notice = Some(
                        "The installed folder is unavailable. Choose it again to continue.".into(),
                    );
                    return;
                }
                if play {
                    self.session.show(&path);
                } else {
                    self.files = true;
                    if self.can_verify_game() {
                        self.start(Request::Scan);
                    } else if self.error.is_none() {
                        self.error =
                            Some("No file list is available for this installation.".into());
                    }
                }
            }
            install::Action::Stay => (),
        }
    }

    fn screen(&self) -> Screen {
        if self.install.is_some() {
            Screen::Install
        } else if self.files {
            if (self.review_return.is_some() && self.job.is_some())
                || matches!(self.output, Some(Outcome::Changes(_)))
            {
                Screen::Changes
            } else if self.scan_open
                && self.review.is_some()
                && self.output.is_some()
                && self.job.is_none()
            {
                Screen::Results
            } else {
                Screen::Files
            }
        } else if self.session.visible {
            Screen::Play
        } else {
            Screen::Home
        }
    }

    fn scan_results(&mut self, ui: &mut Ui) {
        let updating = self
            .versions
            .as_ref()
            .is_some_and(versions::Check::updating);
        let (back, again) = ui
            .horizontal(|ui| {
                let back = back_to(ui, "Back to Files & packs", !updating);
                let again = ui
                    .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled(!updating, egui::Button::new("Scan again"))
                            .clicked()
                    })
                    .inner;
                (back, again)
            })
            .inner;
        if back {
            self.open_files();
            self.enter_pack_selection();
            return;
        }
        if again {
            if matches!(self.output, Some(Outcome::Installed(_))) && !self.use_receipt() {
                return;
            }
            self.start(Request::Scan);
            return;
        }
        let (report, notice) = match self.output.as_ref() {
            Some(Outcome::Scanned(report, 0) | Outcome::Installed(report)) => (report, None),
            Some(Outcome::Scanned(report, n)) => {
                let clean = self.unfinished.is_empty()
                    && report.findings.iter().all(|f| {
                        matches!(
                            f.state,
                            eq_install::State::Verified
                                | eq_install::State::Excluded
                                | eq_install::State::Unexpected
                        ) || self.review.as_ref().is_some_and(|r| r.ignored(f))
                    });
                let summary = if clean {
                    "No issues left in this selection"
                } else {
                    "Review the remaining differences"
                };
                (
                    report,
                    Some(format!("{} repaired · {summary}", file_count(*n))),
                )
            }
            Some(Outcome::ChangesApplied(report, n)) => {
                (report, Some(format!("{} updated", file_count(*n))))
            }
            Some(Outcome::Switched(report, n)) => (
                report,
                Some(format!(
                    "Titanium packs updated. {} changed.",
                    file_count(*n)
                )),
            ),
            Some(Outcome::GraphicsApplied(report, n)) => (
                report,
                Some(if *n == 0 {
                    "Finished the interrupted graphics change.".into()
                } else {
                    format!("Updated {}. Originals are backed up.", file_count(*n))
                }),
            ),
            _ => return,
        };
        ui.horizontal(|ui| {
            ui.heading("Scan results");
            if let Some(notice) = notice {
                ui.colored_label(MINT, notice);
            } else if let Some(found) = self.catalog.detected() {
                let labels: Vec<_> = self
                    .catalog
                    .options
                    .iter()
                    .filter(|o| {
                        found.selected.contains(&o.id) && self.catalog.extras.contains(&o.id)
                    })
                    .map(|o| o.label.as_str())
                    .collect();
                if !labels.is_empty() {
                    let count = labels.len();
                    let noun = if count == 1 { "pack" } else { "packs" };
                    ui.colored_label(MUTED, format!("Detected {count} {noun} in this folder"))
                        .on_hover_text(labels.join("\n"));
                }
            }
        });
        if let Some(check) = &mut self.versions {
            check.poll(ui.ctx(), &mut self.session);
        }
        if !self.unfinished.is_empty() {
            ui.colored_label(GOLD,"An earlier repair or pack change was interrupted. Preview the remaining changes before playing.");
        }
        let switching = self.catalog.activation().pending();
        let mut can_repair = self.bundle.is_some() && self.target.is_some();
        if let Some(found) = self.catalog.detected().filter(|d| !d.projected.is_empty()) {
            let mut differences: BTreeSet<_> = report
                .findings
                .iter()
                .filter(|f| {
                    !matches!(
                        f.state,
                        eq_install::State::Verified
                            | eq_install::State::Excluded
                            | eq_install::State::Unexpected
                    ) && !self.review.as_ref().is_some_and(|review| review.ignored(f))
                })
                .map(|f| f.path.as_str())
                .collect();
            for option in &self.catalog.options {
                let Some(files) = found.projected.get(&option.id) else {
                    continue;
                };
                let before = differences.len();
                for file in files {
                    differences.remove(file.path.as_str());
                }
                if differences.len() < before {
                    if self.session.is_ma() {
                        ui.colored_label(MUTED, format!(
                            "Changed or missing {} files are in the game folder. MA packs install separately.",
                            option.label
                        ));
                        continue;
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(MUTED, "To reinstall these files, select");
                        if ui
                            .add_enabled(!updating, egui::Link::new(&option.label))
                            .clicked()
                        {
                            self.scan_open = false;
                        }
                        ui.colored_label(MUTED, "again in Files & packs.");
                    });
                }
            }
            can_repair &= switching || !differences.is_empty();
        }
        let mut preview = false;
        ui.add_enabled_ui(
            !updating
                && !self
                    .versions
                    .as_ref()
                    .is_some_and(versions::Check::updating),
            |ui| {
                card(ui, |ui| {
                    let Some(review) = &mut self.review else {
                        return;
                    };
                    preview = review.draw(
                        ui,
                        report,
                        &mut self.include_damaged,
                        can_repair,
                        switching,
                        self.versions
                            .as_mut()
                            .map(|check| (check, &mut self.session)),
                    );
                });
            },
        );
        if preview && let Some(bundle) = self.bundle.clone() {
            if matches!(self.output, Some(Outcome::Installed(_)))
                && self.catalog.name != titanium::INVENTORY
                && !self.use_receipt()
            {
                return;
            }
            self.start(Request::PreviewChanges(bundle));
        }
    }

    fn page(&mut self, ui: &mut Ui) {
        if self.waiting_for_lists(ui) {
            return;
        }
        if self.screen() == Screen::Changes {
            ui.heading("Review changes");
            if std::mem::take(&mut self.reveal_results) {
                ui.scroll_to_cursor(Some(egui::Align::Min));
            }
            card(ui, |ui| self.results(ui));
            return;
        }
        if self.refresh.is_some() && !self.checking_packs() {
            self.results(ui);
            return;
        }
        if self.inventory_error.is_some() || self.resources_error.is_some() {
            if let Some(message) = &self.inventory_error {
                ui.colored_label(
                    GOLD,
                    "Couldn’t verify the list of zones and packs. Check your connection and system clock, then retry.",
                )
                .on_hover_text(message);
            }
            if let Some(message) = &self.resources_error {
                ui.colored_label(
                    GOLD,
                    "Couldn’t load the list of downloads. Check your connection, then retry.",
                )
                .on_hover_text(message);
            }
            let idle = self.job.is_none()
                && !self.confirming
                && self
                    .install
                    .as_ref()
                    .is_none_or(install::Wizard::can_refresh)
                && self.session.can_refresh_inventory();
            if ui
                .add_enabled(idle, egui::Button::new("Retry file list"))
                .clicked()
            {
                self.refresh_inventory(None);
                return;
            }
        }
        if let Some(message) = &self.notice {
            ui.colored_label(GOLD, message);
        }
        if let Some(wizard) = &mut self.install {
            let action = wizard.draw(ui, self.session.visible);
            self.installer_action(action);
            return;
        }
        if !self.files {
            if !self.session.visible {
                self.home(ui);
                return;
            }
            let health = self.health();
            let action = self.session.draw(
                ui,
                &health,
                self.sharing.as_ref().map(sharing::Sharing::status),
                self.p99_release.as_ref(),
            );
            if self.review.is_some() && self.scan_ma != Some(self.session.is_ma()) {
                self.review = None;
                self.output = None;
                self.versions = None;
            }
            if self.session.take_inventory_change() {
                let root = self.session.root().to_owned();
                self.set_inventory(&root);
                if let Some(sharing) = &mut self.sharing {
                    sharing.refresh();
                }
            }
            match action {
                session::Action::Stay => (),
                session::Action::Seeding => {
                    if let Some(sharing) = &mut self.sharing {
                        sharing.edit();
                    }
                }
                session::Action::Files => {
                    self.open_files();
                    self.enter_pack_selection();
                }
                session::Action::Change => self.choose_game(),
                session::Action::Install => {
                    self.install = Some(install::Wizard::for_availability(
                        self.session.downloads.archive,
                        self.p99_release.clone(),
                    ))
                }
            }
            return;
        }
        let idle = self.job.is_none() && !self.confirming;
        let checking = self.checking_packs();
        let (back, _) = transfer_limits::files_header(
            ui,
            self.session.visible,
            idle || checking,
            &mut self.file_limits,
        );
        if back {
            self.scan_refresh = None;
            // A navigation check never holds the player on this screen.
            // Dropping its job cancels it and discards any late result.
            if checking {
                self.job = None;
                self.refresh = None;
            }
            self.file_limits = None;
            self.files = false;
            // Never carry a pending repair plan across a game session.
            if matches!(self.output, Some(Outcome::Graphics(_))) {
                self.output = None;
                self.review = None;
            }
            if self.session.visible && self.target.as_deref() != Some(self.session.root()) {
                let root = self.session.root().to_owned();
                self.set_inventory(&root);
                self.target = Some(root);
            }
            return;
        }
        ui.horizontal(|ui| {
            ui.heading("Files & packs");
            if checking {
                ui.spinner().on_hover_text("Checking for new packs");
            } else if self.job.is_none()
                && self.error.is_none()
                && let Some(found) = self.catalog.detected()
            {
                let count = found.selected.len();
                let summary = match count {
                    0 => "No packs detected".to_owned(),
                    1 => "Detected 1 pack".to_owned(),
                    n => format!("Detected {n} packs"),
                };
                let hint = if self.has_last_scan() {
                    summary
                } else {
                    format!("{summary}. Review your choices, then select Verify files.")
                };
                ui.colored_label(MUTED, hint);
            }
        });
        if self.job.is_some() && !checking {
            // Keep progress and Cancel above the options even on small windows.
            if std::mem::take(&mut self.reveal_results) {
                ui.scroll_to_cursor(Some(egui::Align::Min));
            }
            card(ui, |ui| self.results(ui));
        }
        ui.add_enabled_ui(idle || checking, |ui| self.settings(ui));
        if !checking && (matches!(self.output, Some(Outcome::Graphics(_))) || self.error.is_some())
        {
            if std::mem::take(&mut self.reveal_results) {
                ui.scroll_to_cursor(Some(egui::Align::Min));
            }
            ui.add_enabled_ui(!self.confirming, |ui| card(ui, |ui| self.results(ui)));
        }
    }

    fn has_last_scan(&self) -> bool {
        self.review.is_some()
            && self.output.is_some()
            && self.error.is_none()
            && self.scan_ma == Some(self.session.is_ma())
    }

    fn view_last_scan(&mut self) {
        if self.checking_packs() {
            self.refresh = None;
            self.scan_refresh = self.job.take();
        }
        self.files = true;
        self.scan_open = true;
    }

    fn can_verify_game(&self) -> bool {
        self.target.as_deref() == Some(self.session.root())
            && !self.catalog.profiles.is_empty()
            && self.catalog.name != DEMO_NAME
            && self.catalog.conflict.is_none()
            && self.error.is_none()
            && self.job.is_none()
            && !self.confirming
    }

    fn launch_available(&self) -> bool {
        !self.closing
            && !self.confirming
            && self.refresh.is_none()
            && self.job.as_ref().is_none_or(|job| job.scanning)
            && !self
                .versions
                .as_ref()
                .is_some_and(versions::Check::updating)
            && (!self.files || self.target.as_deref() == Some(self.session.root()))
    }

    fn draw(&mut self, ui: &mut Ui) {
        self.poll_startup(ui.ctx());
        self.poll();
        self.cursor_previews.poll(ui.ctx(), self.bundle.as_ref());
        if self.scan_refresh.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        let close = ui.ctx().input(|input| input.viewport().close_requested());
        let transfers = self.session.working()
            || self.install.as_ref().is_some_and(install::Wizard::working)
            || self
                .versions
                .as_ref()
                .is_some_and(versions::Check::updating)
            || self.updates.working();
        if close
            && (self.job.is_some()
                || self.sharing.as_ref().is_some_and(sharing::Sharing::running)
                || transfers)
        {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if let Some(job) = &self.job {
                job.cancel();
            }
            if let Some(sharing) = &mut self.sharing {
                sharing.stop();
            }
            self.session.cancel_work();
            if let Some(wizard) = &self.install {
                wizard.cancel();
            }
            if let Some(check) = &self.versions {
                check.cancel();
            }
            self.updates.cancel();
            self.closing = true;
        }
        if let Some(sharing) = &mut self.sharing {
            sharing.tick(ui.ctx(), self.job.is_some() || self.closing || close);
        }
        if self.closing
            && self.job.is_none()
            && !self.sharing.as_ref().is_some_and(sharing::Sharing::running)
            && !transfers
        {
            self.closing = false;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let page = self.screen();
        let home = page == Screen::Home;
        let footer = self.session.visible
            && matches!(
                page,
                Screen::Play | Screen::Files | Screen::Results | Screen::Changes
            );
        let playing = self.session.active();
        if footer && page != Screen::Play {
            self.session.poll_outside_play(ui);
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(INK))
            .show(ui, |ui| {
                let mut content = ui.available_rect_before_wrap();
                if footer {
                    content.max.y -= BUTTON_HEIGHT + 24.;
                }
                let mut body = ui.new_child(egui::UiBuilder::new().max_rect(content));
                body.shrink_clip_rect(content);
                if page != Screen::Play && (playing || !self.session.can_refresh_inventory()) {
                    body.disable();
                }
                self.draw_content(&mut body, page, home);
                if footer {
                    let rect = egui::Rect::from_min_max(
                        content.left_bottom(),
                        ui.max_rect().right_bottom(),
                    );
                    ui.painter().rect_filled(rect, 0., PANEL);
                    ui.painter().hline(
                        rect.x_range(),
                        rect.top(),
                        (1., ui.visuals().window_stroke.color),
                    );
                    let mut bar = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt("launch-bar")
                            .max_rect(rect.shrink2(egui::vec2(24., 12.))),
                    );
                    if !self.launch_available() || page != self.screen() {
                        bar.disable();
                    }
                    self.session.launch_ui(&mut bar);
                }
            });
        if !playing && self.session.active() && self.files {
            // A game can change files. Never reuse a write plan across a launch.
            self.review_return = None;
            if matches!(
                self.output,
                Some(Outcome::Changes(_) | Outcome::Graphics(_))
            ) {
                self.output = None;
                self.review = None;
            }
        }
        if page != self.screen()
            || self.job.is_some() && !self.checking_packs() && self.reveal_results
        {
            ui.ctx().request_repaint();
        }
        if self.confirming {
            let answer = if let Some(plan) = self.ready_graphics() {
                confirm_graphics(ui.ctx(), plan)
            } else {
                Some(false)
            };
            if let Some(approved) = answer {
                self.answer_confirmation(approved);
            }
        } else if let Some(sharing) = &mut self.sharing {
            sharing.dialog(ui.ctx());
        }
    }

    fn draw_content(&mut self, ui: &mut Ui, page: Screen, home: bool) {
        // Measure the actual controls, independent of the banner and
        // outer margins. Expanded details get the compact header.
        let height = ui.available_height();
        let layout_id = ui.id().with(("page height", page));
        let previous = ui.data(|d| d.get_temp::<f32>(layout_id));
        let gap = ui.spacing().item_spacing.y;
        let full_height = ui.ctx().content_rect().height() >= DEFAULT_SIZE.y;
        let layout = |body: f32| {
            // Expanding the file list must not move the review's Back link.
            if page == Screen::Changes {
                return (full_height, 0);
            }
            // Reserve the full collapsed media chooser (including a
            // drive row) so the banner and buttons stay put when the
            // player switches sources at the default window size.
            let body = if page == Screen::Install {
                body.max(500.)
            } else {
                body
            };
            let room = height - body - gap;
            let scenic = room >= brand::SCENIC_HEIGHT + 12.;
            let inset = ((room - brand::height(scenic)) / 2.).clamp(6., 64.) as i8;
            (scenic, inset)
        };
        let (scenic, inset) = layout(previous.unwrap_or(if home { 300. } else { height }));
        brand::banner(ui, scenic && page != Screen::Results);
        let mut body_ui = self.navigation.body(ui, page);
        let ui = &mut body_ui;
        if page == Screen::Results {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(24, 12))
                .show(ui, |ui| {
                    self.scan_results(ui);
                });
            return;
        }
        if page == Screen::Changes {
            let idle = self.job.is_none();
            let back = egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(24, 2))
                .show(ui, |ui| back_to(ui, "Back to scan results", idle))
                .inner;
            if back {
                self.cancel_preview();
                return;
            }
        }
        let body = egui::ScrollArea::vertical()
            .id_salt(page)
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(24, inset))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        self.page(ui);
                        // Keyboard navigation can focus a widget that was
                        // culled below the viewport. Reveal it on focus
                        // changes without fighting manual scrolling.
                        let focus = ui.memory(|m| m.focused());
                        let last = ui.data_mut(|data| {
                            std::mem::replace(
                                data.get_temp_mut_or_default::<Option<egui::Id>>(
                                    layout_id.with("focus"),
                                ),
                                focus,
                            )
                        });
                        if focus != last
                            && let Some(id) = focus
                            && let Some(response) = ui.ctx().read_response(id)
                            && response.layer_id == ui.layer_id()
                            && !ui.clip_rect().contains_rect(response.rect)
                        {
                            ui.scroll_to_rect_animation(
                                response.rect.expand(4.),
                                None,
                                egui::style::ScrollAnimation::none(),
                            );
                        }
                        ui.min_rect().height()
                    })
                    .inner
            })
            .inner;
        ui.data_mut(|d| d.insert_temp(layout_id, body));
        if (scenic, inset) != layout(body) {
            ui.ctx()
                .request_discard("Fit the banner and margins to the current controls");
        }
    }
}

impl eframe::App for Launcher {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.draw(ui);
        eq_install::launcher_update::ready();
        let idle = self.job.is_none()
            && self.install.is_none()
            && self.refresh.is_none()
            && !self.closing
            && !self.confirming
            && !self.files
            && !self.session.active()
            && self.session.can_restart()
            && !ui.ctx().input(|i| i.viewport().close_requested());
        self.updates.draw(ui.ctx(), idle);
        keyboard_focus::paint(ui.ctx());
    }
}
