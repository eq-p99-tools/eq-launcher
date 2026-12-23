use crate::{DEFAULT_SIZE, Launcher, SelectionSource, view::theme};
use eframe::egui::{self, Event, FullOutput, Pos2, Rect, pos2};

fn label(out: &FullOutput, name: &str) -> Option<Rect> {
    out.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(t) if t.galley.text().starts_with(name) => Some(t.visual_bounding_rect()),
        _ => None,
    })
}

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn play_transfer_limits_stay_open_across_gap_until_outside_click() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    for field in ["Download", "Upload", "Max torrent connections"] {
        let mut app = Launcher::new()?;
        app.select_game(root.path(), SelectionSource::Resume)?;
        let ctx = egui::Context::default();
        theme(&ctx);
        ctx.all_styles_mut(|style| style.animation_time = 0.);
        let mut frame = |events| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, DEFAULT_SIZE)),
                    events,
                    ..Default::default()
                },
                |ui| app.draw(ui),
            );
            out.textures_delta.clear();
            out
        };

        let more = label(&frame(vec![]), "More").unwrap().center();
        frame(vec![Event::PointerMoved(more), button(more, true)]);
        frame(vec![button(more, false)]);
        let row = label(&frame(vec![]), "Transfer limits").unwrap().center();
        // Merely hovering must open the submenu. Let its placement settle
        // before measuring the actual gap at this window size.
        frame(vec![Event::PointerMoved(row)]);
        frame(vec![]);
        let menu = frame(vec![]);
        let caption = label(&menu, field).expect("hover did not reveal the transfer editor");
        let target = caption.right_center() + egui::vec2(34., 0.);
        let popup = |p| {
            let layer = ctx.layer_id_at(p).unwrap();
            ctx.memory(|m| m.area_rect(layer.id)).unwrap()
        };
        let parent = popup(row);
        let child = popup(target);
        assert!(child.right() <= parent.left());
        // Take the direct route to the field, including the steeper angle
        // to the connection count now that it sits below both speeds.
        let gap_x = (child.right() + parent.left()) / 2.;
        let gap = row.lerp(target, (row.x - gap_x) / (row.x - target.x));

        // Approach the field diagonally and stop between the two popups
        // long enough for egui to forget the previous pointer velocity.
        for (start, end) in [(row, gap), (gap, target)] {
            for step in 1..=12 {
                let p = start.lerp(end, step as f32 / 12.);
                let out = frame(vec![Event::PointerMoved(p)]);
                assert!(label(&out, field).is_some(), "{field} closed at {p:?}");
            }
            for _ in 0..12 {
                let out = frame(vec![]);
                assert!(label(&out, field).is_some(), "{field} closed at {end:?}");
            }
        }
        frame(vec![button(target, true)]);
        frame(vec![button(target, false)]);
        let editing = frame(vec![]);
        assert!(label(&editing, "Transfer limits").is_some());
        assert!(label(&editing, field).is_some());
        let focused = ctx
            .memory(|m| m.focused())
            .and_then(|id| ctx.read_response(id));
        assert!(
            focused.is_some_and(|r| r.rect.contains(target)),
            "{field} did not receive focus"
        );

        let outside = pos2(8., 8.);
        frame(vec![Event::PointerMoved(outside), button(outside, true)]);
        frame(vec![button(outside, false)]);
        let closed = frame(vec![]);
        assert!(label(&closed, "Transfer limits").is_none());
        assert!(label(&closed, "Max torrent connections").is_none());
    }
    Ok(())
}
