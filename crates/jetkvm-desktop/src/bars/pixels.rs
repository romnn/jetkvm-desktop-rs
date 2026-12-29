//! Draw the bars on the CPU so a change needs no GPU work beyond putting the image beside the video.
//! egui supplies the glyphs at their final size and tiny-skia draws the lines and rectangles.

use egui::epaint::{RoundedRect, tessellator};
use egui::{Color32, ColorImage, Galley, Pos2, Rect, Vec2};
use tiny_skia::{FillRule, Paint, PathBuilder, PixmapMut, Stroke, Transform};

use super::sheet::{Form, Mark};

/// Returns just the pixels the marks inside `bar` occupy, clipped to `bar`.
pub fn draw(
    marks: &[(Mark, Color32)],
    atlas: &ColorImage,
    bar: Rect,
    scale: f32,
) -> Option<(Rect, ColorImage)> {
    let clip = (bar * scale).round();
    let mut drawn = Vec::new();
    let mut occupied = Rect::NOTHING;
    for entry @ (mark, _) in marks {
        let area = bounds(mark);
        if !area.is_positive() {
            continue;
        }
        let area = area.expand(1.0) * scale;
        let area = Rect::from_min_max(area.min.floor(), area.max.ceil());
        if area.intersect(clip).is_positive() {
            occupied = occupied.union(area);
            drawn.push(entry);
        }
    }
    let pixels = occupied.intersect(clip);
    if !pixels.is_positive() {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a rectangle of whole pixels within the surface"
    )]
    let [width, height] = [pixels.width() as u32, pixels.height() as u32];
    let mut image = ColorImage::filled([width as usize, height as usize], Color32::BLACK);
    for (mark, color) in drawn {
        let at = mark.at * scale - pixels.min.to_vec2();
        if let Form::Text(galley) = &mark.form {
            text(&mut image, atlas, galley, at.round(), *color);
        } else {
            let mut canvas = PixmapMut::from_bytes(image.as_raw_mut(), width, height)?;
            let transform = Transform::from_scale(scale, scale).post_translate(at.x, at.y);
            path(&mut canvas, &mark.form, transform, *color);
        }
    }
    Some((pixels / scale, image))
}

pub(super) fn bounds(mark: &Mark) -> Rect {
    let local = match &mark.form {
        Form::Text(galley) => galley.mesh_bounds,
        Form::Fill(size, _) | Form::Outline(size, _) => Rect::from_min_size(Pos2::ZERO, *size),
        Form::Line { points, width, .. } => Rect::from_points(points).expand(width * 0.5),
    };
    local.translate(mark.at)
}

fn path(canvas: &mut PixmapMut<'_>, form: &Form, transform: Transform, color: Color32) {
    let mut outline = Vec::new();
    let (points, closed, width) = match form {
        Form::Text(_) => return,
        Form::Fill(size, corners) | Form::Outline(size, corners) => {
            let rect = RoundedRect::new(Rect::from_min_size(Pos2::ZERO, *size), *corners);
            let (rect, width) = if matches!(form, Form::Outline(..)) {
                (rect.shrink(0.5), 1.0)
            } else {
                (rect, 0.0)
            };
            tessellator::path::rounded_rectangle(&mut outline, rect);
            (&outline, true, width)
        }
        Form::Line {
            points,
            width,
            is_closed,
        } => (points, *is_closed, *width),
    };
    let Some((first, rest)) = points.split_first() else {
        return;
    };
    let mut path = PathBuilder::new();
    path.move_to(first.x, first.y);
    for point in rest {
        path.line_to(point.x, point.y);
    }
    if closed {
        path.close();
    }
    let Some(path) = path.finish() else { return };
    let mut paint = Paint::default();
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    paint.set_color_rgba8(r, g, b, a);
    if width > 0.0 {
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        canvas.stroke_path(&path, &paint, &stroke, transform, None);
    } else {
        canvas.fill_path(&path, &paint, FillRule::Winding, transform, None);
    }
}

fn text(image: &mut ColorImage, atlas: &ColorImage, galley: &Galley, at: Vec2, color: Color32) {
    for row in &galley.rows {
        for glyph in &row.glyphs {
            let uv = glyph.uv_rect;
            let [left, top] = uv.min;
            let [right, bottom] = uv.max;
            let offset = row.pos.to_vec2() + glyph.pos.to_vec2() + uv.offset;
            let origin = at + (offset * galley.pixels_per_point).round();
            #[expect(
                clippy::cast_possible_truncation,
                reason = "whole pixels relative to the image"
            )]
            let [x, y] = [origin.x as i32, origin.y as i32];
            for (v, y) in (top..bottom).zip(y..) {
                for (u, x) in (left..right).zip(x..) {
                    let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
                        continue;
                    };
                    if x < image.width() && y < image.height() {
                        let sample = atlas[(usize::from(u), usize::from(v))];
                        let ink = if glyph.is_color {
                            sample
                        } else {
                            color.gamma_multiply_u8(sample.a())
                        };
                        let pixel = &mut image[(x, y)];
                        *pixel = pixel.blend(ink);
                    }
                }
            }
        }
    }
}
