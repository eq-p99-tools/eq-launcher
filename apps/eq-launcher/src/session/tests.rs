//! A harmless recorder simulates the game and a running standalone proxy.
use super::*;
use std::{fs, process::Command};

#[test]
fn arrow_only_offers_installed_utilities_and_keeps_the_main_action() {
    for (proxy, ninja) in [(true, true), (false, true), (true, false)] {
        let mut s = Session::default();
        s.utilities.proxy = proxy;
        s.utilities.ninja = ninja;
        let ctx = egui::Context::default();
        theme(&ctx);
        let mut frame = |events| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        crate::DEFAULT_SIZE,
                    )),
                    ..Default::default()
                },
                |ui| s.launch_ui(ui),
            );
            out.textures_delta.clear();
            out
        };
        let label = |out: &egui::FullOutput, name: &str| {
            out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == name => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        let out = frame(vec![]);
        let main = label(&out, "Launch EQ").unwrap();
        assert!(
            label(&out, "Launch Proxy").is_none() && label(&out, "Launch NinjaLooter").is_none()
        );
        let pos = main + egui::vec2(84., 0.);
        let mut events = vec![egui::Event::PointerMoved(pos)];
        events.extend([true, false].map(|pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }));
        frame(events);
        frame(vec![]);
        let open = frame(vec![]);
        assert_eq!(label(&open, "Launch Proxy").is_some(), proxy);
        assert_eq!(label(&open, "Launch NinjaLooter").is_some(), ninja);
        assert_eq!(label(&open, "Launch EQ"), Some(main));
        assert!(s.managed.is_none() && s.proxy_child.is_none() && !s.active());
    }
}

#[test]
fn paused_ma_wraps_once_and_play_verifies_the_installed_copy() {
    let mut s = Session {
        managed_client: true,
        native: Some("managed-client".into()),
        ..Session::default()
    };
    let notice = s.launch_notice().unwrap().to_owned();
    for width in [832., 640.] {
        let ctx = egui::Context::default();
        theme(&ctx);
        let mut frame = |time, events| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 58.),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let mut bar = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(ui.max_rect().shrink2(egui::vec2(24., 12.))),
                    );
                    s.launch_ui(&mut bar);
                },
            );
            out.textures_delta.clear();
            let mut messages = vec![];
            let mut button = None;
            for shape in out.shapes {
                if let egui::Shape::Text(t) = shape.shape {
                    if t.galley.text() == notice {
                        assert!(!t.galley.elided);
                        if width == 640. {
                            assert!(t.galley.rows.len() > 1);
                        }
                        messages.push(t.visual_bounding_rect());
                    } else if t.galley.text() == "Launch EQ" {
                        button = Some(t.visual_bounding_rect());
                    }
                }
            }
            let button = button.unwrap();
            assert_eq!(messages.len(), 1);
            let msg = messages[0];
            assert!(
                msg.top() >= 0. && msg.bottom() <= 58. && msg.right() < button.left(),
                "{msg:?} {button:?}"
            );
            (msg.center(), button.center())
        };
        let (hover, launch) = frame(0., vec![]);
        frame(0.2, vec![egui::Event::PointerMoved(hover)]);
        frame(1.5, vec![]);
        if width == 640. {
            let mut events = vec![egui::Event::PointerMoved(launch)];
            events.extend([true, false].map(|pressed| egui::Event::PointerButton {
                pos: launch,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }));
            frame(2., events);
        }
    }
    assert!(
        s.ma_dialog
            .as_ref()
            .is_some_and(ma_client::Dialog::is_local_launch)
    );
    s.set_downloads(Downloads::default());
    assert!(s.ma_dialog.is_some() && !s.active());
}

#[test]
fn truncated_install_path_shows_one_full_tooltip() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let path = Path::new("Games/EverQuest/Titanium/Long installation name");
    let frame = |time, events| {
        let mut out = ctx.run_ui(
            egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                ui.set_max_width(110.);
                Session::path_line(ui, path);
                if time >= 2. {
                    egui::Modal::new(egui::Id::new("download")).show(ui.ctx(), |ui| {
                        ui.label("Downloading");
                    });
                }
            },
        );
        out.textures_delta.clear();
        out
    };
    let pos = frame(0., vec![])
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t)
                if t.galley.text().contains('…') && t.galley.text().ends_with("name") =>
            {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
        .expect("the fixture must truncate the installation path");
    let _ = frame(0.1, vec![egui::Event::PointerMoved(pos)]);
    let _ = frame(1., vec![]);
    let _ = frame(1.1, vec![]);
    let shown = frame(1.2, vec![]);
    let full = shown.shapes.iter().filter(|s| {
        matches!(&s.shape, egui::Shape::Text(t) if !t.galley.elided && t.galley.text() == path.to_string_lossy())
    });
    assert_eq!(full.count(), 1);

    let _ = frame(2., vec![]);
    let _ = frame(2.5, vec![]);
    let blocked = frame(3., vec![]);
    assert!(!blocked.shapes.iter().any(|s| {
        matches!(&s.shape, egui::Shape::Text(t) if !t.galley.elided && t.galley.text() == path.to_string_lossy())
    }));
}

#[test]
fn installed_utilities_preserve_play_layout_and_have_no_login_preference() {
    if !crate::utility_setup::PROXY_SUPPORTED {
        return;
    }
    let ctx = egui::Context::default();
    theme(&ctx);
    let mut session = Session::default();
    session.downloads.proxy_listed = true;
    session.downloads.ninja_listed = true;
    session.downloads.proxy = true;
    let frame = |s: &mut Session, checked| {
        s.utilities.proxy = checked;
        s.utilities.ninja = checked;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(545.);
            assert_eq!(s.draw(ui, "Not checked", None, None), Action::Stay);
            s.launch_ui(ui);
        });
        out.textures_delta.clear();
        let find = |label: &str| {
            out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect()),
                _ => None,
            })
        };
        for obsolete in [
            "Choose proxy",
            "Use P99 Login Proxy",
            "Use proxy for login",
            "Proxy settings",
            "Advanced proxy setup",
            "Install proxy",
            "Review launch",
            "Offline zone viewer",
            "Project 1999 via proxy",
            "Set up proxy and confirm readiness",
            "Sign in to Project 1999 in the game",
            "Use this installation’s login settings",
        ] {
            assert!(find(obsolete).is_none());
        }
        [
            "Files & packs",
            "Titanium Client",
            "MA Client",
            "P99 Login Proxy",
            "Launch EQ",
        ]
        .map(|label| {
            find(label)
                .unwrap_or_else(|| panic!("Missing {label}"))
                .y_range()
        })
    };
    let before = frame(&mut session, false);
    assert_eq!(before, frame(&mut session, true));
    assert_eq!(before, frame(&mut session, false));
    assert!(session.game.is_none() && session.proxy_child.is_none());
}

#[test]
fn ma_play_shows_start_modes_and_leaves_pack_selection_to_the_client() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let mut session = Session::default();
    session.downloads.ma = true;
    session.root = "EverQuest".into();
    session.select_client("MA Client/eq-client".into());
    for managed in [true, false] {
        session.managed_client = managed;
        let size = crate::DEFAULT_SIZE;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            assert_eq!(session.draw(ui, "Not checked", None, None), Action::Stay);
            session.launch_ui(ui);
        });
        out.textures_delta.clear();
        let shows = |label: &str| {
            out.shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == label))
        };
        assert!(shows("EverQuest") && !shows("MA Client/eq-client"));
        assert!(shows("Project 1999") && shows("Offline viewer"));
        assert!(!shows("Map packs") && !shows("Graphics packs"));
        crate::tests::assert_button_visible(&out, size, "Launch EQ");
    }
}

#[test]
fn paused_downloads_preserve_the_selection_and_still_reject_missing_clients() {
    let mut session = Session::default();
    let saved = PathBuf::from("saved-client.exe");
    let downloads = Downloads {
        ma: true,
        proxy_listed: true,
        proxy: true,
        ..Downloads::default()
    };
    session.set_downloads(downloads);
    session.resume(Path::new("first"));
    assert_eq!(session.downloads, downloads);
    session.select_client(saved.clone());
    session.set_downloads(Downloads::default());
    assert!(session.launch_game().is_err());
    assert!(session.managed.is_none() && !session.active());
    assert_eq!(session.native.as_ref(), Some(&saved));
    session.set_downloads(Downloads {
        proxy: false,
        ..downloads
    });
    assert!(session.launch_notice().is_none());
    session.set_downloads(downloads);
    assert!(session.launch_notice().is_none());
    assert_eq!(session.native, Some(saved));
    session.set_downloads(Downloads::default());
    session.resume(Path::new("second"));
    assert!(session.launch_notice().is_none());
    assert_eq!(session.downloads, Downloads::default());
}

#[test]
fn install_starts_utility_setup_without_a_second_prompt() {
    if !crate::utility_setup::PROXY_SUPPORTED {
        return;
    }
    let ctx = egui::Context::default();
    theme(&ctx);
    // No selected game directory, so the worker cannot install or run anything.
    let mut session = Session::default();
    session.downloads.proxy_listed = true;
    session.downloads.proxy = true;
    let mut frame = |events| {
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                session.draw(ui, "Not checked", None, None);
            },
        )
    };
    let mut out = frame(vec![]);
    out.textures_delta.clear();
    let pos = out
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Install" => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
        .unwrap();
    let mut events = vec![egui::Event::PointerMoved(pos)];
    events.extend([true, false].map(|pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }));
    frame(events).textures_delta.clear();
    assert!(session.managed.is_some() && !session.utilities.proxy);
    assert!(
        session.managed.as_ref().unwrap().request == crate::utility_setup::Request::InstallProxy
            && !session.active()
    );
}

#[test]
fn proxy_progress_is_modal_without_changing_play_layout_or_leaking_clicks() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let mut session = Session::default();
    session.downloads.proxy_listed = true;
    session.downloads.proxy = true;
    let frame = |s: &mut Session, events| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                crate::DEFAULT_SIZE,
            )),
            events,
            ..Default::default()
        };
        let mut height = 0.;
        let mut out = ctx.run_ui(input, |ui| {
            assert_eq!(s.draw(ui, "Not yet verified", None, None), Action::Stay);
            s.launch_ui(ui);
            height = ui.min_rect().height();
        });
        out.textures_delta.clear();
        (height, out)
    };
    let rect = |out: &egui::FullOutput, label: &str| {
        out.shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("Missing {label}"))
    };
    let (height, initial) = frame(&mut session, vec![]);
    let (job, _tx) = Job::pending();
    session.managed = Some(job);
    for _ in 0..3 {
        frame(&mut session, vec![]);
    }
    let (busy_height, busy) = frame(&mut session, vec![]);
    assert_eq!(busy_height, height);
    for label in ["Files & packs", "MA Client", "P99 Login Proxy", "Launch EQ"] {
        assert_eq!(rect(&initial, label), rect(&busy, label));
    }
    assert!(ctx.memory(|m| m.top_modal_layer().is_some()));
    for label in ["Installing P99 Login Proxy", "Cancel", "1.0 / 2.0 MiB"] {
        assert!(ctx.content_rect().contains_rect(rect(&busy, label)));
    }
    frame(
        &mut session,
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(!session.managed.as_ref().unwrap().cancelled());
    // A backdrop click over Files & packs must cancel setup without navigating.
    let pos = rect(&busy, "Files & packs").center();
    let mut events = vec![egui::Event::PointerMoved(pos)];
    events.extend([true, false].map(|pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }));
    frame(&mut session, events);
    assert!(session.managed.as_ref().unwrap().cancelled());
    let (_, cancelling) = frame(&mut session, vec![]);
    rect(&cancelling, "Cancelling…");
}

#[test]
fn escape_does_not_cancel_utility_setup_or_launch_the_utility() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let (job, tx) = Job::pending();
    let mut session = Session {
        managed: Some(job),

        ..Session::default()
    };
    session.downloads.proxy_listed = true;
    session.downloads.proxy = true;
    tx.send(Ok(None)).unwrap();
    let input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    ctx.run_ui(input, |ui| {
        assert_eq!(
            session.draw(ui, "Not yet verified", None, None),
            Action::Stay
        );
    })
    .textures_delta
    .clear();
    assert!(session.utilities.proxy && session.managed.is_none());
    assert!(!session.active() && session.message.is_none());
}

#[test]
fn ma_warning_precedes_download_and_escape_keeps_current_client() {
    for (selection, action) in [
        (ClientSelection::Install, "Accept and install"),
        (ClientSelection::Managed, "Accept and use"),
        (
            ClientSelection::Local("local.exe".into(), false),
            "Accept and use",
        ),
    ] {
        assert_warning(selection, action);
    }
}

fn assert_warning(selection: ClientSelection, action: &str) {
    let ctx = egui::Context::default();
    theme(&ctx);
    let mut s = Session::default();
    s.select_ma(selection);
    let mut frame = |events| {
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                s.draw(ui, "Not checked", None, None);
            },
        )
    };
    frame(vec![]).textures_delta.clear();
    let out = frame(vec![]);
    for text in [
        action,
        "Do not assume",
        "in no way responsible",
        "characters or accounts",
    ] {
        assert!(
            out.shapes
                .iter()
                .any(|v| matches!(&v.shape,egui::Shape::Text(t) if t.galley.text().contains(text))),
            "Missing {text}"
        );
    }
    frame(vec![egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }])
    .textures_delta
    .clear();
    assert!(s.selection.is_none() && s.ma_dialog.is_none() && s.native.is_none());
    assert!(!s.active());
}

#[test]
fn automatic_update_does_not_switch_or_start_the_game() {
    let mut s = Session::default();
    let updated = PathBuf::from("new.exe");
    s.client_action(ma_client::Action::Managed(
        updated.clone(),
        ma_client::Trigger::Startup,
        None,
    ));
    assert!(s.native.is_none() && !s.active());
    s.client_action(ma_client::Action::Managed(
        "old.exe".into(),
        ma_client::Trigger::Switch,
        None,
    ));
    assert!(s.managed_client);
    s.offline = true;
    s.client_action(ma_client::Action::Managed(
        updated.clone(),
        ma_client::Trigger::Startup,
        None,
    ));
    assert!(s.offline && !s.active());
    assert_eq!(s.native, Some(updated));
}

#[test]
fn resume_shows_play_without_restoring_readiness_or_starting_a_launch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut session = Session::default();
    session.resume(root.path());
    session.resume(root.path());
    assert!(session.visible);
    assert_eq!(session.root(), root.path());
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.set_width(545.);
        assert_eq!(
            session.draw(ui, "Not checked yet", None, None),
            Action::Stay
        );
    });
    output.textures_delta.clear();
    assert!(!session.active() && session.managed.is_none() && session.proxy_child.is_none());
    assert_eq!(fs::read_dir(root.path())?.count(), 0);
    Ok(())
}

struct Fixture {
    _guard: std::sync::MutexGuard<'static, ()>,
    _temp: tempfile::TempDir,
    session: Session,
    config: PathBuf,
    proxy: PathBuf,
    client: PathBuf,
    port: u16,
}

impl Fixture {
    fn new(startup: bool) -> Result<Self> {
        let guard = crate::tests::session_process_guard();
        let port = std::net::UdpSocket::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("EQ game files");
        let portable = temp.path().join("Proxy files");
        fs::create_dir(&root)?;
        fs::create_dir(&portable)?;
        let source = temp.path().join("recorder.rs");
        fs::write(
            &source,
            r#"
use std::{env, fs::OpenOptions, io::Write};
fn main() {
    let log = env::current_exe().unwrap().with_extension("calls");
    let mut output = OpenOptions::new().create(true).append(true).open(log).unwrap();
    let cwd = env::current_dir().unwrap().canonicalize().unwrap();
    let args: Vec<_> = env::args_os().skip(1).collect();
    writeln!(output, "{}\t{:?}", cwd.display(), args).unwrap();
    if let Ok(port) = std::fs::read_to_string(env::current_exe().unwrap().with_extension("hold")) {
        let exe = env::current_exe().unwrap();
        let _socket = std::net::UdpSocket::bind(format!("127.0.0.1:{port}")).unwrap();
        std::fs::write(exe.with_extension("listening"), b"").unwrap();
        let start = std::time::Instant::now();
        while !exe.with_extension("stop").exists() && start.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
"#,
        )?;
        let client = temp.path().join("Test Rust client.exe");
        let proxy = portable.join(eq_install::proxy_install::executable_name());
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        assert!(
            Command::new(rustc)
                .arg(&source)
                .arg("-o")
                .arg(&client)
                .status()?
                .success()
        );
        fs::copy(&client, &proxy)?;
        fs::copy(&client, root.join("eqgame.exe"))?;
        fs::write(
            root.join("eqhost.txt"),
            format!("[LoginServer]\nHost=127.0.0.1:{port}\n"),
        )?;
        let session = Session {
            downloads: Downloads {
                ma: true,
                proxy_listed: true,
                proxy: true,
                ..Downloads::default()
            },
            root,
            native: None,

            ..Default::default()
        };
        let fixture = Self {
            _guard: guard,
            port,
            _temp: temp,
            session,
            config: portable.join("proxyconfig.ini"),
            proxy,
            client,
        };
        fixture.configure(startup)?;
        Ok(fixture)
    }

    fn configure(&self, startup: bool) -> Result<()> {
        fs::write(
            &self.config,
            format!(
                "[DEFAULT]\neq_directory={}\nproxy_enabled=true\nlisten_host=127.0.0.1\nlisten_port={}\nproxy_only=false\nlaunch_startup={startup}\nlaunch_admin=false\n",
                self.session.root.display(),
                self.port
            ),
        )?;
        Ok(())
    }

    fn hold(&self) -> Result<()> {
        fs::write(self.proxy.with_extension("hold"), self.port.to_string())?;
        Ok(())
    }

    fn standalone(&self) -> Result<Standalone> {
        self.hold()?;
        let child = Command::new(&self.proxy)
            .current_dir(self.proxy.parent().unwrap())
            .spawn()?;
        let process = Standalone(child, self.proxy.clone());
        wait_until_bound(&self.proxy)?;
        Ok(process)
    }
}

fn wait_until_bound(proxy: &Path) -> Result<()> {
    let start = std::time::Instant::now();
    while !proxy.with_extension("listening").exists() {
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "Recorder did not bind"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

#[test]
fn installing_a_utility_only_adds_its_launch_action() {
    use crate::utility_setup::Request;
    let mut s = Session::default();
    for request in [Request::InstallNinja(10), Request::InstallProxy] {
        let (mut job, _tx) = Job::pending();
        job.request = request;
        s.managed = Some(job);
        s.finish_utility(Ok(None));
        assert!(s.utilities.ninja);
        assert_eq!(s.utilities.proxy, request == Request::InstallProxy);
        assert!(s.managed.is_none() && s.proxy_child.is_none() && !s.active());
    }
}

#[test]
fn launching_running_ninja_keeps_tracking_the_first_process() -> Result<()> {
    if !eq_install::ninjalooter::supported() {
        return Ok(());
    }
    let mut f = Fixture::new(false)?;
    f.hold()?;
    let s = &mut f.session;
    s.utilities.ninja = true;
    let first = Command::new(&f.proxy).spawn()?;
    let pid = first.id();
    wait_until_bound(&f.proxy)?;
    let launch = crate::utility_setup::Request::LaunchNinja;
    for child in [first, Command::new(&f.client).spawn()?] {
        let (mut job, _tx) = Job::pending();
        job.request = launch;
        s.managed = Some(job);
        s.finish_utility(Ok(Some(child)));
        assert_eq!(s.ninja_child.as_ref().unwrap().id(), pid);
        assert_eq!(
            s.tool_state(&s.tool_section.entries[1]),
            ("Running", Some(launch))
        );
    }
    fs::write(f.proxy.with_extension("stop"), b"")?;
    assert!(s.ninja_child.as_mut().unwrap().wait()?.success());
    s.poll(&egui::Context::default());
    assert!(s.ninja_child.is_none());
    Ok(())
}

#[test]
fn manual_proxy_launch_never_starts_eq() -> Result<()> {
    let mut f = Fixture::new(false)?;
    f.hold()?;
    let child = Command::new(&f.proxy)
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    let s = &mut f.session;
    let (mut job, _tx) = Job::pending();
    job.request = crate::utility_setup::Request::LaunchProxy;
    s.managed = Some(job);
    s.finish_utility(Ok(Some(child)));
    wait_until_bound(&f.proxy)?;
    assert!(!s.active());
    assert!(s.proxy_child.as_ref().unwrap().stdin.is_some());
    assert!(s.proxy_child.as_mut().unwrap().try_wait()?.is_none());
    assert_eq!(s.tool_state(&s.tool_section.entries[0]), ("Running", None));
    fs::write(f.proxy.with_extension("stop"), b"")?;
    assert!(s.proxy_child.as_mut().unwrap().wait()?.success());
    s.poll(&egui::Context::default());
    assert!(s.proxy_child.is_none());
    Ok(())
}

struct Standalone(Child, PathBuf);

impl Drop for Standalone {
    fn drop(&mut self) {
        let _ = fs::write(self.1.with_extension("stop"), b"");
        let _ = self.0.wait();
    }
}

fn one_call(exe: &Path, cwd: &Path, args: &[&std::ffi::OsStr]) -> Result<()> {
    assert_eq!(
        fs::read_to_string(exe.with_extension("calls"))?,
        format!("{}\t{args:?}\n", cwd.canonicalize()?.display())
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn titanium_and_proxy_are_independent_without_an_ini() -> Result<()> {
    let mut f = Fixture::new(false)?;
    fs::remove_file(&f.config)?;
    let mut standalone = f.standalone()?;
    let s = &mut f.session;
    let original = s.root.join("eqgame.exe");
    s.utilities.proxy = true;
    assert!(!s.active());
    s.launch_game()?;
    assert!(s.active() && s.launch_game().is_err());
    assert!(s.game.as_mut().unwrap().wait()?.success());
    s.poll(&egui::Context::default());
    assert!(!s.active() && !f.config.exists());
    assert!(standalone.0.try_wait()?.is_none());
    one_call(&f.proxy, f.proxy.parent().unwrap(), &[])?;
    one_call(&original, &s.root, &["patchme".as_ref()])
}

#[test]
fn one_time_client_requires_consent_and_keeps_the_default() -> Result<()> {
    let mut f = Fixture::new(false)?;
    let s = &mut f.session;
    s.client_file = Some(f._temp.path().join("prefs/clients.json"));
    assert_eq!(s.alternate_name(), None);
    assert!(s.launch_alternate().is_err());
    assert!(s.ma_dialog.is_none() && !s.active());
    s.select_client(f.client.clone());
    s.remember(Choice::Managed);
    assert_eq!(s.alternate_name(), Some("Launch Titanium Client"));
    #[cfg(windows)]
    {
        s.offline = true;
        s.launch_alternate()?;
        assert!(s.game.as_mut().unwrap().wait()?.success());
        s.poll(&egui::Context::default());
        one_call(&s.root.join("eqgame.exe"), &s.root, &["patchme".as_ref()])?;
        assert!(s.is_ma() && s.offline);
    }
    s.native = None;
    s.offline = false;
    s.remember(Choice::Original);
    let file = s.client_file.clone().unwrap();
    let original = fs::read(&file)?;
    assert_eq!(s.alternate_name(), Some("Launch MA Client"));
    s.downloads.ma = false;
    assert_eq!(s.alternate_name(), Some("Launch MA Client"));
    // Use the recorder in place of the managed update worker's verified result.
    s.client_action(ma_client::Action::Managed(
        f.client.clone(),
        ma_client::Trigger::Launch,
        None,
    ));
    assert!(s.game.as_mut().unwrap().wait()?.success());
    s.poll(&egui::Context::default());
    assert!(!s.is_ma() && !s.managed_client);
    assert_eq!(fs::read(file)?, original);
    one_call(
        &f.client,
        &s.root,
        &["--eq-dir".as_ref(), s.root.as_os_str()],
    )
}

#[test]
fn paused_ma_uses_only_the_saved_local_executable() -> Result<()> {
    let mut f = Fixture::new(false)?;
    let s = &mut f.session;
    s.client_file = Some(f._temp.path().join("prefs/clients.json"));
    let exe = f
        ._temp
        .path()
        .join(format!("eq-client{}", std::env::consts::EXE_SUFFIX));
    fs::copy(&f.client, &exe)?;
    s.select_client(exe.clone());
    s.remember(Choice::Manual(exe.clone()));
    assert!(s.manual_saved);
    s.set_downloads(Downloads::default());
    s.offline = true;
    s.launch_game()?;
    assert!(s.game.as_mut().unwrap().wait()?.success());
    s.poll(&egui::Context::default());
    one_call(
        &exe,
        &s.root,
        &[
            "--eq-dir".as_ref(),
            s.root.as_os_str(),
            "--offline".as_ref(),
        ],
    )?;
    fs::write(&exe, b"changed")?;
    assert!(s.preview_game().is_err());
    assert!(s.ma_dialog.is_none() && !s.active());
    Ok(())
}

#[test]
fn ma_client_does_not_depend_on_a_stopped_proxy_or_its_settings() -> Result<()> {
    let mut f = Fixture::new(false)?;
    fs::remove_file(&f.config)?;
    let s = &mut f.session;
    s.utilities.proxy = true;
    s.native = Some(f.client.clone());
    s.offline = true;
    assert_eq!(
        s.preview_game()?.native_mode(),
        Some(play::NativeMode::Offline)
    );
    s.offline = false;
    let plan = s.preview_game()?;
    assert_eq!(plan.native_mode(), Some(play::NativeMode::P99));
    assert!(s.game.is_none());
    s.launch_game()?;
    assert!(s.game.as_mut().unwrap().wait()?.success());
    s.poll(&egui::Context::default());
    assert!(!s.active() && s.proxy_child.is_none());
    assert!(!f.proxy.with_extension("calls").exists());
    one_call(
        &f.client,
        &s.root,
        &["--eq-dir".as_ref(), s.root.as_os_str()],
    )
}

#[test]
fn reuse_standalone_without_relaunch_or_preference_changes() -> Result<()> {
    if !crate::utility_setup::PROXY_SUPPORTED {
        return Ok(());
    }
    let mut f = Fixture::new(true)?;
    let ini = fs::read(&f.config)?;
    let mut standalone = f.standalone()?;
    let s = &mut f.session;
    s.native = Some(f.client.clone());
    assert!(eq_install::sso::detected()?);
    s.utilities.proxy = true;
    assert_eq!(s.preview_game()?.native_mode(), Some(play::NativeMode::P99));
    s.launch_game()?;
    assert!(s.launch_game().is_err());
    assert!(s.game.as_mut().unwrap().wait()?.success());
    s.poll(&egui::Context::default());
    assert!(s.proxy_child.is_none() && s.managed.is_none());
    assert!(standalone.0.try_wait()?.is_none());
    one_call(
        &f.client,
        &s.root,
        &["--eq-dir".as_ref(), s.root.as_os_str()],
    )?;
    drop(std::mem::take(s));
    assert!(standalone.0.try_wait()?.is_none());
    assert_eq!(fs::read(f.config)?, ini);
    one_call(&f.proxy, f.proxy.parent().unwrap(), &[])
}

#[test]
fn titanium_selection_does_not_require_an_installed_game() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut session = Session {
        root: root.path().to_owned(),
        native: Some(root.path().join("ma")),
        offline: true,
        ..Session::default()
    };
    session.select_titanium();
    assert!(!session.is_ma() && !session.offline && session.message.is_none());
    Ok(())
}
