use super::*;
use eq_install::{Control, manifest, repair, scan};
use std::fs;

#[test]
fn scan_status_leaves_room_for_the_expanded_scrollbar() -> Result<()> {
    use egui::{Pos2, Rect, Shape, vec2};

    let root = tempfile::tempdir()?;
    let selection = manifest::resolve(
        include_bytes!("../../../../fixtures/demo.json"),
        "classic",
        &[],
    )?;
    let mut review = Review::load(Ok(root.path().join("rules.json")), root.path(), selection);
    let ctx = egui::Context::default();
    crate::view::theme(&ctx);
    let bar = ctx.global_style().spacing.scroll.bar_width;
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(750., 270.))),
        ..Default::default()
    };
    for state in [State::HashMismatch, State::Unreadable] {
        let report = Report {
            revision: "test".into(),
            findings: (0..40)
                .map(|i| Finding {
                    path: format!("Resources/file-{i}.dds"),
                    state,
                    actual: None,
                })
                .collect(),
        };
        let mut frame = || {
            ctx.run_ui(input.clone(), |ui| {
                review.draw(ui, &report, &mut false, false, false);
            })
        };
        frame().textures_delta.clear();
        let out = frame();
        let label = crate::view::state(state).0;
        let (mut right, mut track) = (None, None);
        for s in out.shapes {
            match s.shape {
                Shape::Text(t) if t.galley.text() == label => {
                    right = Some(t.visual_bounding_rect().right());
                }
                Shape::Rect(r) if r.rect.height() > 100. && r.rect.width() <= bar => {
                    track = Some(r.rect.right());
                }
                _ => {}
            }
        }
        let gap = track.expect("vertical scroll track") - bar - right.expect("status label");
        assert!(
            gap >= 4.,
            "{label} leaves {gap} points before the expanded scrollbar"
        );
    }
    Ok(())
}

#[test]
fn cached_titanium_switch_is_reviewable_without_downloads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let selection = manifest::resolve(
        include_bytes!("../../../../fixtures/demo.json"),
        "classic",
        &[],
    )?;
    let mut review = Review::load(Ok(root.path().join("rules.json")), root.path(), selection);
    let ctx = egui::Context::default();
    let report = Report {
        revision: "test".into(),
        findings: vec![],
    };
    let mut frame = |events| {
        let mut clicked = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    crate::DEFAULT_SIZE,
                )),
                ..Default::default()
            },
            |ui| {
                clicked = review.draw(ui, &report, &mut false, true, true);
            },
        );
        out.textures_delta.clear();
        let pos = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Review changes" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap();
        (clicked, pos)
    };
    let (clicked, pos) = frame(vec![]);
    assert!(!clicked);
    let mut events = vec![egui::Event::PointerMoved(pos)];
    events.extend([true, false].map(|pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }));
    assert!(frame(events).0);
    Ok(())
}

#[test]
fn unavailable_allowances_block_replacements_only() -> Result<()> {
    let unavailable = || Err(anyhow::anyhow!("No user settings directory"));
    assert!(repair_config(unavailable(), true).is_err());
    assert_eq!(repair_config(unavailable(), false)?, None);
    let path = PathBuf::from("settings/allowed-files.json");
    for replace in [false, true] {
        assert_eq!(
            repair_config(Ok(path.clone()), replace)?,
            Some(path.clone())
        );
    }
    Ok(())
}

#[test]
fn allow_some_all_restart_revoke_and_detect_new_edits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("install");
    let donor = temp.path().join("donor");
    let config = temp.path().join("settings/allowed-files.json");
    fs::create_dir_all(root.join("maps"))?;
    fs::create_dir(&donor)?;
    for name in ["core.dat", "classic.dat", "maps/demo.txt"] {
        fs::write(root.join(name), "custom")?;
    }
    fs::write(root.join("local.ini"), "private")?;
    let selection = manifest::resolve(
        include_bytes!("../../../../fixtures/demo.json"),
        "classic",
        &["maps".into(), "luclin".into()],
    )?;
    let control = Control {
        cancel: &false.into(),
        progress: &|_, _| {},
    };
    let reload = || Review::load(Ok(config.clone()), &root, selection.clone());
    let scan = || scan::inspect(&root, &selection, &control);
    let preview =
        || repair::preview_with_exceptions(&root, &donor, &selection, &control, Some(&config));
    let report = scan()?;
    let mut review = reload();
    let allowed = |r: &Review, report: &Report| {
        report
            .findings
            .iter()
            .filter(|f| r.category(f) == Tab::Allowed)
            .count()
    };
    assert!(!config.exists());
    for (i, f) in report.findings.iter().enumerate() {
        if f.path == "core.dat" || f.path == "classic.dat" {
            review.indices.insert(i);
        }
    }
    review.update(&report, false)?;
    assert_eq!(allowed(&reload(), &report), 2);
    review.update(&report, true)?;
    let mut restarted = reload();
    assert_eq!(allowed(&restarted, &report), 3);
    assert_eq!(preview()?.unresolved().len(), 2);
    let reverse =
        repair::preview_with_exceptions(&donor, &root, &selection, &control, Some(&config))?;
    assert!(reverse.additions().is_empty());
    restarted.tab = Tab::Allowed;
    restarted.indices.insert(
        report
            .findings
            .iter()
            .position(|f| f.path == "maps/demo.txt")
            .unwrap(),
    );
    restarted.update(&report, false)?;
    assert_eq!(allowed(&reload(), &report), 2);
    fs::write(root.join("core.dat"), "CUSTOM")?;
    let next = scan()?;
    assert_eq!(allowed(&reload(), &next), 1);
    assert_eq!(preview()?.unresolved().len(), 4);
    assert_eq!(fs::read_to_string(root.join("local.ini"))?, "private");
    Ok(())
}
