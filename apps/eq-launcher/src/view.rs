use eframe::egui::{self, Color32, RichText, Ui};
use eq_install::{State, repair::graphics};
use std::path::PathBuf;

pub const TITANIUM_CLIENT: &str = "Titanium Client";
pub const MA_CLIENT: &str = "MA Client";
pub const BUTTON_HEIGHT: f32 = 34.;

pub const GOLD: Color32 = Color32::from_rgb(240, 201, 130);
pub const MINT: Color32 = Color32::from_rgb(129, 220, 191);
pub const MUTED: Color32 = Color32::from_rgb(168, 185, 203);
pub const PANEL: Color32 = Color32::from_rgb(26, 36, 49);
const LABEL_PANEL: Color32 = Color32::from_rgb(20, 29, 41);
const PANEL_EDGE: Color32 = Color32::from_rgb(44, 61, 79);
const LABEL_WIDTH: f32 = 136.;
const COLUMN_PADDING: f32 = 12.;
pub const INK: Color32 = Color32::from_rgb(15, 23, 34);

pub fn review_title(text: impl Into<String>) -> RichText {
    RichText::new(text).size(18.).color(GOLD)
}

pub fn pack_label(name: &str, cursor: bool) -> String {
    if cursor {
        format!("Cursor: {name}")
    } else {
        name.to_owned()
    }
}

pub fn file_group(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MINT)
}

pub fn theme(ctx: &egui::Context) {
    use egui::{FontId, Stroke, TextStyle, vec2};
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|s| {
        for (kind, size) in [
            (TextStyle::Body, 16.),
            (TextStyle::Button, 16.),
            (TextStyle::Heading, 24.),
            (TextStyle::Small, 13.),
        ] {
            s.text_styles.insert(kind, FontId::proportional(size));
        }
        s.spacing.item_spacing = vec2(10., 7.);
        s.spacing.icon_spacing = 10.;
        s.spacing.button_padding = vec2(11., 5.);
        s.spacing.interact_size.y = BUTTON_HEIGHT;
        s.spacing.window_margin = egui::Margin::same(16);
        let v = &mut s.visuals;
        let rgb = Color32::from_rgb;
        v.window_fill = PANEL;
        v.panel_fill = INK;
        v.extreme_bg_color = INK;
        v.hyperlink_color = MINT;
        v.weak_text_color = Some(MUTED);
        v.selection.bg_fill = rgb(25, 94, 101);
        v.selection.stroke = Stroke::new(1.5, MINT);
        v.window_stroke = Stroke::new(1., rgb(68, 88, 109));
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke.color = rgb(229, 235, 242);
        w.noninteractive.bg_stroke = Stroke::new(1., rgb(50, 68, 86));
        for (widget, bg, edge) in [
            (&mut w.inactive, rgb(37, 53, 71), rgb(104, 132, 156)),
            (&mut w.hovered, rgb(49, 73, 92), rgb(119, 160, 180)),
            (&mut w.active, rgb(36, 86, 93), MINT),
            (&mut w.open, rgb(33, 72, 82), MINT),
        ] {
            widget.bg_fill = bg;
            widget.weak_bg_fill = bg;
            widget.bg_stroke = Stroke::new(1., edge);
            widget.fg_stroke.color = rgb(239, 244, 249);
            widget.corner_radius = 5.into();
        }
    });
}

pub fn file_count(count: usize) -> String {
    match count {
        1 => "1 file".to_owned(),
        _ => format!("{count} files"),
    }
}

#[test]
fn only_one_file_is_singular() {
    assert_eq!(file_count(0), "0 files");
    assert_eq!(file_count(1), "1 file");
    assert_eq!(file_count(2), "2 files");
}

pub fn transfer_amount(done: usize, total: usize) -> String {
    // Use the total to keep one unit throughout the transfer, even at zero.
    let (scale, unit) = match total {
        0..1024 => return format!("{done} / {total} bytes"),
        1024..1_048_576 => (1024., "KiB"),
        _ => (1_048_576., "MiB"),
    };
    format!(
        "{:.1} / {:.1} {unit}",
        done as f64 / scale,
        total as f64 / scale
    )
}

#[test]
fn small_transfer_totals_stay_visible_when_rounded() {
    assert_eq!(transfer_amount(0, 93), "0 / 93 bytes");
    assert_eq!(transfer_amount(512, 1024), "0.5 / 1.0 KiB");
    assert_eq!(transfer_amount(0, 25_800), "0.0 / 25.2 KiB");
    assert_eq!(transfer_amount(1 << 19, 1 << 20), "0.5 / 1.0 MiB");
}

pub fn capacity(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2} GiB", bytes as f64 / (1_u64 << 30) as f64)
    } else if bytes >= 1 << 20 {
        format!("{:.1} MiB", bytes as f64 / (1_u64 << 20) as f64)
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{bytes} bytes")
    }
}

/// Show the peak across all phases before enabling the install action.
pub fn storage(
    ui: &mut Ui,
    volumes: &[eq_install::space::VolumeBudget],
    error: Option<&str>,
) -> bool {
    use eq_install::space::Stage;
    if let Some(message) = error {
        ui.colored_label(GOLD, message);
        ui.label("Free up space or choose another folder, then preview again.");
        return false;
    }
    for volume in volumes {
        let stage = match volume.stage {
            Stage::Download => "download",
            Stage::ExtractIsos => "disc extraction",
            Stage::StageCabinets => "installer archives",
            Stage::Install => "installation",
        };
        short_path(ui, &volume.directory);
        ui.colored_label(
            MINT,
            format!(
                "{} needed at peak during {stage}   /   {} available",
                capacity(volume.required),
                capacity(volume.available)
            ),
        );
    }
    !volumes.is_empty()
}

pub fn display_path(path: &str) -> String {
    match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_owned(),
    }
}

/// Preserve the destination and as much of the drive/parent as will fit.
fn fit_path(text: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(text) {
        return text.into();
    }
    let chars = text.chars().collect::<Vec<_>>();
    let leaf = text
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .count();
    let (mut low, mut high) = (0, chars.len());
    let candidate = |n: usize| {
        let end = (n * 2 / 3).max(leaf.min(n.saturating_sub(3)));
        chars[..n - end]
            .iter()
            .chain([&'…'])
            .chain(&chars[chars.len() - end..])
            .collect::<String>()
    };
    while low + 1 < high {
        let mid = (high + low) / 2;
        if fits(&candidate(mid)) {
            low = mid
        } else {
            high = mid
        }
    }
    candidate(low)
}

pub fn short_path(ui: &mut Ui, path: &std::path::Path) -> egui::Response {
    let text = display_path(&path.display().to_string());
    let font = egui::TextStyle::Body.resolve(ui.style());
    let width = ui.available_width();
    let visible = fit_path(&text, |s| {
        ui.painter()
            .layout_no_wrap(s.into(), font.clone(), MUTED)
            .size()
            .x
            <= width
    });
    let shortened = text != visible;
    let response = ui.add(
        egui::Label::new(RichText::new(visible).color(MUTED))
            .truncate()
            .show_tooltip_when_elided(false),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, response.enabled(), &text)
    });
    if shortened && ui.memory(|m| m.is_above_modal_layer(ui.layer_id())) {
        response.on_hover_text(text)
    } else {
        response
    }
}

#[test]
fn path_shortening_preserves_drive_and_folder_across_unicode() {
    let text = r"C:\Players\東京\Old installs\EverQuest";
    let fits = |s: &str| s.chars().count() <= 17;
    let label = fit_path(text, fits);
    assert!(fits(&label) && label.starts_with("C:") && label.ends_with("EverQuest"));
    assert_eq!(fit_path("short", fits), "short");
}

fn disk_space(ui: &mut Ui, budgets: &[eq_install::space::VolumeBudget], staging: &std::path::Path) {
    if budgets.is_empty() {
        return;
    }
    ui.scope(|ui| {
        let height = ui.text_style_height(&egui::TextStyle::Body);
        ui.spacing_mut().interact_size.y = height;
        let width = (ui.available_width() * 0.24).clamp(108., 170.);
        let mut row = |title: RichText, needed: RichText, available: RichText| {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), height),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    for value in [available, needed] {
                        ui.allocate_ui_with_layout(egui::vec2(width, height), *ui.layout(), |ui| {
                            ui.set_width(width);
                            ui.label(value);
                        });
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(title).truncate())
                    })
                    .inner
                },
            )
            .inner
        };
        row(
            review_title("Disk space"),
            RichText::new("Needed").color(MUTED),
            RichText::new("Available").color(MUTED),
        );
        for volume in budgets {
            let path = display_path(&volume.directory.display().to_string());
            let drive = path.get(..2).filter(|s| s.ends_with(':'));
            let role = if budgets.len() == 1 {
                "Installation and temporary files"
            } else if staging.starts_with(&volume.directory) {
                "Temporary storage"
            } else {
                "Installation"
            };
            let title = drive.map_or_else(|| role.to_owned(), |d| format!("{role} ({d})"));
            let color = if volume.available >= volume.required {
                MINT
            } else {
                GOLD
            };
            let response = row(
                RichText::new(title),
                RichText::new(capacity(volume.required)).strong(),
                RichText::new(capacity(volume.available)).color(color),
            );
            if drive.is_none() {
                response.on_hover_text(path);
            }
        }
    });
}

#[test]
fn review_aligns_space_by_drive_and_shows_all_eight_cursor_paths() {
    use eq_install::space::{Stage, VolumeBudget};
    let volume = |directory: &str, needed, free| VolumeBudget {
        directory: directory.into(),
        required: needed << 20,
        available: free << 30,
        stage: Stage::Install,
    };
    let volumes = [
        volume("D:/EverQuest", 221u64, 420u64),
        volume("C:/Temp", 241, 1622),
    ];
    let ctx = egui::Context::default();
    theme(&ctx);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            crate::DEFAULT_SIZE,
        )),
        ..Default::default()
    };
    let path = |i| format!("uifiles/long-custom-skin-name-for-width-regression-{i}/arrow.cur");
    let mut out = ctx.run_ui(input, |ui| {
        card(ui, |ui| {
            disk_space(ui, &volumes, std::path::Path::new("C:/Temp/downloads"));
            egui::CollapsingHeader::new("Cursor in 8 UI skins")
                .default_open(true)
                .show(ui, |ui| {
                    review_files(ui, "cursors", 8, path);
                });
            let _ = ui.button("Apply changes");
        });
    });
    out.textures_delta.clear();
    let text = |name: &str| {
        out.shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == name => {
                    let rect = t.visual_bounding_rect();
                    assert!(
                        shape.clip_rect.contains_rect(rect),
                        "{name} clipped at {rect:?} by {:?}",
                        shape.clip_rect
                    );
                    Some(rect)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing {name}"))
    };
    for (label, needed, available) in [
        ("Installation (D:)", "221.0 MiB", "420.00 GiB"),
        ("Temporary storage (C:)", "241.0 MiB", "1622.00 GiB"),
    ] {
        assert!(text(label).right() < text(needed).left());
        assert!(text(needed).right() < text(available).left());
        assert!((text(needed).right() - text("Needed").right()).abs() < 4.);
        assert!((text(available).right() - text("Available").right()).abs() < 4.);
    }
    for i in 0..8 {
        assert!(text(&path(i)).bottom() < text("Apply changes").top());
    }
}

fn download_details(ui: &mut Ui, preview: &crate::https_packs::Preview) {
    let plan = &preview.plan;
    if let Some(message) = preview.space_error() {
        ui.colored_label(GOLD, message);
    }
    disk_space(ui, preview.budgets(), plan.staging_parent());
    ui.separator();
    for (items, method) in [
        (&preview.downloads, "HTTPS"),
        (&preview.torrent_downloads, "BitTorrent"),
    ] {
        for (label, _) in items {
            ui.allocate_ui_with_layout(
                egui::vec2(
                    ui.available_width(),
                    ui.text_style_height(&egui::TextStyle::Body),
                ),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.label(RichText::new(format!("via {method}")).small().color(MUTED));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(label).truncate());
                    });
                },
            );
        }
    }
    if preview.has_fallback() {
        ui.label(
            RichText::new("If HTTPS fails, matching files can use BitTorrent.")
                .small()
                .color(MUTED),
        );
    }
    let modified = plan.replacements();
    if !modified.is_empty() {
        let count = modified.len();
        let noun = if count == 1 { "file" } else { "files" };
        ui.colored_label(
            GOLD,
            format!(
                "Back up and replace {count} existing {noun}  ·  {} to back up",
                capacity(plan.backup_bytes())
            ),
        );
    }
    ui.collapsing(
        file_group(format!("Files to install ({})", plan.additions().len())),
        |ui| {
            let replacing: std::collections::HashSet<_> =
                modified.iter().map(|f| &f.path).collect();
            let files = plan.additions();
            let path = |index: usize| {
                let file = &files[index];
                if replacing.contains(&file.path) {
                    format!("Replace  ·  {}", file.path)
                } else {
                    file.path.clone()
                }
            };
            for group in &preview.file_groups {
                let first = &files[group.indices[0]];
                if group.indices.len() == 1 {
                    ui.add(egui::Label::new(path(group.indices[0])).truncate());
                    continue;
                }
                let count = group.indices.len();
                egui::CollapsingHeader::new(file_group(group.title()))
                    .id_salt(("planned files", &first.component))
                    .show(ui, |ui| {
                        review_files(ui, &first.component, count, |i| path(group.indices[i]));
                    });
            }
        },
    );
}

/// Constrain long lists to their own viewport and lay out only visible rows.
pub fn review_files(ui: &mut Ui, id: &str, count: usize, text: impl Fn(usize) -> String) {
    let height = ui.text_style_height(&egui::TextStyle::Body);
    // Don't let the current page offset determine the list height. Short
    // lists still shrink to fit, even when reopened near the bottom edge.
    ui.set_min_width(ui.available_width());
    let list_height = (ui.ctx().content_rect().height() * 0.45).max(150.);
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, true])
        .scroll_bar_visibility(
            if count as f32 * (height + ui.spacing().item_spacing.y) > list_height {
                egui::scroll_area::ScrollBarVisibility::AlwaysVisible
            } else {
                egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
            },
        )
        .min_scrolled_height(list_height)
        .max_height(list_height)
        .show_rows(ui, height, count, |ui, rows| {
            for index in rows {
                ui.add(egui::Label::new(text(index)).truncate());
            }
        });
}

fn skipped_files(ui: &mut Ui, kept: &[String], unavailable: &[String]) {
    if !kept.is_empty() {
        ui.collapsing(
            file_group(format!("Modified files kept ({})", kept.len())),
            |ui| {
                review_files(ui, "kept", kept.len(), |i| kept[i].clone());
            },
        );
    }
    if !unavailable.is_empty() {
        ui.collapsing(
            RichText::new(format!("Unavailable files ({})", unavailable.len())).color(GOLD),
            |ui| {
                review_files(ui, "unavailable", unavailable.len(), |i| {
                    unavailable[i].clone()
                })
            },
        );
    }
}

impl crate::https_packs::Preview {
    pub fn has_changes(&self) -> bool {
        !self.plan.additions().is_empty() || self.titanium.as_ref().is_some_and(|p| p.has_changes())
    }
}

pub fn change_summary(ui: &mut Ui, preview: &crate::https_packs::Preview) {
    if !preview.plan.additions().is_empty() {
        download_details(ui, preview);
    } else if let Some(plan) = &preview.titanium {
        if let Some(budget) = &plan.budget {
            storage(ui, std::slice::from_ref(budget), preview.space_error());
        }
    } else if preview.unresolved().is_empty() && preview.plan.kept_modified().is_empty() {
        ui.colored_label(MINT, "Your selected files are up to date.");
    }
    if let Some(plan) = &preview.titanium {
        plan.details(ui);
    }
    skipped_files(ui, preview.plan.kept_modified(), preview.unresolved());
}

pub fn apply_button(ui: &mut Ui, action: &str, ready: bool) -> bool {
    review_footer(ui, action, |ui| {
        let approve = ui.add_enabled(
            ready,
            egui::Button::new(RichText::new(action).strong().color(INK))
                .fill(GOLD)
                .min_size(egui::vec2(0., BUTTON_HEIGHT)),
        );
        approve.clicked() && !approve.double_clicked() && !approve.triple_clicked()
    })
}

/// The lists scroll independently. Follow the footer as details open, but
/// let the player scroll back up to edit the form without snapping back.
pub fn review_footer<R>(ui: &mut Ui, action: &str, buttons: impl FnOnce(&mut Ui) -> R) -> R {
    let row = ui.horizontal_wrapped(buttons);
    let rect = row.response.rect;
    let id = ui.id().with(("review footer", action));
    // Measure relative to the card, independent of the outer scroll offset.
    let layout = (
        ui.ctx().content_rect().size(),
        rect.bottom() - ui.min_rect().top(),
    );
    let previous = ui.data_mut(|data| {
        let last = data.get_temp::<(egui::Vec2, f32)>(id);
        data.insert_temp(id, layout);
        last
    });
    let padded = rect.expand2(egui::vec2(0., ui.spacing().window_margin.bottomf()));
    if previous != Some(layout) && padded.bottom() > ui.clip_rect().bottom() {
        ui.scroll_to_rect_animation(padded, None, egui::style::ScrollAnimation::none());
        ui.ctx()
            .request_discard("Keep the review actions visible as details expand");
    }
    row.inner
}

/// Report a committed edit. Writing settings on every pixel of a drag
/// would cause needless disk activity and freeze intermediate values.
pub fn transfer_fields(
    ui: &mut Ui,
    limits: &mut eq_install::transfers::Settings,
    popup: bool,
) -> bool {
    use eq_install::transfers::{
        MAX_CONNECTIONS, MAX_MB_PER_SEC, MAX_UPLOAD_KB_PER_SEC, MIN_UPLOAD_KB_PER_SEC,
    };
    let field = |ui: &mut Ui, name: &str, input: egui::DragValue<'_>, hint: &str| {
        ui.horizontal(|ui| {
            // Menus normally omit button frames, including the text/drag fields.
            ui.visuals_mut().button_frame = true;
            let inactive = &mut ui.visuals_mut().widgets.inactive;
            inactive.weak_bg_fill = INK;
            inactive.bg_fill = INK;
            inactive.bg_stroke = egui::Stroke::new(1., MUTED);
            let width = if popup { 128. } else { 104. };
            let label = if popup {
                let available = ui.available_width() - ui.spacing().item_spacing.x - width;
                ui.allocate_ui_with_layout(
                    egui::vec2(available, BUTTON_HEIGHT),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(available);
                        ui.label(name)
                    },
                )
                .inner
            } else {
                ui.label(name)
            };
            let response = ui
                .add_sized([width, BUTTON_HEIGHT], input.update_while_editing(false))
                .labelled_by(label.id)
                .on_hover_text(hint);
            response.drag_stopped() || response.changed() && !response.dragged()
        })
        .inner
    };
    let speed = |ui: &mut Ui,
                 name: &str,
                 limit: &mut u32,
                 unit: &'static str,
                 range: std::ops::RangeInclusive<u32>,
                 hint: &str| {
        // Put Unlimited immediately beside the lowest supported speed, so
        // one drag step in either direction crosses the upload minimum.
        let minimum = *range.start();
        let offset = minimum - 1;
        let mut step = limit.saturating_sub(offset);
        let input = egui::DragValue::new(&mut step)
            .range(0..=*range.end() - offset)
            .custom_formatter(move |n, _| {
                if n == 0. {
                    "Unlimited".into()
                } else if offset > 0 && n == 1. {
                    "Min".into()
                } else {
                    format!("{} {unit}", n as u32 + offset)
                }
            })
            .custom_parser(move |s| {
                let text = s.trim();
                if text.eq_ignore_ascii_case("unlimited") {
                    return Some(0.);
                }
                if offset > 0 && text.eq_ignore_ascii_case("min") {
                    return Some(1.);
                }
                let n = text.trim_end_matches(unit).trim().parse::<u32>().ok()?;
                Some(if n == 0 {
                    0.
                } else {
                    f64::from(n.max(minimum) - offset)
                })
            });
        let saved = field(ui, name, input, hint);
        *limit = if step == 0 { 0 } else { step + offset };
        saved
    };
    let download = speed(
        ui,
        "Download",
        &mut limits.max_download_mb_per_sec,
        "MB/s",
        1..=MAX_MB_PER_SEC,
        "Download speed in MB/s. Enter 0 for unlimited. Press Enter or finish dragging to save.",
    );
    if !popup {
        return download;
    }
    let upload = speed(
        ui,
        "Upload",
        &mut limits.max_upload_kb_per_sec,
        "kB/s",
        MIN_UPLOAD_KB_PER_SEC..=MAX_UPLOAD_KB_PER_SEC,
        "Upload speed in kB/s across all packs. Changes apply while seeding. Enter 0 for unlimited.",
    );
    let peers = field(
        ui,
        "Max torrent connections",
        egui::DragValue::new(&mut limits.max_torrent_connections).range(1..=MAX_CONNECTIONS),
        "Press Enter or finish dragging to save. Changes apply to new transfers.",
    );
    download || upload || peers
}

pub fn texture_list(ui: &mut Ui, plan: &graphics::Plan) {
    let changes = plan.changes();
    review_files(ui, "graphics files", changes.len(), |i| changes[i].clone());
}

pub fn confirm_graphics(ctx: &egui::Context, plan: &graphics::Plan) -> Option<bool> {
    confirmation(ctx, "Apply graphics change", |ui| {
        ui.heading("Apply these graphics changes?");
        ui.label("Close the game first. The launcher will verify and save the originals before replacing any textures.");
        ui.strong("Installation");
        ui.label(display_path(&plan.target().display().to_string()));
        texture_list(ui, plan);
    })
}

pub fn confirmation(
    ctx: &egui::Context,
    action: &str,
    details: impl FnOnce(&mut Ui),
) -> Option<bool> {
    let id = egui::Id::new(("confirmation", action));
    let opening = ctx.memory(|mem| mem.top_modal_layer().is_none());
    let modal = egui::Modal::new(id).show(ctx, |ui| {
        ui.set_width(430.);
        egui::ScrollArea::vertical()
            .max_height((ctx.content_rect().height() - 108.).max(100.))
            .show(ui, details);
        ui.separator();
        ui.horizontal(|ui| {
            let cancel = ui.button("Cancel");
            if opening {
                cancel.request_focus();
            }
            let add = ui.button(action);
            if cancel.clicked() {
                Some(false)
            } else if add.clicked() && !add.double_clicked() && !add.triple_clicked() {
                Some(true)
            } else {
                None
            }
        })
        .inner
    });
    if modal.should_close() {
        Some(false)
    } else if modal.is_top_modal && !modal.any_popup_open {
        modal.inner
    } else {
        None
    }
}

#[test]
fn unc_volume_keeps_its_network_prefix() {
    assert_eq!(display_path(r"\\?\UNC\host\share\EQ"), r"\\host\share\EQ");
    assert_eq!(display_path(r"\\?\C:\EQ"), r"C:\EQ");
}

fn panel() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .stroke((1., PANEL_EDGE))
        .corner_radius(9)
        .inner_margin(16)
}

pub fn card(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    panel().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        contents(ui);
    });
}

/// Paint behind the labels once the actual height of all wrapped rows is known.
pub fn form_card(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    let frame = panel();
    frame.show(ui, |ui| {
        let backdrop = ui.painter().add(egui::Shape::Noop);
        ui.set_min_width(ui.available_width());
        contents(ui);
        let content = ui.min_rect();
        let mut labels = frame.widget_rect(content).shrink(frame.stroke.width);
        labels.max.x = content.left() + LABEL_WIDTH + COLUMN_PADDING;
        let radius = egui::CornerRadius {
            nw: 8,
            sw: 8,
            ne: 0,
            se: 0,
        };
        ui.painter().set(
            backdrop,
            egui::Shape::Vec(vec![
                egui::Shape::rect_filled(labels, radius, LABEL_PANEL),
                egui::Shape::line_segment(
                    [labels.right_top(), labels.right_bottom()],
                    (1., PANEL_EDGE),
                ),
            ]),
        );
    });
}

// Reserve icon space in the link so the symbol and label form one target.
fn header_control(
    ui: &mut Ui,
    label: &str,
    menu: bool,
    enabled: bool,
) -> (egui::Response, egui::Stroke) {
    let (leading, trailing, color, kind) = if menu {
        (0., 19., GOLD, egui::WidgetType::Button)
    } else {
        (
            21.,
            0.,
            ui.visuals().hyperlink_color,
            egui::WidgetType::Link,
        )
    };
    let link = ui.add_enabled(enabled, |ui: &mut Ui| {
        let font = egui::TextStyle::Body.resolve(ui.style());
        let text = ui.painter().layout_no_wrap(label.to_owned(), font, color);
        let size = text.size() + egui::vec2(leading + trailing, 0.);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(kind, ui.is_enabled(), label));
        let start = rect.left_top() + egui::vec2(leading, 0.);
        if menu && (response.hovered() || response.has_focus()) {
            ui.painter().rect_filled(rect.expand(4.), 5., PANEL_EDGE);
        } else if response.hovered() || response.has_focus() {
            ui.painter().hline(
                start.x..=start.x + text.size().x,
                rect.bottom(),
                (1., color),
            );
        }
        ui.painter().galley(start, text, color);
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    });
    let stroke = egui::Stroke::new(
        1.5,
        if enabled {
            color
        } else {
            color.gamma_multiply(0.5)
        },
    );
    (link, stroke)
}

pub fn menu_trigger(ui: &mut Ui, label: &str, enabled: bool) -> egui::Response {
    let (link, stroke) = header_control(ui, label, true, enabled);
    let center = link.rect.right_center() - egui::vec2(6., 0.);
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            center + egui::vec2(-5., -2.),
            center + egui::vec2(5., -2.),
            center + egui::vec2(0., 3.5),
        ],
        stroke.color,
        egui::Stroke::NONE,
    ));
    link
}

pub fn more_menu(ui: &mut Ui, enabled: bool, contents: impl FnOnce(&mut Ui)) {
    let link = menu_trigger(ui, "More", enabled);
    if enabled {
        egui::Popup::menu(&link)
            .align(egui::RectAlign::BOTTOM_END)
            .gap(5.)
            .show(contents);
    }
}

pub fn back_link(ui: &mut Ui, to_play: bool, enabled: bool) -> bool {
    let label = if to_play {
        "Back to Play"
    } else {
        "Back to launcher"
    };
    back_to(ui, label, enabled)
}

pub fn back_to(ui: &mut Ui, label: &str, enabled: bool) -> bool {
    let (link, stroke) = header_control(ui, label, false, enabled);
    let tip = link.rect.left_center() + egui::vec2(1., 0.);
    ui.painter()
        .line_segment([tip, tip + egui::vec2(13., 0.)], stroke);
    ui.painter().add(egui::Shape::line(
        vec![tip + egui::vec2(5., -5.), tip, tip + egui::vec2(5., 5.)],
        stroke,
    ));
    // Let egui dismiss the topmost menu or dialog before navigating the page.
    // Consume a fresh press only, so holding Escape never skips a screen.
    link.clicked()
        || (link.enabled()
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.memory(|m| m.top_modal_layer().is_none())
            && ui.input_mut(|input| {
                input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::Key {
                            key: egui::Key::Escape,
                            pressed: true,
                            repeat: false,
                            ..
                        }
                    )
                }) && input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
            }))
}

pub fn primary(ui: &mut Ui, label: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(label).strong().color(INK))
            .fill(GOLD)
            .corner_radius(6)
            .min_size(egui::vec2(132., BUTTON_HEIGHT)),
    )
    .clicked()
}

pub fn choice(ui: &mut Ui, selected: bool, label: impl Into<egui::WidgetText>) -> egui::Response {
    let text: egui::WidgetText = label.into();
    let mut button = egui::Button::new(text).selected(selected).frame(true);
    if selected {
        button = button.stroke((1., MINT));
    }
    ui.add(button)
}

/// Start every value at the same offset, including wrapped option rows.
pub fn field<R>(ui: &mut Ui, label: &str, contents: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal_top(|ui| {
        let spacing = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = COLUMN_PADDING * 2.;
        ui.allocate_ui_with_layout(
            egui::vec2(LABEL_WIDTH, ui.spacing().interact_size.y),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                ui.set_min_width(LABEL_WIDTH);
                if !label.is_empty() {
                    ui.strong(label);
                }
            },
        );
        ui.spacing_mut().item_spacing.x = spacing;
        ui.vertical(contents).inner
    })
    .inner
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_FOLDERS: std::cell::RefCell<std::collections::VecDeque<PathBuf>> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

fn pick_folder(_label: &str) -> Option<PathBuf> {
    #[cfg(test)]
    {
        TEST_FOLDERS.with(|q| q.borrow_mut().pop_front())
    }
    #[cfg(not(test))]
    {
        rfd::FileDialog::new().set_title(_label).pick_folder()
    }
}

pub fn folder(ui: &mut Ui, label: &str, path: &mut Option<PathBuf>) -> bool {
    let mut changed = false;
    field(ui, label, |ui| {
        ui.horizontal(|ui| {
            let space = (ui.available_width() - 100. - ui.spacing().item_spacing.x).max(80.);
            ui.allocate_ui_with_layout(
                egui::vec2(space, BUTTON_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(space);
                    if let Some(path) = path.as_deref() {
                        short_path(ui, path);
                    } else {
                        ui.colored_label(MUTED, "Choose a folder");
                    }
                },
            );
            if ui
                .add_sized([100., BUTTON_HEIGHT], egui::Button::new("Browse"))
                .clicked()
                && let Some(p) = pick_folder(label)
            {
                *path = Some(p);
                changed = true;
            }
        })
    });
    changed
}

#[test]
fn primary_and_secondary_buttons_share_vertical_bounds() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let mut secondary = egui::Rect::NOTHING;
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.horizontal(|ui| {
            secondary = ui.button("Not now").rect;
            primary(ui, "Save choice", true);
        });
    });
    out.textures_delta.clear();
    let primary = out
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == GOLD => Some(r.rect),
            _ => None,
        })
        .expect("primary button");
    assert_eq!(secondary.height(), BUTTON_HEIGHT);
    assert_eq!(primary.y_range(), secondary.y_range());
}

#[test]
fn split_panel_keeps_labels_and_values_aligned_across_row_heights() {
    let ctx = egui::Context::default();
    theme(&ctx);
    for width in [545., 640.] {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(width);
            form_card(ui, |ui| {
                field(ui, "Installation health", |ui| {
                    ui.label("Verified");
                    ui.label("Details");
                });
                field(ui, "Media", |ui| ui.label("Archive"));
            });
        });
        out.textures_delta.clear();
        let text = |name: &str| {
            out.shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == name => {
                        Some(t.visual_bounding_rect())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing {name}"))
        };
        let long = text("Installation health");
        let short = text("Media");
        assert!((long.right() - short.right()).abs() < 2.);
        assert!(long.height() < 24.);
        assert!((text("Verified").left() - text("Archive").left()).abs() < 2.);
        let panel = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Vec(v) => v.iter().find_map(|item| match item {
                    egui::Shape::Rect(r) if r.fill == LABEL_PANEL => Some(r.rect),
                    _ => None,
                }),
                _ => None,
            })
            .expect("label background");
        assert!(panel.contains_rect(long) && panel.contains_rect(short));
        assert!(panel.right() < text("Details").left());
    }
}

pub fn state(s: State) -> (&'static str, Color32) {
    match s {
        State::Verified => ("Verified", MINT),
        State::Missing => ("Missing", GOLD),
        State::SizeMismatch | State::HashMismatch => ("Modified", GOLD),
        State::Unreadable => ("Unreadable", Color32::LIGHT_RED),
        State::Customized => ("Modified", GOLD),
        State::Unexpected => ("Unlisted", MUTED),
        State::Excluded => ("Excluded", MUTED),
    }
}
