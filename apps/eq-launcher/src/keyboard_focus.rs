use crate::view::MINT;
use eframe::egui::{Context, Event, Id, Key, StrokeKind};

/// Draw after all controls, including popups. Use the control's own layer so
/// that a dialog will still cover any focused control underneath it.
pub fn paint(ctx: &Context) {
    // Widgets may already have consumed navigation keys. Raw events preserve
    // their order, including a switch back to the mouse in the same frame.
    let change = ctx.input(|input| {
        input.raw.events.iter().rev().find_map(|event| match event {
            Event::Key {
                key: Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight,
                pressed: true,
                ..
            } => Some(true),
            Event::PointerMoved(_) | Event::PointerButton { .. } | Event::MouseWheel { .. } => {
                Some(false)
            }
            _ => None,
        })
    });
    let id = Id::new("keyboard focus visible");
    let visible = ctx.data_mut(|data| {
        let visible = data.get_temp_mut_or_default::<bool>(id);
        if let Some(change) = change {
            *visible = change;
        }
        *visible
    });
    if visible
        && let Some(focused) = ctx.memory(|memory| memory.focused())
        && let Some(response) = ctx.read_response(focused)
        && response.enabled()
        && response.has_focus()
        && response.interact_rect.is_positive()
        && ctx.memory(|memory| memory.allows_interaction(response.layer_id))
    {
        // Keep partially scrolled controls from drawing into other panels.
        ctx.layer_painter(response.layer_id)
            .with_clip_rect(response.interact_rect.expand(4.))
            .rect_stroke(response.rect.expand(2.), 7, (2., MINT), StrokeKind::Outside);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::GOLD;
    use eframe::egui::{self, Modifiers, RawInput, Shape};

    fn tab() -> Event {
        Event::Key {
            key: Key::Tab,
            pressed: true,
            repeat: false,
            physical_key: None,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn ring_follows_keyboard_navigation_until_pointer_input() {
        let ctx = Context::default();
        crate::view::theme(&ctx);
        let frame = |events| {
            let mut controls = Vec::new();
            let mut output = ctx.run_ui(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    controls.clear();
                    ui.add_space(10.);
                    controls.push(ui.add(egui::Button::new("Launch EQ").fill(GOLD)).rect);
                    let mut include = false;
                    controls.push(ui.checkbox(&mut include, "Include modified files").rect);
                    paint(ui.ctx());
                },
            );
            output.textures_delta.clear();
            output.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Rect(rect) if rect.stroke.color == MINT => {
                    controls.iter().position(|r| r.expand(2.) == rect.rect)
                }
                _ => None,
            })
        };
        assert_eq!(frame(vec![]), None);
        assert_eq!(frame(vec![tab()]), Some(0));
        assert_eq!(frame(vec![]), Some(0));
        assert_eq!(frame(vec![tab()]), Some(1));
        assert_eq!(frame(vec![Event::PointerMoved(egui::pos2(2., 2.))]), None);
        assert_eq!(frame(vec![]), None);
    }

    #[test]
    fn focus_and_text_input_alone_do_not_show_a_navigation_ring() {
        let ctx = Context::default();
        ctx.run_ui(RawInput::default(), |ui| {
            ui.text_edit_singleline(&mut String::new()).request_focus();
        })
        .textures_delta
        .clear();
        let input = RawInput {
            events: vec![Event::Text("a".into())],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            assert!(ui.text_edit_singleline(&mut String::new()).has_focus());
            paint(ui.ctx());
        });
        output.textures_delta.clear();
        assert!(!output.shapes.iter().any(|shape| {
            matches!(&shape.shape, Shape::Rect(rect) if rect.stroke.color == MINT)
        }));
    }
}
