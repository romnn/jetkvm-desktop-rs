//! Areas and lines, drawn from the curves of the history.

use egui::epaint::Mesh;
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2};

use super::history::{Point, SPAN};

/// How far behind the newest measurement the right edge of a graph is, in seconds.
///
/// A curve is settled only once two measurements after it are known, of which one arrives
/// about every second.
const LAG: f64 = 2.3;

/// How wide an area fades out at its edge, in points.
const FEATHER: f32 = 0.75;

/// Places a curve in `rect`, whose height stands for the values from `floor` to `top`.
pub fn place(curve: &[Point], rect: Rect, floor: f64, top: f64) -> Vec<Pos2> {
    curve
        .iter()
        .map(|point| {
            let left = 1.0 - (point.age - LAG) / SPAN.as_secs_f64();
            let up = (point.value - floor) / (top - floor);
            pos2(
                egui::lerp(rect.x_range(), narrow(left)),
                egui::lerp(rect.bottom()..=rect.top(), narrow(up)),
            )
        })
        .collect()
}

fn narrow(value: f64) -> f32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "positions on the screen need no more than f32's precision"
    )]
    let narrow = value as f32;
    narrow
}

/// Fills the area from `line` down to the bottom of `rect`, in the `color` of each height.
pub fn area(painter: &Painter, line: &[Pos2], rect: Rect, color: impl Fn(f32) -> Color32) {
    let mut mesh = Mesh::default();
    for (index, point) in (0_u32..).zip(line) {
        // One column: transparent just above the edge, the edge, and the bottom.
        let edge = point.y.clamp(rect.top(), rect.bottom());
        mesh.colored_vertex(pos2(point.x, edge - FEATHER), Color32::TRANSPARENT);
        mesh.colored_vertex(pos2(point.x, edge + FEATHER), color(edge));
        mesh.colored_vertex(pos2(point.x, rect.bottom()), color(rect.bottom()));
        if index > 0 {
            let (before, now) = (3 * (index - 1), 3 * index);
            for row in 0..2 {
                mesh.add_triangle(before + row, before + row + 1, now + row);
                mesh.add_triangle(before + row + 1, now + row, now + row + 1);
            }
        }
    }
    painter.with_clip_rect(rect).add(Shape::mesh(mesh));
}

/// Draws `line` with a soft fill below it.
pub fn line(painter: &Painter, line: Vec<Pos2>, rect: Rect, color: Color32) {
    area(painter, &line, rect, |y| {
        let up = (rect.bottom() - y) / rect.height();
        color.gamma_multiply(0.3 * up)
    });
    painter
        .with_clip_rect(rect.expand2(egui::vec2(0.0, 1.0)))
        .add(Shape::line(line, Stroke::new(1.5, color)));
}
