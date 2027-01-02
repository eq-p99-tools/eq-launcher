use super::*;
use eq_install::State;
use std::fs;

#[test]
fn page_slides_follow_navigation_and_respect_disabled_animation() {
    let mut nav = Navigation::default();
    assert_eq!(nav.offset(Screen::Home, 0., 0.16), 0.);
    for (from, to) in [
        (Screen::Home, Screen::Play),
        (Screen::Play, Screen::Install),
        (Screen::Play, Screen::Files),
        (Screen::Files, Screen::Results),
        (Screen::Results, Screen::Changes),
    ] {
        nav.offset(from, 1., 0.16);
        let start = nav.offset(to, 2., 0.16);
        assert!(start > 0.);
        assert!((0.0..start).contains(&nav.offset(to, 2.08, 0.16)));
        assert_eq!(nav.offset(to, 2.3, 0.16), 0.);
        assert!(nav.offset(from, 3., 0.16) < 0.);
        assert_eq!(nav.offset(to, 4., 0.), 0.);
    }
}

// Proxy discovery rejects multiple recorders. On Windows, a short-lived
// eqgame.exe recorder can also exit between process snapshots, leaving the
// idle check unable to distinguish its folder from a graphics test's folder.
pub(super) fn session_process_guard() -> std::sync::MutexGuard<'static, ()> {
    static PROCESSES: std::sync::Mutex<()> = std::sync::Mutex::new(());
    PROCESSES.lock().unwrap_or_else(|e| e.into_inner())
}

fn managed_folder(root: &Path) -> Result<()> {
    fs::create_dir(root)?;
    fs::write(root.join("eqgame.exe"), b"fixture only")?;
    let doc = serde_json::json!({
        "schema":2,"revision":"titanium-cds-1","generation":"titanium",
        "profiles":[{"id":"titanium","server":"eqemu","executable":"original","components":["titanium"]}],
        "components":[{"id":"titanium","type":"content"}],
        "files":[
            {"path":"eqgame.exe","component":"titanium","size":12,
             "sha256":eq_install::hash_file(&root.join("eqgame.exe"), &eq_install::Control {
                cancel: &false.into(), progress: &|_, _| {}
             })?},
            {"path":"test.dat","component":"titanium","size":1,"sha256":"0".repeat(64)}]
    });
    fs::write(root.join(titanium::INVENTORY), serde_json::to_vec(&doc)?)?;
    Ok(())
}

#[test]
fn launch_bar_stays_in_place_on_play_files_and_results() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("Game");
    managed_folder(&root)?;
    let mut app = Launcher::new()?;
    let ctx = egui::Context::default();
    theme(&ctx);
    let frame = |app: &mut Launcher| {
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
                ..Default::default()
            },
            |ui| app.draw(ui),
        );
        out.textures_delta.clear();
        let center = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Launch EQ" => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        });
        if center.is_some() {
            assert_button_visible(&out, DEFAULT_SIZE, "Launch EQ");
        }
        center
    };
    assert_eq!(frame(&mut app), None);
    app.select_game(&root, SelectionSource::Resume)?;
    let pos = frame(&mut app).unwrap();
    assert!(pos.y > DEFAULT_SIZE.y - 45.);
    app.files = true;
    assert_eq!(frame(&mut app), Some(pos));
    app.start(Request::Scan);
    assert!(app.launch_available());
    finish(&mut app);
    assert_eq!(app.screen(), Screen::Results);
    assert_eq!(frame(&mut app), Some(pos));
    app.target = Some(tmp.path().join("Different game"));
    assert!(!app.launch_available());
    app.install = Some(install::Wizard::default());
    assert_eq!(frame(&mut app), None);
    Ok(())
}

#[test]
fn restore_play_on_restart_and_keep_it_when_another_setup_is_cancelled() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let file = temp.path().join("prefs/installation.json");
    let root = temp.path().join("First game");
    managed_folder(&root)?;
    let mut first = Launcher::startup(Ok(file.clone()))?;
    assert!(!first.session.visible && !file.exists());
    first.select_game(&root, SelectionSource::Play)?;
    let saved = fs::read(&file)?;
    let mut next = Launcher::startup(Ok(file.clone()))?;
    assert!(next.session.visible && !next.files && next.install.is_none());
    assert_eq!(next.session.root(), root);
    assert_eq!(next.target.as_ref(), Some(&root));
    assert_eq!(next.catalog.name, titanium::INVENTORY);
    assert_eq!(next.health(), "Not yet verified");
    render(&mut next);
    assert!(next.job.is_none() && !next.session.active() && next.review.is_none());
    next.install = Some(install::Wizard::default());
    next.installer_action(install::Action::Back);
    assert!(next.session.visible && next.install.is_none());
    assert_eq!(fs::read(&file)?, saved);
    fs::rename(&root, temp.path().join("moved"))?;
    let missing = Launcher::startup(Ok(file.clone()))?;
    assert!(!missing.session.visible && missing.notice.is_some() && missing.target.is_none());
    assert_eq!(fs::read(file)?, saved);
    assert!(!root.exists());
    Ok(())
}

#[test]
fn finishing_setup_remembers_the_folder_before_any_follow_up_click() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let file = temp.path().join("installation.json");
    let first = temp.path().join("one");
    let second = temp.path().join("two");
    managed_folder(&first)?;
    managed_folder(&second)?;
    let mut app = Launcher::startup(Ok(file.clone()))?;
    app.select_game(&first, SelectionSource::Play)?;
    app.install = Some(install::Wizard::default());
    app.installer_action(install::Action::Installed(second.clone()));
    assert!(app.install.is_some() && app.job.is_none());
    let resumed = Launcher::startup(Ok(file.clone()))?;
    assert_eq!(resumed.session.root(), second);
    app.installer_action(install::Action::Verify(second));
    assert!(app.files && app.install.is_none());
    finish(&mut app);
    assert!(app.health().ends_with("1 difference"));
    fs::write(first.join(titanium::INVENTORY), b"malformed")?;
    app.select_game(&first, SelectionSource::Play)?;
    assert!(app.error.is_some() && app.output.is_none() && app.review.is_none());
    assert!(app.catalog.profiles.is_empty() && !app.can_verify_game());
    assert_eq!(installation::load(&file)?, Some(first));
    Ok(())
}

#[test]
fn preference_error_does_not_block_play_or_replace_invalid_settings() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let file = temp.path().join("installation.json");
    fs::write(&file, "bad preferences")?;
    let mut app = Launcher::startup(Ok(file.clone()))?;
    assert!(app.notice.is_some() && !app.session.visible);
    app.select_game(temp.path(), SelectionSource::Play)?;
    assert!(app.notice.is_some() && app.session.visible);
    assert_eq!(fs::read_to_string(file)?, "bad preferences");
    Ok(())
}

#[test]
fn play_health_shows_pack_scope_only_after_verification() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("game");
    managed_folder(&root)?;
    let mut app = Launcher::new()?;
    app.select_game(&root, SelectionSource::Resume)?;
    app.catalog.name = torrents::NAME.into();
    assert_eq!(app.health(), "Not yet verified");
    app.start(Request::Scan);
    assert!(matches!(finish(&mut app), Outcome::Scanned(_, 0)));
    assert_eq!(
        app.health(),
        "Zones & packs only   1 verified  ·  1 difference"
    );
    Ok(())
}

#[test]
fn play_visits_pack_selection_before_reopening_the_same_report() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("game");
    managed_folder(&root)?;
    let mut app = Launcher::new()?;
    app.select_game(&root, SelectionSource::Resume)?;
    app.start(Request::Scan);
    finish(&mut app);
    let first = app.health();
    app.open_files();
    app.files = false;
    assert!(app.has_last_scan());
    // Reopening must not hash files again. A fresh scan will notice the edit.
    fs::write(root.join("eqgame.exe"), b"changed")?;
    let ctx = egui::Context::default();
    theme(&ctx);
    ctx.all_styles_mut(|s| s.animation_time = 0.);
    let click = |app: &mut Launcher, label: &str| {
        let frame = |app: &mut Launcher, events| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
                    events,
                    ..Default::default()
                },
                |ui| app.draw(ui),
            );
            out.textures_delta.clear();
            out
        };
        frame(app, vec![]);
        let out = frame(app, vec![]);
        let pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing {label}"));
        let mut events = vec![egui::Event::PointerMoved(pos)];
        events.extend([true, false].map(|pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }));
        frame(app, events);
    };
    click(&mut app, "Files & packs");
    assert_eq!(app.screen(), Screen::Files);
    assert!(app.job.is_none() && app.has_last_scan());
    click(&mut app, "View last scan");
    assert_eq!(app.screen(), Screen::Results);
    assert!(app.job.is_none() && app.scan_refresh.is_none());
    assert_eq!(app.health(), first);
    click(&mut app, "Scan again");
    assert!(app.job.is_some());
    finish(&mut app);
    assert_ne!(app.health(), first);
    let second = tmp.path().join("other");
    managed_folder(&second)?;
    app.select_game(&second, SelectionSource::Resume)?;
    assert!(!app.has_last_scan());
    Ok(())
}

#[test]
fn full_scan_review_returns_to_receipt_then_preserves_pack_choices() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("game");
    managed_folder(&root)?;
    let mut app = Launcher::new()?;
    app.enable_torrents(Some(repair_bundle()))?;
    app.select_game(&root, SelectionSource::Resume)?;
    app.open_files();
    app.enter_pack_selection();
    finish_detection(&mut app);
    app.catalog.extras.insert("luclin".into());
    let choices = app.catalog.extras.clone();
    assert!(app.managed_install && app.use_receipt());
    app.start(Request::Scan);
    assert!(matches!(finish(&mut app), Outcome::Installed(_)));
    let health = app.health();
    app.start(Request::PreviewChanges(repair_bundle()));
    assert!(app.review_return.is_some());
    assert!(matches!(finish(&mut app), Outcome::Changes(_)));
    app.cancel_preview();
    assert_eq!(app.screen(), Screen::Results);
    assert_eq!(app.health(), health);
    app.open_files();
    app.enter_pack_selection();
    assert_eq!(app.screen(), Screen::Files);
    assert!(app.has_last_scan() && app.job.is_none());
    assert_eq!(app.catalog.extras, choices);
    Ok(())
}

#[test]
fn verify_and_detection_never_wait_on_the_navigation_check() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut app = Launcher::new()?;
    app.enable_torrents(Some(torrents::Bundle::test_only()))?;
    app.select_game(tmp.path(), SelectionSource::Resume)?;
    app.files = true;
    let (pending, hold) = Job::pending_pack_check();
    app.job = Some(pending);
    app.refresh = Some(signed_inventory::Pending::Files);
    app.start(Request::Scan);
    assert!(app.job.as_ref().unwrap().scanning);
    assert!(app.scan_refresh.is_some() && app.refresh.is_none());
    finish_detection(&mut app);
    app.start(Request::Scan);
    finish(&mut app);
    assert_eq!(app.screen(), Screen::Results);
    assert!(app.scan_refresh.is_some());
    drop(hold);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.scan_refresh.is_some() {
        app.poll();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.inventory_error.is_some() && !app.has_last_scan());
    Ok(())
}

#[test]
fn play_always_opens_files_before_validation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    for managed in [true, false] {
        let root = temp.path().join(if managed { "managed" } else { "other" });
        if managed {
            managed_folder(&root)?;
        } else {
            fs::create_dir(&root)?;
        }
        let mut app = Launcher::new()?;
        app.select_game(&root, SelectionSource::Resume)?;
        let ctx = egui::Context::default();
        theme(&ctx);
        let frame = |app: &mut Launcher, events| {
            let input = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw(ui));
            output.textures_delta.clear();
            output
        };
        let label = "Files & packs";
        let out = frame(&mut app, vec![]);
        assert!(app.job.is_none() && !app.files);
        let pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("expected health action");
        let mut events = vec![egui::Event::PointerMoved(pos)];
        events.extend([true, false].map(|pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }));
        frame(&mut app, events);
        assert!(app.files && !app.confirming);
        assert_eq!(app.screen(), Screen::Files);
        assert!(app.job.is_none() && app.output.is_none());
        assert!(!root.join("test.dat").exists());
    }
    Ok(())
}

#[test]
fn foreign_generations_cannot_become_a_titanium_pack_source() -> Result<()> {
    let mut doc: serde_json::Value =
        serde_json::from_slice(include_bytes!("../../../fixtures/demo.json"))?;
    for (generation, server) in [("rof2", "eqemu"), ("takp", "quarm")] {
        doc["generation"] = generation.into();
        for profile in doc["profiles"].as_array_mut().unwrap() {
            profile["server"] = server.into();
        }
        let bytes = serde_json::to_vec(&doc)?;
        // Inventory inspection remains possible without enabling desktop repair.
        assert!(manifest::resolve(&bytes, "classic", &[]).is_ok());
        assert!(Catalog::load(bytes, torrents::NAME.into()).is_err());
    }
    Ok(())
}

#[test]
fn inventory_follows_the_target_and_resets_replacement_consent() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let managed = temp.path().join("managed");
    managed_folder(&managed)?;
    let mut app = Launcher::new()?;
    app.include_damaged = true;
    app.set_inventory(&managed);
    assert!(!app.include_damaged);
    assert_eq!(app.catalog.selection()?.files[1].path, "test.dat");
    let other = temp.path().join("unmanaged");
    fs::create_dir(&other)?;
    fs::write(other.join("eqgame.exe"), b"fixture")?;
    app.set_inventory(&other);
    assert!(app.catalog.selection().is_err() && app.catalog.conflict.is_some());
    Ok(())
}

#[test]
fn more_link_and_chevron_open_the_same_play_menu() -> Result<()> {
    let root = tempfile::tempdir()?;
    for chevron in [false, true] {
        let mut app = Launcher::new()?;
        app.select_game(root.path(), SelectionSource::Resume)?;
        let ctx = egui::Context::default();
        theme(&ctx);
        let mut frame = |click: Option<egui::Pos2>| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
                ..Default::default()
            };
            if let Some(pos) = click {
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
            let mut out = ctx.run_ui(input, |ui| app.draw(ui));
            out.textures_delta.clear();
            out
        };
        let label = |out: &egui::FullOutput, name: &str| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == name => {
                        Some(t.visual_bounding_rect())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("Missing {name}"))
        };
        let play = frame(None);
        let more = label(&play, "More");
        assert!(more.left() > DEFAULT_SIZE.x - 90.);
        let pos = if chevron {
            more.right_center() + egui::vec2(12., 0.)
        } else {
            more.center()
        };
        frame(Some(pos));
        let menu = frame(None);
        assert!(!menu.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == "Refresh download list")
        }));
        assert!(label(&menu, "Switch game folder").top() > more.bottom());
        assert_eq!(menu.shapes.iter().filter(|shape| {
            matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == "Files & packs")
        }).count(), 1);
    }
    Ok(())
}

#[test]
fn verify_pauses_for_detected_pack_edits_before_scanning() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(root.path().join("luclin.dat"), "luclin.dat")?;
    fs::write(root.path().join("shared.dat"), "shared.dat")?;
    let mut app = Launcher::new()?;
    app.enable_torrents(Some(torrents::Bundle::test_only()))?;
    app.select_game(root.path(), SelectionSource::Resume)?;
    app.open_files();
    app.enter_pack_selection();
    finish_detection(&mut app);
    assert!(app.catalog.detected().unwrap().selected.contains("luclin"));
    assert!(app.catalog.extras.contains("luclin"));
    let index = app
        .catalog
        .options
        .iter()
        .position(|o| o.id == "luclin")
        .unwrap();
    app.catalog.set_extra(index, false);
    app.start(Request::Scan);
    assert!(matches!(finish(&mut app), Outcome::Scanned(..)));
    assert_eq!(app.screen(), Screen::Results);
    assert!(!app.catalog.extras.contains("luclin"));
    assert!(
        !app.catalog
            .inspection()?
            .files
            .iter()
            .any(|f| f.path == "luclin.dat")
    );
    Ok(())
}

#[test]
fn automatic_pack_check_preserves_a_valid_scan_and_other_downloads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut app = Launcher::new()?;
    app.enable_torrents(Some(torrents::Bundle::test_only()))?;
    app.target = Some(root.path().to_owned());
    app.catalog.set_extra(0, true);
    app.include_damaged = true;
    app.session.downloads.ma = true;
    app.session.downloads.proxy = true;
    let downloads = app.session.downloads;
    let choices = app.catalog.extras.clone();
    app.start(Request::Scan);
    finish_detection(&mut app);
    app.start(Request::Scan);
    finish(&mut app);
    assert_eq!(app.screen(), Screen::Results);
    app.open_files();
    assert_eq!(app.screen(), Screen::Files);
    app.finish_inventory(
        signed_inventory::Pending::Files,
        Ok(torrents::Bundle::test_only()),
        None,
        None,
    );
    assert!(app.review.is_some() && app.output.is_some());
    assert!(app.include_damaged);
    assert_eq!(app.catalog.extras, choices);
    assert_eq!(app.session.downloads, downloads);
    app.finish_inventory(
        signed_inventory::Pending::Files,
        Err(anyhow::anyhow!("No verified copy")),
        None,
        None,
    );
    assert!(app.review.is_none() && app.output.is_none());
    assert!(app.inventory_error.is_some() && app.bundle.is_none());
    assert_eq!(app.session.downloads, downloads);
    Ok(())
}

#[test]
fn back_link_above_title_returns_to_the_calling_page() -> Result<()> {
    let root = tempfile::tempdir()?;
    for install in [false, true] {
        for play in [false, true] {
            let mut app = Launcher::new()?;
            if play {
                app.select_game(root.path(), SelectionSource::Resume)?;
            }
            app.files = !install;
            app.install = install.then(install::Wizard::default);
            let _hold_check = if !install && play {
                let (job, hold) = Job::pending_pack_check();
                app.refresh = Some(signed_inventory::Pending::Files);
                app.job = Some(job);
                Some(hold)
            } else {
                None
            };
            let ctx = egui::Context::default();
            theme(&ctx);
            let mut frame = |events| {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        events,
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            DEFAULT_SIZE,
                        )),
                        ..Default::default()
                    },
                    |ui| app.draw(ui),
                );
                out.textures_delta.clear();
                out
            };
            let out = frame(vec![]);
            let rect = |name: &str| {
                out.shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == name => {
                            Some(t.visual_bounding_rect())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("Missing {name}"))
            };
            let link = rect(if play {
                "Back to Play"
            } else {
                "Back to launcher"
            });
            let title = rect(if install {
                "New Titanium installation"
            } else {
                "Files & packs"
            });
            assert!(link.bottom() <= title.top() && link.left() < title.left() + 25.);
            let pos = if install {
                link.center()
            } else {
                egui::pos2(title.left() + 7., link.center().y)
            };
            let mut events = vec![egui::Event::PointerMoved(pos)];
            events.extend([true, false].map(|pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }));
            frame(events);
            assert!(!app.files && app.install.is_none());
            assert!(app.refresh.is_none() && app.job.is_none() && app.inventory_error.is_none());
            assert_eq!(app.session.visible, play);
        }
    }
    Ok(())
}

#[test]
fn compact_home_and_setup_keep_actions_visible() -> Result<()> {
    let ctx = egui::Context::default();
    theme(&ctx);
    let frame = |app: &mut Launcher, size: egui::Vec2| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.draw(ui));
        output.textures_delta.clear();
        output
    };
    let visible = |out: &egui::FullOutput, label: &str| {
        out.shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    let rect = text.visual_bounding_rect();
                    assert!(
                        s.clip_rect.contains_rect(rect),
                        "{label} clipped at {rect:?}"
                    );
                    Some(rect.center().x)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing {label}"))
    };
    let mut app = Launcher::new()?;
    let larger = egui::vec2(1024., 768.);
    for size in [DEFAULT_SIZE, larger] {
        let out = frame(&mut app, size);
        let play = visible(&out, "Choose folder");
        for label in ["New install", "Manage files"] {
            assert!((visible(&out, label) - play).abs() < 2.);
        }
    }
    app.files = true;
    let out = frame(&mut app, DEFAULT_SIZE);
    visible(&out, "Back to launcher");
    visible(&out, "Verify files");
    visible(&out, "Highres 4X HD");
    assert_single_installation(&out);
    app.enable_torrents(Some(repair_bundle()))?;
    let out = frame(&mut app, DEFAULT_SIZE);
    visible(&out, "Verify files");
    assert_single_installation(&out);
    app.files = false;
    app.install = Some(install::Wizard::default());
    for size in [DEFAULT_SIZE, larger] {
        let out = frame(&mut app, size);
        visible(&out, "Back to launcher");
        visible(&out, "Review installation");
    }
    Ok(())
}

pub(super) fn assert_button_visible(out: &egui::FullOutput, size: egui::Vec2, label: &str) {
    // A caption can still fit when the lower edge of its button is clipped.
    let mut shapes = out.shapes.iter().rev();
    let center = shapes
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("Missing {label} at {size:?}"));
    let (rect, clip) = shapes
        .find_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.rect.contains(center) => Some((r.rect, s.clip_rect)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("Missing button behind {label}"));
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    assert_eq!(rect.height(), BUTTON_HEIGHT, "{label}");
    assert!(
        screen.intersect(clip).contains_rect(rect),
        "{label} at {rect:?} clipped by {clip:?} or {size:?}"
    );
}

#[test]
fn scrolling_long_reviews_moves_only_the_file_list() {
    use egui::{Event, MouseWheelUnit, TouchPhase, pos2, vec2};
    for action in ["Repair 30 files", "Install", "Restore originals"] {
        let ctx = egui::Context::default();
        theme(&ctx);
        let frame = |count, events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.add_space(DEFAULT_SIZE.y - 130.);
                    card(ui, |ui| {
                        review_files(ui, "test files", count, |i| format!("File {i}"));
                        assert!(!apply_button(ui, action, true));
                    });
                });
            });
            out.textures_delta.clear();
            out
        };
        let position = |out: &egui::FullOutput, name: &str| {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t)
                    if t.galley.text() == name
                        && s.clip_rect.contains_rect(t.visual_bounding_rect()) =>
                {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        frame(1, vec![]);
        for _ in 0..4 {
            frame(1000, vec![]);
        }
        let before = frame(1000, vec![]);
        let start = position(&before, "File 0").unwrap();
        let pointer = Event::PointerMoved(pos2(start.x, start.y + 40.));
        frame(1000, vec![pointer]);
        frame(
            1000,
            vec![Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: vec2(0., -100.),
                phase: TouchPhase::Move,
                modifiers: Default::default(),
            }],
        );
        for _ in 0..8 {
            frame(1000, vec![]);
        }
        let after = frame(1000, vec![]);
        assert!(position(&after, "File 0").is_none());
        assert!(position(&after, "File 6").is_some());
        assert_button_visible(&before, DEFAULT_SIZE, action);
        assert_button_visible(&after, DEFAULT_SIZE, action);
        assert_eq!(position(&before, action), position(&after, action));
    }
}

#[test]
fn download_review_actions_stay_visible_after_shrinking() -> Result<()> {
    let action = "Apply changes";
    let mut app = Launcher::new()?;
    let ctx = egui::Context::default();
    theme(&ctx);
    // Keep the same scroll state. The summary fits at first, then pushes
    // the actions below the fold without a fresh preview or focus change.
    for size in [egui::vec2(1280., 960.), DEFAULT_SIZE] {
        let frame = |app: &mut Launcher| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.add_space(DEFAULT_SIZE.y + 60.);
                    app.review_download(ui);
                });
            })
        };
        // Let egui finish the scroll and scrollbar layout after resizing.
        for _ in 0..4 {
            frame(&mut app).textures_delta.clear();
        }
        let mut out = frame(&mut app);
        out.textures_delta.clear();
        assert_button_visible(&out, size, action);
    }
    Ok(())
}

fn frame_with_close(app: &mut Launcher, ctx: &egui::Context, close: bool) -> egui::FullOutput {
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
        ..Default::default()
    };
    if close {
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
    }
    let mut out = ctx.run_ui(input, |ui| app.draw(ui));
    out.textures_delta.clear();
    out
}

fn has_command(out: &egui::FullOutput, command: &egui::ViewportCommand) -> bool {
    out.viewport_output
        .values()
        .any(|viewport| viewport.commands.contains(command))
}

fn frame_input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
        ..Default::default()
    }
}

fn closes_after_work(app: &mut Launcher, ctx: &egui::Context) {
    let mut closed = false;
    for _ in 0..8 {
        let out = frame_with_close(app, ctx, false);
        assert!(!has_command(&out, &egui::ViewportCommand::CancelClose));
        if has_command(&out, &egui::ViewportCommand::Close) {
            closed = true;
            break;
        }
    }
    assert!(closed, "window did not send Close after the transfer ended");
}

#[test]
fn closing_during_a_utility_transfer_cancels_then_closes_the_window() -> Result<()> {
    let mut app = Launcher::new()?;
    app.session.visible = true;
    let (job, result) = utility_setup::Job::pending();
    app.session.set_managed_for_test(Some(job));
    let ctx = egui::Context::default();
    theme(&ctx);

    let first = frame_with_close(&mut app, &ctx, true);
    assert!(has_command(&first, &egui::ViewportCommand::CancelClose));
    assert!(!has_command(&first, &egui::ViewportCommand::Close));
    assert!(app.session.managed_cancelled_for_test());

    assert!(result.send(Err(anyhow::anyhow!("cancelled"))).is_ok());
    closes_after_work(&mut app, &ctx);
    assert!(!app.session.working());
    Ok(())
}

#[test]
fn closing_during_an_install_transfer_cancels_then_closes_the_window() -> Result<()> {
    let mut app = Launcher::new()?;
    let (wizard, result) = install::Wizard::pending_worker();
    app.install = Some(wizard);
    let ctx = egui::Context::default();
    theme(&ctx);

    let first = frame_with_close(&mut app, &ctx, true);
    assert!(has_command(&first, &egui::ViewportCommand::CancelClose));
    assert!(!has_command(&first, &egui::ViewportCommand::Close));
    assert!(
        app.install
            .as_ref()
            .is_some_and(install::Wizard::cancel_requested)
    );

    result.send(Err(anyhow::anyhow!("cancelled")))?;
    closes_after_work(&mut app, &ctx);
    assert!(!app.install.as_ref().is_some_and(install::Wizard::working));
    Ok(())
}

#[test]
fn closing_during_a_version_update_cancels_then_closes_the_window() -> Result<()> {
    let mut app = Launcher::new()?;
    let (check, result) = versions::Check::pending_transfer();
    app.versions = Some(check);
    let ctx = egui::Context::default();
    theme(&ctx);

    let first = frame_with_close(&mut app, &ctx, true);
    assert!(has_command(&first, &egui::ViewportCommand::CancelClose));
    assert!(!has_command(&first, &egui::ViewportCommand::Close));
    assert!(
        app.versions
            .as_ref()
            .is_some_and(versions::Check::cancel_requested)
    );

    result.send(Err(anyhow::anyhow!("cancelled")))?;
    for _ in 0..100 {
        ctx.run_ui(frame_input(), |ui| {
            app.versions
                .as_mut()
                .unwrap()
                .poll(ui.ctx(), &mut app.session);
        })
        .textures_delta
        .clear();
        if !app.versions.as_ref().is_some_and(versions::Check::updating) {
            break;
        }
        std::thread::yield_now();
    }
    assert!(!app.versions.as_ref().is_some_and(versions::Check::updating));
    closes_after_work(&mut app, &ctx);
    Ok(())
}

#[test]
fn closing_during_a_self_update_cancels_then_closes_the_window() -> Result<()> {
    let mut app = Launcher::new()?;
    let (updates, result) = self_update::Updates::pending_transfer();
    app.updates = updates;
    let ctx = egui::Context::default();
    theme(&ctx);

    let first = frame_with_close(&mut app, &ctx, true);
    assert!(has_command(&first, &egui::ViewportCommand::CancelClose));
    assert!(!has_command(&first, &egui::ViewportCommand::Close));
    assert!(app.updates.cancel_requested());

    result.send(Err(anyhow::anyhow!("cancelled")))?;
    for _ in 0..4 {
        ctx.run_ui(frame_input(), |ui| app.updates.draw(ui.ctx(), false))
            .textures_delta
            .clear();
        if !app.updates.working() {
            break;
        }
    }
    assert!(!app.updates.working());
    closes_after_work(&mut app, &ctx);
    Ok(())
}

fn render(app: &mut Launcher) {
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800., 785.),
        )),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| app.draw(ui));
    out.textures_delta.clear();
    assert!(!out.shapes.is_empty());
}

fn wait_for_job(app: &mut Launcher) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while app.job.is_some() {
        app.poll();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.error.is_none(), "{:?}", app.error);
}

fn finish_detection(app: &mut Launcher) {
    wait_for_job(app);
    assert_eq!(app.screen(), Screen::Files);
    assert!(app.catalog.detected().is_some());
    assert!(app.output.is_none() && app.review.is_none() && !app.scan_open);
}

fn finish(app: &mut Launcher) -> &Outcome {
    wait_for_job(app);
    let reveal = app.reveal_results;
    render(app);
    // The throwaway context above cannot scroll the interactive test window.
    app.reveal_results = reveal;
    app.output.as_ref().unwrap()
}

fn assert_single_installation(out: &egui::FullOutput) {
    let labels = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(labels.iter().filter(|&&label| label == "Browse").count(), 1);
    for action in ["Include modified files", "Review changes"] {
        assert!(!labels.contains(&action), "{action}");
    }
    assert!(!labels.contains(&"Install packs") && !labels.contains(&"Preview repair"));
    for label in labels {
        let label = label.to_ascii_lowercase();
        for forbidden in [
            "local folder",
            "source folder",
            "second eq",
            "another eq folder",
            "donor",
        ] {
            assert!(
                !label.contains(forbidden),
                "Unexpected second installation control: {label}"
            );
        }
    }
}

// Metadata for one file only. Missing metainfo prevents any peer discovery,
// even when the confirmation test explicitly approves the preview.
fn repair_bundle() -> torrents::Bundle {
    const INDEX:&[u8]=br#"{"schema":1,"layers":[{"id":"base","version":"1","torrent":"base.torrent","sha256":"1111111111111111111111111111111111111111111111111111111111111111","infohash":"2222222222222222222222222222222222222222","files":[{"path":"classic.dat","component":"titanium","kind":"required","size":11,"sha256":"518e652f2e96cb49796457ebc8cfdc9e4f1fff2790162684c6d53465498dc1cd"}]}]}"#;
    torrents::Bundle::Builtin {
        manifest: include_bytes!("../../../fixtures/demo.json"),
        pin: "caa32be37f297407c5a8efba3696c397bef7819404398f8854d72d9273ccc903",
        files: &[("catalog.json", INDEX)],
    }
}

fn review_with_ma(target: &Path, missing_file: bool) -> Result<Launcher> {
    fs::write(target.join("core.dat"), "core.dat")?;
    if !missing_file {
        fs::write(target.join("classic.dat"), "classic.dat")?;
    }
    let mut app = Launcher::new()?;
    let bundle = repair_bundle();
    app.enable_torrents(Some(bundle.clone()))?;
    app.target = Some(target.to_owned());
    app.start(Request::Scan);
    wait_for_job(&mut app);
    if app.screen() == Screen::Files {
        // On first use, detection stops at Files & packs before the user verifies.
        assert!(app.catalog.detected().is_some());
        app.start(Request::Scan);
        wait_for_job(&mut app);
    }
    assert!(app.has_last_scan());
    app.session.downloads.ma = true;
    app.versions = Some(versions::Check::mock_update());
    app.start(Request::PreviewChanges(bundle));
    wait_for_job(&mut app);
    let plan = app
        .ready_changes()
        .expect("A managed update is reviewable on its own");
    assert!(plan.include_ma);
    assert_eq!(plan.has_changes(), missing_file);
    Ok(app)
}

#[test]
fn escape_respects_a_dialog_and_a_disabled_review_back_link() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut app = review_with_ma(folder.path(), true)?;
    let ctx = egui::Context::default();
    let mut modal = true;
    let mut frame = |app: &mut Launcher, escape: bool| {
        let mut input = egui::RawInput::default();
        if escape {
            input
                .events
                .extend([true, false].map(|pressed| egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }));
        }
        ctx.run_ui(input, |ui| {
            app.draw(ui);
            if modal {
                let dialog =
                    egui::Modal::new("test-dialog".into()).show(ui.ctx(), |ui| ui.label("Confirm"));
                modal = !dialog.should_close();
            }
        })
        .textures_delta
        .clear();
    };
    frame(&mut app, false);
    frame(&mut app, true);
    assert_eq!(app.screen(), Screen::Changes);
    let (job, _hold) = Job::pending_pack_check();
    app.job = Some(job);
    frame(&mut app, false);
    frame(&mut app, true);
    assert_eq!(app.screen(), Screen::Changes);
    assert!(!app.job.take().unwrap().cancelled());
    frame(&mut app, true);
    assert_eq!(app.screen(), Screen::Results);
    assert!(!modal);
    Ok(())
}

#[test]
fn review_back_link_stays_fixed_while_scrolling_and_restores_scan() -> Result<()> {
    use egui::{Event, Pos2, Rect, vec2};
    let temp = tempfile::tempdir()?;
    let mut app = review_with_ma(temp.path(), true)?;
    let ctx = egui::Context::default();
    theme(&ctx);
    ctx.all_styles_mut(|s| s.animation_time = 0.);
    let mut frame = |events| {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(832., 305.))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        out
    };
    let label = |out: &egui::FullOutput, name: &str| {
        out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t)
                if t.galley.text() == name
                    && s.clip_rect.contains_rect(t.visual_bounding_rect()) =>
            {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
    };
    for _ in 0..5 {
        frame(vec![]);
    }
    let bottom = frame(vec![]);
    let back = label(&bottom, "Back to scan results").unwrap();
    assert_button_visible(&bottom, vec2(832., 305.), "Apply changes");
    assert!(label(&bottom, "Review changes").is_none());
    let pos = egui::pos2(410., 160.);
    frame(vec![Event::PointerMoved(pos)]);
    frame(vec![Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0., 500.),
        phase: egui::TouchPhase::Move,
        modifiers: Default::default(),
    }]);
    for _ in 0..12 {
        frame(vec![]);
    }
    let top = frame(vec![]);
    assert!(label(&top, "Review changes").is_some());
    assert_eq!(label(&top, "Back to scan results"), Some(back));
    let mut events = vec![Event::PointerMoved(back)];
    events.extend([true, false].map(|pressed| Event::PointerButton {
        pos: back,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    }));
    frame(events);
    assert_eq!(app.screen(), Screen::Results);
    assert!(app.has_last_scan() && app.job.is_none());
    assert!(!temp.path().join("classic.dat").exists());
    Ok(())
}

#[test]
fn only_ma_update_can_be_skipped_and_applied_without_a_file_job() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = review_with_ma(temp.path(), false)?;
    let ctx = egui::Context::default();
    theme(&ctx);
    ctx.all_styles_mut(|s| s.animation_time = 0.);
    let frame = |app: &mut Launcher, events| {
        let mut out = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
                ..Default::default()
            },
            |ui| app.draw(ui),
        );
        out.textures_delta.clear();
        out
    };
    for _ in 0..3 {
        frame(&mut app, vec![]);
    }
    for selected in [false, true] {
        let out = frame(&mut app, vec![]);
        let pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t)
                    if t.galley.text() == "Update MA Client from 0.1.1 to 0.1.2" =>
                {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("MA update checkbox");
        for pressed in [true, false] {
            frame(
                &mut app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        assert_eq!(app.ready_changes().is_some(), selected);
        if !selected {
            app.apply_reviewed();
            assert_eq!(app.screen(), Screen::Changes);
            assert!(!app.versions.as_ref().unwrap().updating());
        }
    }
    app.apply_reviewed();
    assert!(app.has_last_scan() && app.job.is_none());
    assert!(app.versions.as_ref().unwrap().updating());
    for _ in 0..100 {
        frame(&mut app, vec![]);
        if !app.versions.as_ref().unwrap().updating() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.managed_offer().is_none());
    assert_eq!(fs::read_dir(temp.path())?.count(), 2);
    Ok(())
}

#[test]
fn ma_update_follows_only_the_approved_successful_repair() -> Result<()> {
    for (include, cancel, fail) in [
        (true, false, false),
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let temp = tempfile::tempdir()?;
        let mut app = review_with_ma(temp.path(), true)?;
        let Some(Outcome::Changes(plan)) = &mut app.output else {
            unreachable!()
        };
        plan.include_ma = include;
        app.apply_reviewed();
        let job = app.job.as_mut().unwrap();
        assert_eq!(job.after_repair.is_some(), include);
        assert!(
            !job.after_repair
                .as_ref()
                .is_some_and(versions::Check::updating)
        );
        if fail {
            // The fixture deliberately has no torrent metadata, so the file job fails offline.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while app.job.is_some() {
                app.poll();
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(app.error.is_some());
        } else {
            // Deliver a successful final check, including a cancellation racing its delivery.
            let (tx, rx) = std::sync::mpsc::channel();
            job.result = rx;
            tx.send(Ok((
                Outcome::ChangesApplied(
                    eq_install::Report {
                        revision: "demo".into(),
                        findings: vec![],
                    },
                    1,
                ),
                vec![],
                None,
            )))
            .ok()
            .unwrap();
            if cancel {
                job.cancel();
            }
            app.poll();
        }
        assert_eq!(
            app.versions.as_ref().is_some_and(versions::Check::updating),
            include && !cancel && !fail
        );
    }
    Ok(())
}

#[test]
fn desktop_scan_preserves_customizations_and_rescans_without_repair_source() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let target = temp.path().join("EQ target");
    fs::create_dir_all(target.join("maps"))?;
    fs::write(target.join("maps/demo.txt"), "personal map")?;
    fs::write(target.join("local.ini"), "preserve me")?;
    let mut app = Launcher::new()?;
    render(&mut app);
    for option in &app.catalog.options {
        app.catalog.extras.insert(option.id.clone());
    }
    app.target = Some(target.clone());
    app.start(Request::Scan);
    let Outcome::Scanned(report, 0) = finish(&mut app) else {
        panic!("expected scan")
    };
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|f| f.state == State::Missing)
            .count(),
        10
    );
    assert!(report.findings.iter().any(|f| f.state == State::Customized));
    app.request_confirmation();
    app.answer_confirmation(true);
    assert!(!app.confirming && app.job.is_none());
    assert!(!target.join("core.dat").exists());

    // Simulate a separate install finishing between two read-only scans.
    for entry in app.catalog.selection()?.files {
        if entry.path != "maps/demo.txt" {
            let path = target.join(&entry.path);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, entry.path.as_bytes())?;
        }
    }
    app.start(Request::Scan);
    let Outcome::Scanned(report, 0) = finish(&mut app) else {
        panic!("expected a rescan")
    };
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|f| f.state == State::Verified)
            .count(),
        10
    );
    assert!(report.findings.iter().any(|f| f.state == State::Customized));
    assert_eq!(
        fs::read_to_string(target.join("maps/demo.txt"))?,
        "personal map"
    );
    assert_eq!(fs::read_to_string(target.join("local.ini"))?, "preserve me");
    Ok(())
}

#[test]
fn repair_review_shows_only_nonempty_file_groups() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = Launcher::new()?;
    let bundle = repair_bundle();
    app.enable_torrents(Some(bundle.clone()))?;
    app.target = Some(temp.path().to_owned());
    fs::write(temp.path().join("classic.dat"), "local edit")?;
    for include in [false, true] {
        app.include_damaged = include;
        app.start(Request::PreviewChanges(bundle.clone()));
        let Outcome::Changes(preview) = finish(&mut app) else {
            panic!("expected a preview");
        };
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| change_summary(ui, preview));
        out.textures_delta.clear();
        let shows = |label: &str| {
            out.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == label))
        };
        assert!(shows("Unavailable files (1)"));
        assert_eq!(shows("Modified files kept (1)"), !include);
        assert_eq!(shows("Files to install (1)"), include);
    }
    assert_eq!(fs::read(temp.path().join("classic.dat"))?, b"local edit");
    Ok(())
}

#[test]
fn graphics_approval_cannot_apply_downloads_and_a_new_scan_discards_the_preview() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let target = temp.path();
    let mut app = Launcher::new()?;
    let bundle = repair_bundle();
    app.enable_torrents(Some(bundle.clone()))?;
    app.target = Some(target.to_owned());
    app.request_confirmation();
    assert!(!app.confirming);
    app.start(Request::PreviewChanges(bundle.clone()));
    let Outcome::Changes(preview) = finish(&mut app) else {
        panic!("expected a preview");
    };
    let additions = preview.plan.additions().to_vec();
    assert_eq!(additions.len(), 1);
    assert_eq!(additions[0].path, "classic.dat");
    assert_eq!(preview.plan.unresolved().len(), 1);
    assert!(!preview.plan.budgets().is_empty());

    // A positive answer without a pending question is never an approval.
    app.answer_confirmation(true);
    assert!(app.job.is_none());
    app.request_confirmation();
    assert!(!app.confirming);
    app.answer_confirmation(false);
    assert!(!app.confirming);
    assert!(app.job.is_none());
    render(&mut app);
    let Some(Outcome::Changes(preview)) = &app.output else {
        panic!("cancel should return to the preview");
    };
    assert_eq!(preview.plan.additions(), additions);
    assert_eq!(fs::read_dir(target)?.count(), 0);

    app.request_confirmation();
    assert!(!app.confirming);
    app.start(Request::Scan);
    assert!(!app.confirming);
    assert!(app.output.is_none());
    finish_detection(&mut app);
    app.start(Request::Scan);
    assert!(matches!(finish(&mut app), Outcome::Scanned(_, 0)));
    app.request_confirmation();
    assert!(!app.confirming);
    app.answer_confirmation(true);
    assert!(app.job.is_none());
    assert!(matches!(app.output, Some(Outcome::Scanned(_, 0))));
    assert_eq!(fs::read_dir(target)?.count(), 0);

    fs::write(target.join("classic.dat"), "classic.dat")?;
    app.start(Request::PreviewChanges(bundle));
    let Outcome::Changes(preview) = finish(&mut app) else {
        panic!("expected preview")
    };
    assert!(preview.plan.additions().is_empty());
    app.request_confirmation();
    assert!(!app.confirming);
    Ok(())
}

#[test]
fn keyboard_verifies_and_previews_repairs_with_one_folder() -> Result<()> {
    use egui::Key;
    let base = tempfile::tempdir()?;
    let target = base.path().join("Tést folder");
    fs::create_dir(&target)?;
    let frame = |app: &mut Launcher, ctx: &egui::Context, key: Option<Key>| {
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_SIZE)),
            ..Default::default()
        };
        if let Some(key) = key {
            for pressed in [true, false] {
                input.events.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
        }
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        out
    };
    for recovery in [false, true] {
        let mut app = Launcher::new()?;
        app.enable_torrents(Some(repair_bundle()))?;
        if recovery {
            fs::write(target.join("core.dat"), "core.dat")?;
            fs::write(target.join("classic.dat"), "damaged")?;
            let dir = target.join(".eq-launcher-repair-fixture");
            fs::create_dir(&dir)?;
            let files = app.catalog.selection()?.files;
            fs::write(
                dir.join("journal.json"),
                serde_json::to_vec(&serde_json::json!({"version":1,"files":files,"originals":{}}))?,
            )?;
        }
        let ctx = egui::Context::default();
        theme(&ctx);
        ctx.all_styles_mut(|s| s.animation_time = 0.);
        // Exercise all controls with Tab/Enter. Only the native dialog's
        // returned folder is supplied by the fixture.
        TEST_FOLDERS.with(|q| q.borrow_mut().push_back(target.clone()));
        let activate = |app: &mut Launcher, name: &str, occurrence: usize| {
            for _ in 0..50 {
                // Allow the scroll offset and previous-frame response to settle.
                frame(app, &ctx, None);
                frame(app, &ctx, None);
                frame(app, &ctx, None);
                let out = frame(app, &ctx, None);
                let focused = ctx
                    .memory(|m| m.focused())
                    .and_then(|id| ctx.read_response(id));
                let label = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == name => {
                            Some(t.visual_bounding_rect().center())
                        }
                        _ => None,
                    })
                    .nth(occurrence);
                if let (Some(button), Some(pos)) = (focused, label)
                    && button.rect.contains(pos)
                {
                    frame(app, &ctx, Some(Key::Enter));
                    return;
                }
                frame(app, &ctx, Some(Key::Tab));
            }
            panic!("Could not focus {name} #{occurrence}");
        };
        activate(&mut app, "Manage files", 0);
        activate(&mut app, "Browse", 0);
        assert_eq!(app.target.as_ref(), Some(&target));
        finish_detection(&mut app);
        assert_single_installation(&frame(&mut app, &ctx, None));
        activate(&mut app, "Verify files", 0);
        assert!(matches!(finish(&mut app), Outcome::Scanned(_, 0)));
        assert_eq!(app.screen(), Screen::Results);
        let results = frame(&mut app, &ctx, None);
        let preview_label = if recovery {
            "Review changes (0)"
        } else {
            "Review changes (1)"
        };
        assert_button_visible(&results, DEFAULT_SIZE, preview_label);
        assert!(!results.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t)
            if matches!(t.galley.text(),"Browse"|"Back to launcher") || t.galley.text().contains("Outside selection"))));
        frame(&mut app, &ctx, Some(Key::Escape));
        assert_eq!(app.screen(), Screen::Files);
        activate(&mut app, "View last scan", 0);
        assert_eq!(app.screen(), Screen::Results);
        if recovery {
            assert_eq!(app.unfinished, ["classic.dat"]);
            activate(&mut app, "Include modified files", 0);
            assert!(app.include_damaged && app.review.is_some());
        }
        activate(&mut app, "Review changes (1)", 0);
        let Outcome::Changes(preview) = finish(&mut app) else {
            panic!()
        };
        assert_eq!(preview.plan.replacements().len(), usize::from(recovery));
        assert_eq!(preview.plan.additions().len(), 1);
        for _ in 0..8 {
            frame(&mut app, &ctx, None);
        }
        let out = frame(&mut app, &ctx, None);
        let shows = |name: &str| {
            out.shapes.iter().any(|s| {
                matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.text() == name)
            })
        };
        assert!(shows("Apply changes") && shows("Files to install (1)"));
        assert_eq!(app.screen(), Screen::Changes);
        assert!(shows("Review changes") && shows("Back to scan results"));
        assert!(!shows("Verify files") && !shows("Browse"));
        activate(&mut app, "Files to install (1)", 0);
        for _ in 0..5 {
            frame(&mut app, &ctx, None);
        }
        let expanded = frame(&mut app, &ctx, None);
        assert!(expanded.shapes.iter().any(|s| matches!(
            &s.shape, egui::Shape::Text(t) if t.galley.text().ends_with("classic.dat")
            && s.clip_rect.contains_rect(t.visual_bounding_rect())
        )));
        assert!(!shows("Cancel"));
        assert!(expanded.shapes.iter().any(|s| matches!(
            &s.shape, egui::Shape::Text(t) if t.galley.text() == "Back to scan results"
                && s.clip_rect.contains_rect(t.visual_bounding_rect())
        )));
        assert_button_visible(&expanded, DEFAULT_SIZE, "Apply changes");
        assert_eq!(
            out.shapes.iter().any(|s| matches!(
                &s.shape,
                egui::Shape::Text(t) if t.galley.text().starts_with("Back up and replace 1 existing file")
            )),
            recovery
        );
        assert!(!shows("Review repair") && !shows("Max torrent connections"));
        assert!(!app.confirming && app.job.is_none());
        frame(&mut app, &ctx, Some(Key::Escape));
        assert!(!app.confirming && app.job.is_none() && app.has_last_scan());
        assert_eq!(app.screen(), Screen::Results);
        // Cancel the read-only planning job, including the race where the
        // background worker has already sent its result before the click.
        app.start(Request::PreviewChanges(app.bundle.clone().unwrap()));
        assert_eq!(app.screen(), Screen::Changes);
        app.job.as_ref().unwrap().cancel();
        wait_for_job(&mut app);
        assert!(app.has_last_scan() && app.error.is_none());
        assert_eq!(app.screen(), Screen::Results);
        if recovery {
            assert_eq!(fs::read(target.join("classic.dat"))?, b"damaged");
        } else {
            assert!(!target.join("classic.dat").exists());
        }
    }
    Ok(())
}

#[test]
fn repair_summary_escapes_safely_and_requires_moving_focus_to_approve() -> Result<()> {
    use egui::Key::{Enter, Escape, Tab};
    let temp = tempfile::tempdir()?;
    let target = temp.path();
    let mut app = Launcher::new()?;
    let bundle = repair_bundle();
    app.enable_torrents(Some(bundle.clone()))?;
    app.target = Some(target.to_owned());
    app.start(Request::PreviewChanges(bundle));
    assert!(matches!(finish(&mut app), Outcome::Changes(_)));
    let ctx = egui::Context::default();
    let frame = |app: &mut Launcher, key: Option<egui::Key>| {
        let mut input = egui::RawInput::default();
        if let Some(key) = key {
            for pressed in [true, false] {
                input.events.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
        }
        ctx.run_ui(input, |ui| app.draw(ui)).textures_delta.clear();
    };
    frame(&mut app, None);
    frame(&mut app, Some(Enter));
    assert!(app.ready_changes().is_some() && app.job.is_none());
    frame(&mut app, Some(Escape));
    assert!(app.output.is_none() && app.job.is_none());
    assert_eq!(fs::read_dir(target)?.count(), 0);
    app.start(Request::PreviewChanges(repair_bundle()));
    assert!(matches!(finish(&mut app), Outcome::Changes(_)));
    for _ in 0..60 {
        frame(&mut app, None);
        let focused = ctx
            .memory(|m| m.focused())
            .and_then(|id| ctx.read_response(id));
        let out = ctx.run_ui(Default::default(), |ui| app.draw(ui));
        if focused.is_some_and(|r| out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(t) if t.galley.text() == "Apply changes" && r.rect.contains(t.visual_bounding_rect().center())))) {
            frame(&mut app, Some(Enter));
            break;
        }
        frame(&mut app, Some(Tab));
    }
    assert!(!app.confirming && app.job.is_some() && app.output.is_none());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while app.job.is_some() {
        app.poll();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        app.error
            .as_deref()
            .is_some_and(|e| e.contains("Missing bundled metadata")),
        "{:?}",
        app.error
    );
    assert!(app.retry_repair);
    assert!(
        app.error
            .as_ref()
            .unwrap()
            .contains("No game files changed")
    );
    assert_eq!(fs::read_dir(target)?.count(), 0);
    Ok(())
}

#[test]
fn installer_blocks_unaffordable_or_unknown_transfers_before_start() -> Result<()> {
    use eq_install::space::{self, Allocation, Plan};
    let volume = tempfile::tempdir()?;
    let file = |bytes| Allocation {
        directory: volume.path().to_owned(),
        bytes,
        present: 0,
    };
    let mut plan = Plan {
        zip: vec![file(1 << 20)],
        isos: vec![file(2 << 20)],
        cabinets: vec![file(1 << 20)],
        additions: vec![file(1 << 20)],
        remove_zip_after_verification: true,
        ..Default::default()
    };
    let fits = space::check(&plan)?;
    plan.additions[0].bytes = u64::MAX / 2;
    let error = space::check(&plan).unwrap_err().to_string();
    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert!(storage(ui, &fits, None));
        assert!(!storage(ui, &[], Some(&error)));
        assert!(!storage(ui, &[], None));
    });
    out.textures_delta.clear();
    assert_eq!(fs::read_dir(volume.path())?.count(), 0);
    Ok(())
}

#[test]
fn expansions_start_in_release_order_with_kunark_and_velious_only() -> Result<()> {
    let mut doc: serde_json::Value = serde_json::from_slice(&Catalog::demo()?.bytes)?;
    doc["sections"][0]["entries"] = serde_json::json!(["kunark", "velious", "luclin"]);
    for (id, order) in [("velious", 2), ("kunark", 1)] {
        doc["components"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id":id,"type":"content", "order":order, "default":true}));
        doc["profiles"][0]["optional"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!(id));
        doc["files"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "component":id,"size":1,"sha256":"0".repeat(64),"path":format!("{id}.s3d")
            }));
    }
    let mut catalog = Catalog::load(serde_json::to_vec(&doc)?, "Synthetic differences".into())?;
    let defaults = BTreeSet::from(["kunark".to_string(), "velious".to_string()]);
    assert_eq!(
        catalog
            .options
            .iter()
            .filter(|o| o.kind == Kind::Required && !o.graphics)
            .map(|o| o.id.as_str())
            .collect::<Vec<_>>(),
        ["kunark", "velious", "luclin"]
    );
    assert_eq!(catalog.extras, defaults);
    let selection = catalog.repair_selection()?;
    assert!(
        defaults
            .iter()
            .all(|id| selection.files.iter().any(|f| &f.component == id))
    );
    assert!(!selection.files.iter().any(|f| f.component == "luclin"));
    catalog.set_extra(0, false);
    catalog.set_extra(2, true);
    render_catalog_choices(&mut catalog);
    assert_eq!(
        catalog.extras,
        BTreeSet::from(["luclin".into(), "velious".into()])
    );
    catalog.switch_profile("classic-original".into())?;
    assert!(catalog.extras.is_empty());
    catalog.switch_profile("classic".into())?;
    assert_eq!(catalog.extras, defaults);
    Ok(())
}

#[test]
fn expansion_preferences_follow_manifest_metadata_even_for_new_ids() -> Result<()> {
    use serde_json::json;
    let mut doc: serde_json::Value = serde_json::from_slice(&Catalog::demo()?.bytes)?;
    doc["sections"][0]["entries"] = json!(["planes", "luclin", "future", "velious", "kunark"]);
    doc["profiles"][0]["optional"] = json!(["velious", "planes", "kunark", "luclin", "future"]);
    for mut item in [
        json!({"id":"velious"}),
        json!({"id":"planes","order":3,"default":true}),
        json!({"id":"kunark","default":false}),
        json!({"id":"future","order":u32::MAX}),
    ] {
        item["type"] = json!("content");
        let id = item["id"].as_str().unwrap();
        doc["files"].as_array_mut().unwrap().push(json!({
            "component":id,"size":1,"sha256":"0".repeat(64),"path":format!("{id}.s3d")
        }));
        doc["components"].as_array_mut().unwrap().push(item);
    }
    let catalog = Catalog::load(serde_json::to_vec(&doc)?, "Updated content".into())?;
    assert_eq!(
        catalog
            .options
            .iter()
            .map(|o| o.id.as_str())
            .collect::<Vec<_>>(),
        ["planes", "luclin", "future", "velious", "kunark"]
    );
    assert_eq!(catalog.extras, BTreeSet::from(["planes".into()]));
    assert!(
        catalog
            .selection()?
            .files
            .iter()
            .any(|f| f.path == "planes.s3d")
    );
    Ok(())
}

fn render_catalog_choices(catalog: &mut Catalog) {
    let ctx = egui::Context::default();
    theme(&ctx);
    ctx.run_ui(Default::default(), |ui| {
        catalog.controls(ui).unwrap();
    })
    .textures_delta
    .clear();
}

#[test]
fn a_full_map_row_wraps_options_as_complete_checkboxes() -> Result<()> {
    let mut catalog = Catalog::demo()?;
    catalog.name = "Synthetic layer layout".into();
    catalog.options = [
        "Brewall's",
        "Classic Stock Maps",
        "Good's",
        "Kunark Stock Maps",
        "Luclin Stock Maps",
        "Velious Stock Maps",
    ]
    .into_iter()
    .enumerate()
    .map(|(n, label)| manifest::Choice {
        entry_type: manifest::sections::EntryType::MapPack,
        section: manifest::sections::SectionId::Maps,
        id: format!("map-{n}"),
        label: label.into(),
        order: None,
        default: false,
        kind: Kind::Map,
        graphics: false,
        cursor: false,
        overlay: false,
        requires: vec![],
        publisher: None,
    })
    .collect();
    let ctx = egui::Context::default();
    theme(&ctx);
    for w in [550., 585., 612.] {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(w);
            let response = ui.vertical(|ui| catalog.controls(ui).unwrap()).response;
            assert!(
                response.rect.height() < 160.,
                "Vertically split checkbox at {w}"
            );
            assert!(response.rect.width() <= w + 1., "Clipped pack row at {w}");
        });
        output.textures_delta.clear();
    }
    Ok(())
}

#[test]
fn map_conflicts_are_named_and_identical_content_is_shared() -> Result<()> {
    let mut app = Launcher::new()?;
    let mut doc: serde_json::Value = serde_json::from_slice(&app.catalog.bytes)?;
    let atlas = doc["files"][4].clone();
    doc["files"][5]["path"] = atlas["path"].clone();
    app.catalog.bytes = serde_json::to_vec(&doc)?;
    app.catalog
        .extras
        .extend(["maps".into(), "maps-labels".into()]);
    let error = app.catalog.selection().unwrap_err().to_string();
    assert!(
        ["Brewall's", "Good's", "maps/demo.txt"]
            .iter()
            .all(|name| error.contains(name))
    );
    doc["files"][5]["size"] = atlas["size"].clone();
    doc["files"][5]["sha256"] = atlas["sha256"].clone();
    app.catalog.bytes = serde_json::to_vec(&doc)?;
    let shared = app.catalog.selection()?;
    assert_eq!(
        shared.files.iter().filter(|e| e.kind == Kind::Map).count(),
        1
    );
    Ok(())
}

#[test]
fn invalid_component_cannot_start_installation() -> Result<()> {
    let mut app = Launcher::new()?;
    app.catalog.extras.insert("invalid".into());
    app.target = Some(tempfile::tempdir()?.path().to_owned());
    app.start(Request::Scan);
    assert!(app.job.is_none());
    assert!(app.error.is_some());
    render(&mut app);
    Ok(())
}

#[test]
fn graphics_review_needs_approval_and_can_restore_offline() -> Result<()> {
    #[cfg(windows)]
    let _guard = session_process_guard();
    let target = tempfile::tempdir()?;
    let texture = target.path().join("demo.dds");
    let pack = "graphics/packs/eq-classic-hd/demo.dds";
    fs::write(&texture, "demo.dds")?;
    fs::create_dir_all(target.path().join(pack).parent().unwrap())?;
    fs::write(target.path().join(pack), pack)?;
    let mut app = Launcher::new()?;
    app.target = Some(target.path().to_owned());
    app.catalog.switch_profile("classic-original".into())?;
    app.catalog.extras.insert("legacy-eq-classic-hd".into());
    assert!(
        app.catalog
            .repair_selection()?
            .files
            .iter()
            .any(|entry| entry.path == "demo.dds" && entry.component == "stock-texture")
    );
    app.preview_graphics();
    assert!(matches!(finish(&mut app), Outcome::Graphics(_)));
    app.answer_confirmation(true);
    assert!(app.job.is_none());
    app.request_confirmation();
    render(&mut app);
    assert!(app.confirming);
    app.answer_confirmation(false);
    assert!(app.job.is_none());
    assert!(!target.path().join(".eq-launcher-graphics").exists());
    assert_eq!(fs::read(&texture)?, b"demo.dds");
    app.request_confirmation();
    app.answer_confirmation(true);
    assert!(matches!(finish(&mut app), Outcome::GraphicsApplied(_, 1)));
    assert_eq!(fs::read(&texture)?, pack.as_bytes());
    assert_eq!(fs::read(target.path().join(pack))?, pack.as_bytes());
    app.catalog.extras.clear();
    app.preview_graphics();
    finish(&mut app);
    app.request_confirmation();
    render(&mut app);
    assert!(app.confirming);
    app.answer_confirmation(true);
    assert!(matches!(finish(&mut app), Outcome::GraphicsApplied(_, 1)));
    assert_eq!(fs::read(&texture)?, b"demo.dds");
    app.preview_graphics();
    finish(&mut app);
    app.request_confirmation();
    assert!(!app.confirming);
    Ok(())
}
