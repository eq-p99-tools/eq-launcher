//! Original vector artwork, drawn in logical pixels at the window's scale.
use crate::view::{GOLD, INK};
use eframe::egui::{self, Color32 as Color, Painter, Pos2, Rect, Shape, Stroke, Ui, vec2};

fn triangle(p: &Painter, a: Pos2, b: Pos2, c: Pos2, fill: Color) {
    p.add(Shape::convex_polygon(vec![a, b, c], fill, Stroke::NONE));
}

fn compass(p: &Painter, at: Pos2, r: f32) {
    let bronze = Color::from_rgb(178, 132, 73);
    let light = Color::from_rgb(255, 232, 175);
    p.circle_stroke(at, r * 0.73, Stroke::new(1., bronze));
    for i in 0..8 {
        let v = egui::Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
        let tip = at + v * r * if i % 2 == 0 { 1. } else { 0.58 };
        let offset = v.rot90() * r * 0.15;
        triangle(p, tip, at, at + offset, light);
        triangle(p, tip, at, at - offset, bronze);
    }
    p.circle_filled(at, r * 0.15, INK);
    p.circle_filled(at, r * 0.08, GOLD);
}

// Distant hills run the full width. Keep the moon and the citadel together
// at the right edge when resizing, leaving space on the left for the title.
fn landscape(p: &Painter, rect: Rect) {
    let w = rect.width();
    let at = |x, y| rect.left_top() + vec2(x, y);
    let color = Color::from_rgb;
    let mut sky = egui::Mesh::default();
    for (y, left, right) in [
        (0., color(14, 25, 40), color(24, 52, 81)),
        (106., color(21, 39, 56), color(96, 165, 183)),
    ] {
        sky.colored_vertex(at(0., y), left);
        sky.colored_vertex(at(w, y), right);
    }
    sky.add_triangle(0, 1, 2);
    sky.add_triangle(1, 2, 3);
    p.add(sky);
    for i in 0..75 {
        let star = at(
            w * ((i * 53) % 89) as f32 / 89.,
            5. + ((i * i * 13) % 75) as f32,
        );
        p.circle_filled(
            star,
            if i % 9 == 0 { 1. } else { 0.6 },
            Color::from_white_alpha(60 + (i * 43 % 145) as u8),
        );
    }
    let moon = at(w - 158., 52.);
    for radius in [72., 56., 44., 36., 30.] {
        p.circle_filled(
            moon,
            radius,
            Color::from_rgba_unmultiplied(202, 240, 255, 14),
        );
    }
    p.circle_filled(moon, 25., color(245, 231, 192));
    for (layer, fill) in [
        color(49, 85, 110),
        color(30, 59, 80),
        color(17, 36, 52),
        INK,
    ]
    .into_iter()
    .enumerate()
    {
        let ridge = |x: f32| {
            let t = x + layer as f32 * 95.;
            82. + layer as f32 * 13.
                + (t / 51.).sin() * 12.
                + (t / 18.).cos() * 5.
                + (t * 0.77).cos() * 1.6
        };
        // A strip of triangles follows the skyline without assuming convexity.
        let mut strip = egui::Mesh::default();
        for i in 0..=(w / 3.).ceil() as u32 {
            let x = i as f32 * 3.;
            let y = ridge(x);
            strip.colored_vertex(at(w - x, y), fill);
            strip.colored_vertex(at(w - x, rect.height()), fill);
            if i > 0 {
                let k = i * 2;
                strip.add_triangle(k - 2, k - 1, k);
                strip.add_triangle(k - 1, k, k + 1);
            }
            if layer >= 2 && i % 2 == 0 {
                let h = (i * 37 % 17) as f32 + 4.;
                triangle(
                    p,
                    at(w - x - 4., y + 5.),
                    at(w - x, y - h),
                    at(w - x + 4., y + 5.),
                    fill,
                );
            }
        }
        p.add(strip);
        if layer == 1 {
            let stone = color(19, 39, 56);
            for (x, top, r) in [
                (125., 66., 5.),
                (110., 55., 8.),
                (98., 64., 8.),
                (88., 39., 8.),
                (76., 60., 7.),
                (61., 52., 6.),
                (49., 70., 6.),
            ] {
                let roof = at(w - x, top);
                p.rect_filled(
                    Rect::from_min_max(roof - vec2(r, 0.), at(w - x + r, 110.)),
                    0.,
                    stone,
                );
                triangle(
                    p,
                    roof - vec2(r + 2., 0.),
                    roof - vec2(0., r * 2.7),
                    roof + vec2(r + 2., 0.),
                    stone,
                );
                p.line_segment(
                    [roof + vec2(0., 4.), roof + vec2(0., 7.)],
                    Stroke::new(1.5, GOLD),
                );
            }
        }
    }
}

pub const SCENIC_HEIGHT: f32 = 138.;

pub fn height(scenic: bool) -> f32 {
    if scenic { SCENIC_HEIGHT } else { 60. }
}

pub fn banner(ui: &mut Ui, home: bool) {
    let height = height(home);
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    let p = ui.painter_at(rect);
    if home {
        landscape(&p, rect);
    } else {
        p.rect_filled(rect, 0., crate::view::PANEL);
    }
    let center = rect.left_center();
    let (offset, radius, size) = if home {
        (57., 32., 32.)
    } else {
        (37., 19., 21.)
    };
    compass(&p, center + vec2(offset, 0.), radius);
    let text = center + vec2(offset + radius + 14., 0.);
    p.text(
        text,
        egui::Align2::LEFT_CENTER,
        "EQ Launcher",
        egui::FontId::proportional(size),
        Color::from_rgb(250, 242, 221),
    );
    p.hline(
        rect.x_range(),
        rect.bottom() - 1.,
        Stroke::new(1., Color::from_rgb(101, 86, 62)),
    );
}

pub enum Icon {
    Play,
    Disc,
    Check,
}

pub fn icon(ui: &mut Ui, icon: Icon) {
    let (rect, _) = ui.allocate_exact_size(vec2(46., 46.), egui::Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let line = Stroke::new(1.8, GOLD);
    p.circle_filled(c, 22., INK);
    p.circle_stroke(c, 22., Stroke::new(1., Color::from_rgb(92, 84, 69)));
    match icon {
        Icon::Play => triangle(
            p,
            c + vec2(-5., -10.),
            c + vec2(10., 0.),
            c + vec2(-5., 10.),
            GOLD,
        ),
        Icon::Disc => {
            p.circle_stroke(c, 12., line);
            p.circle_stroke(c, 3., line);
            for v in [-1., 1.] {
                p.line_segment([c + vec2(4., -4.) * v, c + vec2(7., -7.) * v], line);
            }
        }
        Icon::Check => {
            p.rect_stroke(
                Rect::from_center_size(c, vec2(18., 22.)),
                3,
                line,
                egui::StrokeKind::Middle,
            );
            p.add(Shape::line(
                vec![c + vec2(-5., 0.), c + vec2(-1., 4.), c + vec2(5., -4.)],
                line,
            ));
        }
    }
}
