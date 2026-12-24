use super::*;
use egui::Key::{self, Enter, Escape, Tab};
use eq_install::transfers::{self, Settings};
use std::{fs, time::Instant};

fn frame(ctx: &egui::Context, wizard: &mut Wizard, key: Option<Key>) {
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(800., 785.),
        )),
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
    let mut output = ctx.run_ui(input, |ui| match wizard.draw(ui, false) {
        Action::Stay => (),
        Action::Installed(path) => assert_eq!(wizard.installed.as_ref(), Some(&path)),
        _ => panic!("Unexpected navigation"),
    });
    output.textures_delta.clear();
    assert!(!output.shapes.is_empty());
}

#[test]
fn retry_restores_p99_in_place_without_overriding_a_stock_choice() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut wizard = Wizard::with_preferences(Ok(temp.path().join("limits.json")));
    wizard.parent = Some(temp.path().to_owned());
    wizard.set_availability(false, None);
    assert!(!wizard.p99 && wizard.release.is_none());
    let mut release = crate::server_files::synthetic_release();
    wizard.set_availability(false, Some(release.clone()));
    assert!(wizard.p99 && wizard.can_refresh());
    assert_eq!(wizard.parent.as_deref(), Some(temp.path()));
    wizard.p99 = false;
    release.version += 1;
    wizard.set_availability(false, None);
    wizard.set_availability(true, Some(release.clone()));
    assert!(matches!(wizard.media, Media::Archive));
    assert!(!wizard.p99 && wizard.release.as_ref() == Some(&release));
    assert_eq!(fs::read_dir(temp.path())?.count(), 0);
    Ok(())
}

#[test]
fn opening_setup_and_choosing_a_parent_never_starts_a_download() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ctx = egui::Context::default();
    let mut wizard = Wizard::default();
    assert!(!wizard.p99 && wizard.release.is_none());
    assert!(matches!(wizard.media, Media::Choose));
    assert!(wizard.preview().is_err());
    frame(&ctx, &mut wizard, None);
    frame(&ctx, &mut wizard, Some(Enter));
    assert!(wizard.plan.is_none() && wizard.worker.is_none());
    wizard.parent = Some(temp.path().canonicalize()?);
    frame(&ctx, &mut wizard, None);
    assert!(wizard.plan.is_none() && wizard.worker.is_none());
    assert!(wizard.installed.is_none());

    assert_eq!(fs::read_dir(temp.path())?.count(), 0);
    Ok(())
}

#[test]
fn download_limit_is_frozen_at_review_and_unreadable_preferences_block_network() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut wizard = Wizard {
        parent: Some(temp.path().canonicalize()?),
        limits: Editor::load(Err(anyhow::anyhow!("Unavailable preferences"))),
        ..Wizard::for_availability(true, None)
    };
    assert!(wizard.preview().is_err());
    let file = temp.path().join("limits.json");
    transfers::save(
        &file,
        Settings {
            max_download_mb_per_sec: 60,
            ..Settings::default()
        },
    )?;
    wizard.limits = Editor::load(Ok(file.clone()));
    fs::remove_file(file)?;
    let plan = match wizard.preview() {
        Ok(plan) => plan,
        Err(e) if e.to_string().contains("Insufficient disk space") => return Ok(()),
        Err(e) => return Err(e),
    };
    wizard.limits.values.max_download_mb_per_sec = 0;
    assert_eq!(plan.settings().bytes_per_second(), Some(60_000_000));
    assert_eq!(fs::read_dir(temp.path())?.count(), 0);
    Ok(())
}

#[test]
fn review_uses_metadata_only_and_cancel_does_not_download() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut release = crate::server_files::synthetic_release();
    release.version = 123456;
    release.url = "https://www.project1999.com/files/P99FilesV123456.zip".into();
    let mut wizard = Wizard::for_availability(true, Some(release.clone()));
    wizard.parent = Some(temp.path().canonicalize()?);
    if let Err(error) = wizard.start_review() {
        if error.to_string().contains("Insufficient disk space") {
            return Ok(());
        }
        return Err(error);
    }
    let plan = wizard.plan.as_ref().unwrap();
    assert_eq!(plan.download_bytes(), titanium::ZIP_SIZE + release.size);
    assert!(download_summary(plan).ends_with("Titanium and Project 1999 files"));
    assert!(plan.p99_package().is_none() && wizard.worker.is_none());
    let mut app = crate::Launcher::new()?;
    app.install = Some(wizard);
    let ctx = egui::Context::default();
    theme(&ctx);
    for _ in 0..3 {
        render_compact(&mut app, &ctx, vec![]);
    }
    let out = render_compact(&mut app, &ctx, vec![]);
    for label in [
        "Install to",
        "Titanium from Internet Archive",
        "Project 1999 files (v123456)",
        "Disk space",
        "Download and install",
    ] {
        button(&out, label);
    }
    click(&mut app, &ctx, "Cancel");
    let mut wizard = app.install.unwrap();
    assert!(wizard.plan.is_none() && wizard.worker.is_none());
    wizard.start_review()?;
    wizard.set_availability(true, None);
    assert!(wizard.plan.is_none() && !wizard.p99);
    wizard.start_review()?;
    wizard.set_availability(false, None);
    assert!(wizard.plan.is_none() && wizard.worker.is_none());
    assert!(wizard.start_review().is_err());
    assert_eq!(fs::read_dir(temp.path())?.count(), 0);
    Ok(())
}

#[test]
fn saved_zip_review_is_independent_of_install_and_rejects_selection_changes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let parent = tmp.path().canonicalize()?;
    let cache = parent.join(".eq-launcher-titanium-download");
    fs::create_dir(&cache)?;
    let part = cache.join("media.part");
    fs::write(&part, b"tail")?;
    let receipt = serde_json::json!({
        "archive": "da8ab58020dc9755a2d2197d4453f4f1176660dfb73209b54b9cfc08a541069d",
        "bytes": 0,
        "prefix": vec![0u8; 32],
        "validator": null,
    });
    fs::write(cache.join("resume.json"), serde_json::to_vec(&receipt)?)?;
    let mut wizard = Wizard {
        parent: Some(parent.clone()),
        message: Some("Insufficient disk space".into()),
        ..Wizard::with_preferences(Ok(parent.join("limits.json")))
    };
    wizard.set_availability(true, None);
    let ctx = egui::Context::default();
    for key in [Escape, Enter] {
        wizard.review_discard()?;
        assert!(!wizard.can_refresh() && wizard.plan.is_none());
        frame(&ctx, &mut wizard, None);
        frame(&ctx, &mut wizard, None);
        frame(&ctx, &mut wizard, Some(key));
        assert!(wizard.discard_review.is_none() && wizard.worker.is_none());
        assert_eq!(fs::read(&part)?, b"tail");
        frame(&ctx, &mut wizard, None);
    }
    wizard.review_discard()?;
    wizard.set_availability(false, None);
    assert!(wizard.discard_review.is_none());
    assert!(wizard.discard_reviewed().is_err());
    assert_eq!(fs::read(&part)?, b"tail");
    wizard.set_availability(true, None);
    wizard.review_discard()?;
    wizard.name = "other".into();
    assert!(wizard.discard_reviewed().is_err());
    wizard.review_discard()?;
    wizard.media = Media::Isos(vec![]);
    assert!(wizard.discard_reviewed().is_err());
    assert!(wizard.review_discard().is_err());
    assert_eq!(fs::read(&part)?, b"tail");
    wizard.media = Media::Archive;
    wizard.review_discard()?;
    for key in [None, None, Some(Tab), None, Some(Enter)] {
        frame(&ctx, &mut wizard, key);
    }
    assert!(wizard.can_refresh());
    assert!(!cache.exists() && !parent.join("other").exists());
    Ok(())
}

#[test]
fn invalid_names_never_reach_confirmation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut wizard = Wizard {
        parent: Some(temp.path().canonicalize()?),
        ..Wizard::for_availability(true, None)
    };
    for name in [
        "", ".", "..", "one/two", r"one\two", "C:drive", "AUX", "EQ.",
    ] {
        wizard.name = name.into();
        assert!(wizard.preview().is_err(), "accepted {name:?}");
    }
    assert_eq!(fs::read_dir(temp.path())?.count(), 0);
    Ok(())
}

// Preview is read-only. Make the destination stale before sending any input,
// so even a positive answer must fail the worker's first check, before I/O
// with the archive. No fixture needs a multi-gigabyte media file.
fn stale_dialog(keys: &[Key], approved: bool) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let ctx = egui::Context::default();
    let mut wizard = Wizard {
        parent: Some(root.clone()),
        p99: false,
        ..Wizard::for_availability(true, Some(crate::server_files::synthetic_release()))
    };
    let plan = match wizard.preview() {
        Ok(plan) => plan,
        // A small CI volume cannot open a real installation plan.
        Err(err) if err.to_string().contains("Insufficient disk space") => {
            assert_eq!(fs::read_dir(&root)?.count(), 0);
            return Ok(());
        }
        Err(err) => return Err(err),
    };
    let target = plan.destination().to_owned();
    assert!(!target.exists());
    wizard.plan = Some(plan);
    assert!(!wizard.can_refresh());
    wizard.set_availability(true, None);
    // A stock-only review never depended on the removed P99 package.
    assert!(wizard.release.is_none() && wizard.plan.is_some());
    fs::create_dir(&target)?;
    let sentinel = target.join("local.ini");
    fs::write(&sentinel, "keep")?;

    frame(&ctx, &mut wizard, None);
    frame(&ctx, &mut wizard, None);
    for (i, key) in keys.iter().enumerate() {
        assert!(wizard.plan.is_some() && wizard.worker.is_none());
        frame(&ctx, &mut wizard, Some(*key));
        if i + 1 < keys.len() {
            frame(&ctx, &mut wizard, None);
        }
    }
    assert!(wizard.plan.is_none());
    if approved {
        let deadline = Instant::now() + Duration::from_secs(5);
        while wizard.worker.is_some() {
            assert!(
                Instant::now() < deadline,
                "destination recheck did not stop setup"
            );
            frame(&ctx, &mut wizard, None);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            wizard
                .message
                .as_deref()
                .is_some_and(|m| m.contains("Destination already exists"))
        );
    } else {
        assert!(wizard.worker.is_none() && wizard.message.is_none());
    }
    assert!(wizard.installed.is_none());
    assert_eq!(fs::read_to_string(sentinel)?, "keep");
    assert_eq!(fs::read_dir(&target)?.count(), 1);
    assert_eq!(fs::read_dir(&root)?.count(), 1);
    Ok(())
}

#[test]
fn escape_and_enter_on_cancel_dismiss_without_starting_setup() -> Result<()> {
    stale_dialog(&[Escape], false)?;
    stale_dialog(&[Enter], false)
}

#[test]
fn moving_focus_and_approving_rechecks_the_destination_before_download() -> Result<()> {
    stale_dialog(&[Tab, Enter], true)
}

#[test]
#[ignore = "Requires EQ_TITANIUM_ISOS and enough space for a disposable full installation"]
fn offline_media_through_the_desktop_worker() -> Result<()> {
    media_through_desktop_worker(false)
}

#[test]
#[ignore = "Downloads the manifest P99 ZIP and requires EQ_TITANIUM_ISOS for a disposable installation"]
fn manifest_p99_review_then_install() -> Result<()> {
    media_through_desktop_worker(true)
}

fn media_through_desktop_worker(include_patch: bool) -> Result<()> {
    let images = std::env::var_os("EQ_TITANIUM_ISOS").expect("missing ISO paths");
    let mut isos: Vec<_> = std::env::split_paths(&images).collect();
    assert_eq!(isos.len(), 5);
    if std::env::var_os("EQ_TEST_SINGLE_ISO").is_some() {
        let found = titanium::expand_iso_selection(vec![isos[2].clone()]);
        assert_eq!(found.len(), 5);
        assert!(isos.iter().all(|p| found.contains(p)));
        isos = found;
    }
    isos.reverse();
    let lengths = || {
        isos.iter()
            .map(|p| fs::metadata(p).map(|m| m.len()))
            .collect::<std::io::Result<Vec<_>>>()
    };
    let before = lengths()?;
    let temp = tempfile::tempdir()?;
    let ctx = egui::Context::default();
    let mut wizard = Wizard {
        parent: Some(temp.path().canonicalize()?),
        media: Media::Isos(isos.clone()),
        ..Wizard::with_preferences(Ok(temp.path().join("limits.json")))
    };
    if include_patch {
        let signed = eq_install::trust::data::refresh(&Control {
            cancel: &AtomicBool::new(false),
            progress: &|_, _| {},
        })?;
        let release = eq_install::manifest::p99_release(signed.manifest())?
            .ok_or_else(|| anyhow::anyhow!("Signed release has no P99 package"))?;
        wizard.set_availability(false, Some(release));
    }
    let file = temp.path().join("limits.json");
    transfers::save(
        &file,
        Settings {
            max_download_mb_per_sec: 60,
            ..Settings::default()
        },
    )?;
    wizard.limits = Editor::load(Ok(file.clone()));
    fs::remove_file(file)?;
    wizard.start_review()?;

    assert!(wizard.message.is_none(), "{:?}", wizard.message);
    assert!(wizard.worker.is_none() && fs::read_dir(temp.path())?.next().is_none());
    if include_patch {
        let expected = wizard.release.as_ref().unwrap();
        let plan = wizard.plan.as_ref().unwrap();
        assert_eq!(plan.p99_version(), Some(expected.version));
        assert!(plan.p99_package().is_none());
    }
    for key in [None, None, Some(Tab), None, Some(Enter)] {
        frame(&ctx, &mut wizard, key);
    }
    assert!(wizard.worker.is_some());
    let deadline = Instant::now() + Duration::from_secs(1800);
    while wizard.worker.is_some() {
        assert!(Instant::now() < deadline);
        frame(&ctx, &mut wizard, None);
        std::thread::sleep(Duration::from_millis(125));
    }
    assert!(wizard.message.is_none(), "{:?}", wizard.message);
    frame(&ctx, &mut wizard, None);
    let root = wizard.installed.expect("missing installation");
    let catalog = crate::Catalog::installed(&root)?.expect("installed file list");
    if include_patch {
        assert_eq!(
            crate::server_files::installed(&root),
            wizard.release.map(|p| p.version)
        );
        assert!(root.join("Titanium.stock").is_dir());
    } else {
        assert_eq!(catalog.selection()?.files.len(), titanium::FILE_COUNT);
    }
    assert_eq!(lengths()?, before);
    assert_eq!(fs::read_dir(temp.path())?.count(), 1);
    Ok(())
}

fn render_compact(
    app: &mut crate::Launcher,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    let mut out = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                crate::DEFAULT_SIZE,
            )),
            events,
            ..Default::default()
        },
        |ui| app.draw(ui),
    );
    out.textures_delta.clear();
    out
}

#[test]
fn local_disc_review_describes_only_the_server_download() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let parent = temp.path().canonicalize()?;
    let plan = match titanium::preview(&parent.join("Game"), Source::Cds(parent.clone())) {
        Ok(plan) => plan,
        Err(err) if err.to_string().contains("Insufficient disk space") => return Ok(()),
        Err(err) => return Err(err),
    };
    assert_eq!(media_summary(plan.source()), "Titanium from 5 CDs");
    assert_eq!(download_summary(&plan), "None needed");
    let release = crate::server_files::synthetic_release();
    let plan = plan.request_p99(release)?;
    if plan.download_bytes() == 0 {
        // A recognized copy in the working directory needs no transfer.
        assert_eq!(download_summary(&plan), "None needed");
    } else {
        assert!(download_summary(&plan).ends_with("Project 1999 files only"));
    }
    assert!(!plan.destination().exists());
    Ok(())
}

#[test]
fn completed_install_offers_play_and_optional_verification() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = crate::Launcher::new()?;
    let mut wizard = Wizard::with_preferences(Ok(temp.path().join("transfers.json")));
    wizard.installed = Some(temp.path().to_owned());
    app.install = Some(wizard);
    let ctx = egui::Context::default();
    theme(&ctx);
    render_compact(&mut app, &ctx, vec![]);
    let out = render_compact(&mut app, &ctx, vec![]);
    for label in ["Continue to Play", "Verify again (optional)"] {
        crate::tests::assert_button_visible(&out, crate::DEFAULT_SIZE, label);
    }
    Ok(())
}

#[test]
fn compact_install_shows_the_whole_review_button_for_each_medium() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = crate::Launcher::new()?;
    let ctx = egui::Context::default();
    theme(&ctx);
    let isos = (1..=5)
        .map(|n| temp.path().join(format!("{n}.iso")))
        .collect();
    let mut media_y = None;
    let hints = ["Download up to", "Choose one ISO", "Insert disc 1"];
    for (media, hint) in [Media::Archive, Media::Isos(isos), Media::Cds(None)]
        .into_iter()
        .zip(hints)
    {
        let mut wizard = Wizard::with_preferences(Ok(temp.path().join("transfers.json")));
        wizard.set_availability(true, None);
        wizard.media = media;
        app.install = Some(wizard);
        render_compact(&mut app, &ctx, vec![]);
        let out = render_compact(&mut app, &ctx, vec![]);
        crate::tests::assert_button_visible(&out, crate::DEFAULT_SIZE, "Review installation");
        for label in hints
            .into_iter()
            .chain(["Upload", "Max torrent connections"])
        {
            let shown = out.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text().contains(label))
            });
            assert_eq!(shown, label == hint, "Checking {label} for {hint}");
        }
        let y = button(&out, "Local ISOs").y;
        assert_eq!(
            *media_y.get_or_insert(y),
            y,
            "Media moved when switching source"
        );
    }
    Ok(())
}

fn button(out: &egui::FullOutput, name: &str) -> egui::Pos2 {
    out.shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(text) if text.galley.text() == name => {
                let rect = text.visual_bounding_rect();
                assert!(s.clip_rect.contains_rect(rect), "{name} clipped {rect:?}");
                Some(rect.center())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing {name}"))
}

#[test]
fn expanded_disc_list_and_requirements_keep_review_visible() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = crate::Launcher::new()?;
    let ctx = egui::Context::default();
    theme(&ctx);
    ctx.all_styles_mut(|s| s.animation_time = 0.);
    let mut wizard = Wizard::with_preferences(Ok(temp.path().join("transfers.json")));
    wizard.media = Media::Isos(
        (1..=5)
            .map(|n| temp.path().join(format!("{n}.iso")))
            .collect(),
    );
    wizard.parent = Some(temp.path().to_owned());
    app.install = Some(wizard);
    for label in ["Setup requirements", "Selected disc images (5)"] {
        for _ in 0..4 {
            render_compact(&mut app, &ctx, vec![]);
        }
        click(&mut app, &ctx, label);
        for _ in 0..4 {
            render_compact(&mut app, &ctx, vec![]);
        }
        let out = render_compact(&mut app, &ctx, vec![]);
        crate::tests::assert_button_visible(&out, crate::DEFAULT_SIZE, "Review installation");
        if label == "Setup requirements" {
            let help = button(&out, label);
            let back = button(&out, "Back to launcher");
            assert!((help.y - back.y).abs() < 2. && help.x > back.x);
            assert!(out.shapes.iter().any(
                |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains("Quarm"))
            ));
            click(&mut app, &ctx, label);
        }
    }
    Ok(())
}

fn click(app: &mut crate::Launcher, ctx: &egui::Context, name: &str) {
    let pos = button(&render_compact(app, ctx, vec![]), name);
    let mut events = vec![egui::Event::PointerMoved(pos)];
    events.extend([true, false].map(|pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }));
    render_compact(app, ctx, events);
}

#[test]
fn escape_closes_the_menu_before_leaving_files_and_stops_at_the_root() -> Result<()> {
    use crate::Screen;
    let temp = tempfile::tempdir()?;
    for play in [false, true] {
        let ctx = egui::Context::default();
        theme(&ctx);
        let mut app = crate::Launcher::new()?;
        if play {
            app.select_game(temp.path(), crate::SelectionSource::Resume)?;
        }
        let root = if play { Screen::Play } else { Screen::Home };
        let key = |pressed| egui::Event::Key {
            key: Escape,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        app.files = true;
        click(&mut app, &ctx, "Transfer limits");
        assert!(egui::Popup::is_any_open(&ctx));
        render_compact(&mut app, &ctx, vec![key(true)]);
        assert!(!egui::Popup::is_any_open(&ctx));
        // Holding the same key through the popup closing must not go Back.
        render_compact(&mut app, &ctx, vec![key(true), key(false)]);
        assert_eq!(app.screen(), Screen::Files);
        render_compact(&mut app, &ctx, vec![key(true), key(false)]);
        assert_eq!(app.screen(), root);
        app.install = Some(Wizard::default());
        render_compact(&mut app, &ctx, vec![key(true), key(false)]);
        assert_eq!(app.screen(), root);
        let output = render_compact(&mut app, &ctx, vec![key(true), key(false)]);
        assert_eq!(app.screen(), root);
        assert!(
            !output
                .viewport_output
                .values()
                .any(|viewport| viewport.commands.contains(&egui::ViewportCommand::Close))
        );
    }
    Ok(())
}

#[test]
fn compact_limits_open_on_play_and_files_and_share_setup_settings() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let ctx = egui::Context::default();
    theme(&ctx);
    let mut app = crate::Launcher::new()?;
    app.select_game(temp.path(), crate::SelectionSource::Resume)?;
    click(&mut app, &ctx, "More");
    click(&mut app, &ctx, "Transfer limits");
    let menu = render_compact(&mut app, &ctx, vec![]);
    button(&menu, "Download");
    button(&menu, "Upload");
    button(&menu, "Max torrent connections");

    // Keep all edits under the synthetic preference directory.
    let ctx = egui::Context::default();
    theme(&ctx);
    app.files = true;
    let closed = render_compact(&mut app, &ctx, vec![]);
    let back = button(&closed, "Back to Play");
    let limits = button(&closed, "Transfer limits");
    assert!(limits.x > back.x && (limits.y - back.y).abs() < 3.);
    assert!(app.file_limits.is_none());
    click(&mut app, &ctx, "Transfer limits");
    let path = temp.path().join("transfers.json");
    app.file_limits = Some(Editor::load(Ok(path.clone())));
    let open = render_compact(&mut app, &ctx, vec![]);
    button(&open, "Download");
    button(&open, "Upload");
    button(&open, "Max torrent connections");
    for (label, input, expected_upload) in [
        ("Unlimited", "36", 500),
        ("500 kB/s", "0", 0),
        ("Unlimited", "1", transfers::MIN_UPLOAD_KB_PER_SEC),
        ("Min", "18", 18),
        ("18 kB/s", "16", transfers::MIN_UPLOAD_KB_PER_SEC),
        ("Min", "0", 0),
        ("Unlimited", "Min", transfers::MIN_UPLOAD_KB_PER_SEC),
        ("Min", "850 kB/s", 850),
    ] {
        click(&mut app, &ctx, label);
        render_compact(&mut app, &ctx, vec![egui::Event::Text(input.into())]);
        render_compact(
            &mut app,
            &ctx,
            [true, false]
                .map(|pressed| egui::Event::Key {
                    key: Enter,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .into(),
        );
        assert_eq!(
            transfers::load(&path)?.max_upload_kb_per_sec,
            expected_upload
        );
    }
    let reopened = Wizard::with_preferences(Ok(path));
    assert_eq!(reopened.limits.values.max_download_mb_per_sec, 36);
    assert_eq!(reopened.limits.values.max_upload_kb_per_sec, 850);
    assert!(app.job.is_none());
    Ok(())
}

#[test]
fn disabled_downloads_ignore_clicks_and_keep_local_media_on_refresh() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut app = crate::Launcher::new()?;
    let mut wizard = Wizard::with_preferences(Ok(temp.path().join("transfers.json")));
    wizard.parent = Some(temp.path().to_owned());
    app.install = Some(wizard);
    let ctx = egui::Context::default();
    theme(&ctx);
    render_compact(&mut app, &ctx, vec![]);
    for label in [
        "Internet Archive",
        "Include Project 1999 files",
        "Review installation",
    ] {
        click(&mut app, &ctx, label);
    }
    let wizard = app.install.as_ref().unwrap();
    assert!(!wizard.p99 && wizard.plan.is_none() && wizard.worker.is_none());
    assert!(matches!(wizard.media, Media::Choose));
    click(&mut app, &ctx, "Physical CDs");
    let wizard = app.install.as_mut().unwrap();
    assert!(matches!(wizard.media, Media::Cds(None)));
    let release = crate::server_files::synthetic_release();
    wizard.set_availability(
        false,
        Some(eq_install::manifest::P99Release {
            enabled: false,
            ..release.clone()
        }),
    );
    assert!(!wizard.p99 && wizard.release.is_none());
    wizard.set_availability(false, Some(release.clone()));
    assert!(wizard.p99 && matches!(wizard.media, Media::Cds(None)));
    wizard.set_availability(true, None);
    assert!(!wizard.p99 && matches!(wizard.media, Media::Cds(None)));
    wizard.media = Media::Isos(vec![temp.path().join("test.iso")]);
    wizard.set_availability(false, None);
    wizard.set_availability(true, Some(release));
    assert!(matches!(&wizard.media, Media::Isos(paths) if paths.len() == 1));
    assert!(wizard.p99 && wizard.worker.is_none());
    assert_eq!(fs::read_dir(temp.path())?.count(), 0);
    Ok(())
}

#[test]
fn compact_media_and_inline_limits_persist_without_starting_installation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let prefs = temp.path().join("transfers.json");
    let stored = Settings {
        max_upload_kb_per_sec: 740,
        max_torrent_connections: 35,
        ..Settings::default()
    };
    transfers::save(&prefs, stored)?;
    let mut app = crate::Launcher::new()?;
    app.install = Some(Wizard::with_preferences(Ok(prefs.clone())));
    app.install.as_mut().unwrap().set_availability(true, None);
    let ctx = egui::Context::default();
    theme(&ctx);
    let out = render_compact(&mut app, &ctx, vec![]);
    for name in [
        "Internet Archive",
        "Local ISOs",
        "Physical CDs",
        "Download",
        "Unlimited",
        "Review installation",
    ] {
        button(&out, name);
    }
    let wizard = app.install.as_ref().unwrap();
    assert!(matches!(wizard.media, Media::Archive));
    assert_eq!(wizard.limits.values, stored);
    click(&mut app, &ctx, "Unlimited");
    render_compact(&mut app, &ctx, vec![egui::Event::Text("60".into())]);
    render_compact(
        &mut app,
        &ctx,
        [true, false]
            .map(|pressed| egui::Event::Key {
                key: Enter,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .into(),
    );
    let reopened = Wizard::with_preferences(Ok(prefs.clone()));
    assert_eq!(reopened.limits.values.max_download_mb_per_sec, 60);
    assert_eq!(reopened.limits.values.max_torrent_connections, 35);
    assert_eq!(reopened.limits.values.max_upload_kb_per_sec, 740);
    assert_eq!(transfers::load(&prefs)?, reopened.limits.values);
    assert!(!reopened.p99 && reopened.release.is_none());
    app.install
        .as_mut()
        .unwrap()
        .set_availability(true, Some(crate::server_files::synthetic_release()));
    assert!(app.install.as_ref().unwrap().p99);
    render_compact(&mut app, &ctx, vec![]);
    click(&mut app, &ctx, "Include Project 1999 files");
    assert!(!app.install.as_ref().unwrap().p99);
    click(&mut app, &ctx, "Physical CDs");
    assert!(matches!(
        app.install.as_ref().unwrap().media,
        Media::Cds(None)
    ));
    let drive = temp.path().join("CD 1");
    fs::create_dir(&drive)?;
    TEST_FOLDERS.with(|f| f.borrow_mut().push_back(drive.clone()));
    click(&mut app, &ctx, "Browse");
    let out = render_compact(&mut app, &ctx, vec![]);
    button(&out, "Review installation");
    let wizard = app.install.as_ref().unwrap();
    assert!(matches!(&wizard.media,Media::Cds(Some(path)) if path==&drive));
    assert!(wizard.worker.is_none() && wizard.plan.is_none());
    let wizard = app.install.as_mut().unwrap();
    wizard.parent = Some(temp.path().canonicalize()?);
    let plan = match wizard.preview() {
        Ok(plan) => plan,
        Err(err) if err.to_string().contains("Insufficient disk space") => return Ok(()),
        Err(err) => return Err(err),
    };
    assert_eq!(plan.source(), &Source::Cds(drive));
    assert!(plan.budget().required > 0 && !plan.destination().exists());
    wizard.plan = Some(plan);
    frame(&ctx, wizard, None);
    frame(&ctx, wizard, None);
    frame(&ctx, wizard, Some(Escape));
    assert!(wizard.plan.is_none() && wizard.worker.is_none());
    Ok(())
}

#[test]
fn cd_prompts_reuse_the_first_drive_allow_new_mounts_and_cancel_cleanly() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let initial = temp.path().join("DISC1");
    let next = temp.path().join("DISC2");
    for dir in [&initial, &next] {
        fs::create_dir(dir)?;
    }
    let (ask, prompts) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = stop.clone();
    let mut first = Some(initial.clone());
    assert_eq!(request_disc(&mut first, &ask, &cancel, 1, None)?, initial);
    assert!(prompts.try_recv().is_err());
    let mut app = crate::Launcher::new()?;
    let mut wizard = Wizard::with_preferences(Ok(temp.path().join("transfers.json")));
    wizard.worker = Some(Worker {
        progress: Arc::new(Mutex::new(History::new())),
        stop,
        result,
        drive: Some(initial),
        prompts,
        prompt: None,
    });
    app.install = Some(wizard);
    let ctx = egui::Context::default();
    theme(&ctx);
    let handle = std::thread::spawn(move || {
        let answer = request_disc(&mut first, &ask, &cancel, 2, None).unwrap();
        let retried = request_disc(&mut first, &ask, &cancel, 2, Some("Wrong disc")).unwrap();
        let aborted = request_disc(&mut first, &ask, &cancel, 3, None);
        done.send(aborted).unwrap();
        (answer, retried)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    for (number, action) in [
        (2, "Read disc"),
        (2, "Retry disc"),
        (3, "Cancel installation"),
    ] {
        loop {
            let out = render_compact(&mut app, &ctx, vec![]);
            if app
                .install
                .as_ref()
                .unwrap()
                .worker
                .as_ref()
                .unwrap()
                .prompt
                .is_some()
            {
                button(&out, &format!("Insert Titanium disc {number} of 5"));
                if action == "Retry disc" {
                    button(&out, "Wrong disc");
                }
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        if action == "Read disc" {
            TEST_FOLDERS.with(|f| f.borrow_mut().push_back(next.clone()));
            click(&mut app, &ctx, "Browse");
        }
        click(&mut app, &ctx, action);
    }
    while app.install.as_ref().unwrap().worker.is_some() {
        assert!(Instant::now() < deadline);
        render_compact(&mut app, &ctx, vec![]);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(handle.join().unwrap(), (next.clone(), next));
    let wizard = app.install.as_ref().unwrap();
    assert_eq!(
        wizard.message.as_deref(),
        Some("Installation cancelled. You can start again later with the same discs.")
    );
    assert!(wizard.installed.is_none());
    Ok(())
}

#[test]
fn approved_empty_drive_reports_first_disc_error_and_cleans_up_on_cancel() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let drive = root.join("Empty CD");
    fs::create_dir(&drive)?;
    let mut wizard = Wizard::with_preferences(Ok(root.join("test-limits.json")));
    wizard.parent = Some(root.clone());
    wizard.media = Media::Cds(Some(drive));
    wizard.p99 = false;
    let plan = match wizard.preview() {
        Ok(plan) => plan,
        Err(err) if err.to_string().contains("Insufficient disk space") => return Ok(()),
        Err(err) => return Err(err),
    };
    let target = plan.destination().to_owned();
    wizard.plan = Some(plan);
    let ctx = egui::Context::default();
    for key in [None, None, Some(Tab), None, Some(Enter)] {
        frame(&ctx, &mut wizard, key);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        frame(&ctx, &mut wizard, None);
        let worker = wizard.worker.as_ref().expect("waiting for first CD retry");
        if let Some(prompt) = &worker.prompt {
            assert_eq!(prompt.number, 1);
            assert!(
                prompt
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("missing"))
            );
            worker.stop.store(true, Ordering::Relaxed);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    while wizard.worker.is_some() {
        frame(&ctx, &mut wizard, None);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(wizard.installed.is_none() && !target.exists());
    assert_eq!(fs::read_dir(&root)?.count(), 1);
    Ok(())
}
