use super::*;
use eq_install::{Control, manifest, repair, scan};
use std::fs;

#[test]
fn imported_graphics_do_not_hide_the_cursor_download_or_real_missing_files() -> Result<()> {
    use serde_json::json;
    let mut doc: serde_json::Value =
        serde_json::from_slice(include_bytes!("../../../../fixtures/demo.json"))?;
    let path = "cursors/example/arrow.cur";
    doc["profiles"][0]["optional"]
        .as_array_mut()
        .unwrap()
        .push(json!("example"));
    doc["sections"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"cursor","label":"cursor","choice":"one_or_none","entries":["example"]}));
    doc["components"].as_array_mut().unwrap().push(json!({
        "id":"example","type":"cursor", "label":"Example cursor",
        "publisher":{"page":"https://example.org/", "files":{(path):"https://example.org/arrow.cur"}}
    }));
    doc["files"].as_array_mut().unwrap().push(json!({
        "path":path, "component":"example", "size":42, "sha256":"a".repeat(64)
    }));
    static MANIFEST: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let bundle = crate::torrents::Bundle::Builtin {
        manifest: MANIFEST.get_or_init(|| serde_json::to_vec(&doc).unwrap()),
        pin: "",
        files: &[],
    };
    let mut selection = manifest::resolve(bundle.manifest(), "classic", &["example".into()])?;
    // The scan sees an imported archive in place, without a named pack folder.
    selection.files.push(Entry {
        component: "highres-4x-hd".into(),
        path: "loose.s3d".into(),
        kind: eq_install::Kind::Required,
        size: 12,
        sha256: "b".repeat(64),
    });
    let root = tempfile::tempdir()?;
    let mut review = Review::load_with_sources(
        Ok(root.path().join("rules.json")),
        root.path(),
        selection.clone(),
        Some(&bundle),
        &Control {
            cancel: &false.into(),
            progress: &|_, _| {},
        },
    );
    let mut report = Report {
        revision: selection.revision,
        findings: vec![Finding {
            path: path.into(),
            state: State::Missing,
            actual: None,
        }],
    };
    let labels = manifest::component_labels(bundle.manifest())?;
    review.group_files(&report, &labels);
    let rows = scan_frames(&mut review, &report)(vec![]);
    assert!(rows.contains_key("Cursor: Example cursor") && rows.contains_key("To install"));
    assert!(rows.contains_key("Review changes (1)"));
    assert!(!rows.keys().any(|name| name.contains("can’t be repaired")));
    report.findings.push(Finding {
        path: "loose.s3d".into(),
        state: State::Missing,
        actual: None,
    });
    review.group_files(&report, &labels);
    let rows = scan_frames(&mut review, &report)(vec![]);
    assert!(rows.contains_key("1 file can’t be repaired and will be left alone."));
    assert!(rows.contains_key("loose.s3d") && rows.contains_key("Missing"));
    assert!(rows.contains_key("Review changes (1)"));
    Ok(())
}

#[test]
fn managed_update_is_reviewable_but_never_ignorable_as_a_file() -> Result<()> {
    let root = tempfile::tempdir()?;
    let selection = manifest::resolve(
        include_bytes!("../../../../fixtures/demo.json"),
        "classic",
        &[],
    )?;
    let report = Report {
        revision: selection.revision.clone(),
        findings: vec![],
    };
    let mut review = Review::load(Ok(root.path().join("rules.json")), root.path(), selection);
    let mut frame = frames_with_updates(
        &mut review,
        &report,
        Some(crate::versions::Check::mock_update()),
    );
    frame(vec![]);
    let rows = frame(vec![]);
    assert!(rows["Differences  1"].bottom() < rows["MA Client"].top());
    assert!(rows["MA Client"].right() < rows["0.1.1 to 0.1.2"].left());
    assert!(rows["0.1.1 to 0.1.2"].right() < rows["Update"].left());
    assert!(rows.contains_key("Review changes (1)"));
    assert!(!rows.keys().any(|s| s.starts_with("Ignore all")));
    frame(click(rows["Verified  0"].center()));
    let verified = frame(vec![]);
    assert!(!verified.contains_key("MA Client"));
    frame(click(verified["Differences  1"].center()));
    assert!(frame(vec![]).contains_key("Update"));
    Ok(())
}

#[test]
fn large_missing_pack_expands_without_hiding_edits_or_changing_the_review() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut selection = manifest::resolve(
        include_bytes!("../../../../fixtures/demo.json"),
        "classic",
        &[],
    )?;
    let mut report = Report {
        revision: selection.revision.clone(),
        findings: vec![],
    };
    let mut add = |component: &str, path: String, state: State| {
        selection.files.push(Entry {
            component: component.into(),
            path: path.clone(),
            kind: eq_install::Kind::Map,
            size: 7,
            sha256: "a".repeat(64),
        });
        report.findings.push(Finding {
            path,
            state,
            actual: (state == State::HashMismatch).then(|| eq_install::Fingerprint {
                size: 7,
                sha256: "b".repeat(64),
            }),
        });
    };
    add("stock", "maps/grobb_1.txt".into(), State::HashMismatch);
    for i in 0..1868 {
        add(
            "maps",
            format!("maps/packs/example/zone{i}.txt"),
            State::Missing,
        );
    }
    add(
        "maps",
        "maps/packs/example/edit.txt".into(),
        State::HashMismatch,
    );
    add(
        "maps",
        "maps/packs/example/locked.txt".into(),
        State::Unreadable,
    );
    add("other", "maps/single.txt".into(), State::Missing);
    let mut review = Review::load(Ok(root.path().join("rules.json")), root.path(), selection);
    review
        .repairable
        .extend(report.findings[1..=1868].iter().map(|f| f.path.clone()));
    review.group_files(
        &report,
        &BTreeMap::from([("maps".into(), "Example maps".into())]),
    );

    let mut frame = scan_frames(&mut review, &report);
    let title = "Example maps (1868 files)";
    let first = "maps/packs/example/zone0.txt";
    frame(vec![]);
    let closed = frame(vec![]);
    assert!(!closed.contains_key(first));
    assert!(closed.contains_key("maps/grobb_1.txt"));
    assert!(closed.contains_key("maps/packs/example/edit.txt"));
    assert!(closed.contains_key("maps/packs/example/locked.txt"));
    assert!(closed.contains_key("maps/single.txt"));
    assert!(closed[title].right() < closed["To install"].left());
    assert!(
        closed["To install"]
            .y_range()
            .contains(closed[title].center().y)
    );
    assert!(closed.contains_key("Review changes (1868)"));
    frame(click(closed[title].center()));
    let open = frame(vec![]);
    assert!(
        open.contains_key(first),
        "collapsed {closed:?}, expanded {open:?}"
    );
    assert!(open[title].bottom() < open[first].top());
    assert!(open.contains_key("Review changes (1868)"));
    assert!(!open.contains_key("maps/packs/example/zone1867.txt"));
    frame(click(open[title].center()));
    assert!(!frame(vec![]).contains_key(first));
    Ok(())
}

fn scan_frames<'a>(
    review: &'a mut Review,
    report: &'a Report,
) -> impl FnMut(Vec<egui::Event>) -> BTreeMap<String, egui::Rect> + 'a {
    frames_with_updates(review, report, None)
}

fn frames_with_updates<'a>(
    review: &'a mut Review,
    report: &'a Report,
    mut updates: Option<crate::versions::Check>,
) -> impl FnMut(Vec<egui::Event>) -> BTreeMap<String, egui::Rect> + 'a {
    let mut session = crate::session::Session::default();
    session.downloads.ma = true;
    let ctx = egui::Context::default();
    crate::view::theme(&ctx);
    move |events| {
        let mut out = ctx.run_ui(
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(770., 310.),
                )),
                ..Default::default()
            },
            |ui| {
                review.draw(
                    ui,
                    report,
                    &mut false,
                    true,
                    false,
                    updates.as_mut().map(|check| (check, &mut session)),
                );
            },
        );
        out.textures_delta.clear();
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) if s.clip_rect.intersects(t.visual_bounding_rect()) => {
                    Some((t.galley.text().to_owned(), t.visual_bounding_rect()))
                }
                _ => None,
            })
            .collect::<BTreeMap<_, _>>()
    }
}

fn click(pos: egui::Pos2) -> Vec<egui::Event> {
    let mut events = vec![egui::Event::PointerMoved(pos)];
    events.extend([true, false].map(|pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }));
    events
}

#[test]
fn folder_selection_ignores_only_the_current_edits_and_can_be_undone() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("install");
    let config = temp.path().join("settings/allowed-files.json");
    fs::create_dir_all(root.join("custom/theme/nested"))?;
    let mut selection = manifest::resolve(
        include_bytes!("../../../../fixtures/demo.json"),
        "classic",
        &[],
    )?;
    selection.files.clear();
    for path in (0..80).map(|i| format!("custom/theme/file{i}.txt")).chain([
        "custom/theme/nested/file.txt".into(),
        "custom/theme/missing.txt".into(),
        "root.txt".into(),
    ]) {
        if !path.ends_with("missing.txt") {
            fs::write(root.join(&path), "changed")?;
        }
        selection.files.push(Entry {
            component: "example".into(),
            path,
            kind: eq_install::Kind::Skin,
            size: 7,
            sha256: "a".repeat(64),
        });
    }
    let scan = || {
        scan::inspect(
            &root,
            &selection,
            &Control {
                cancel: &false.into(),
                progress: &|_, _| {},
            },
        )
    };
    let reload = || Review::load(Ok(config.clone()), &root, selection.clone());
    let report = scan()?;
    let mut review = reload();
    review.group_files(&report, &BTreeMap::new());
    let title = "custom/theme (80 files)";
    let checkbox = |rect: egui::Rect| click(rect.left_center() - egui::vec2(54., 0.));
    {
        let mut frame = scan_frames(&mut review, &report);
        frame(vec![]);
        let closed = frame(vec![]);
        assert!(closed.contains_key("custom/theme/nested/file.txt"));
        assert!(closed.contains_key("custom/theme/missing.txt"));
        frame(checkbox(closed[title]));
        let selected = frame(vec![]);
        assert!(
            selected.contains_key("Ignore selected (80)"),
            "{selected:?}"
        );
        frame(click(selected[title].center()));
        let open = frame(vec![]);
        let child = open["custom/theme/file0.txt"];
        frame(click(child.left_center() - egui::vec2(28., 0.)));
        assert!(frame(vec![]).contains_key("Ignore selected (79)"));
        frame(checkbox(open[title]));
        let all = frame(vec![]);
        frame(click(all["Ignore selected (80)"].center()));
    }
    let mut restored = reload();
    let count = |review: &Review, report: &Report| {
        report.findings.iter().filter(|f| review.ignored(f)).count()
    };
    assert_eq!(count(&restored, &report), 80);
    fs::write(root.join("custom/theme/file0.txt"), "CHANGED")?;
    fs::write(root.join("custom/theme/missing.txt"), "new")?;
    let next = scan()?;
    assert_eq!(count(&restored, &next), 79);
    restored.group_files(&next, &BTreeMap::new());
    restored.tab = Tab::Allowed;
    {
        let mut frame = scan_frames(&mut restored, &next);
        frame(vec![]);
        let ignored = frame(vec![]);
        frame(checkbox(ignored["custom/theme (79 files)"]));
        let all = frame(vec![]);
        frame(click(all["Stop ignoring (79)"].center()));
    }
    assert_eq!(count(&reload(), &next), 0);
    Ok(())
}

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
                review.draw(ui, &report, &mut false, false, false, None);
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
                clicked = review.draw(ui, &report, &mut false, true, true, None);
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
