//! The room beside the camera is the part of each auxiliary area above the viewer.

use egui::Rect;

/// All rectangles are in the same top-down screen coordinates, in points.
pub(super) fn areas(
    screen: Rect,
    viewer: Rect,
    top_inset: f32,
    auxiliary: [Rect; 2],
    scale: f32,
) -> Option<[Rect; 2]> {
    let bottom = screen.top() + top_inset;
    if viewer.top() < bottom || viewer.left() > screen.left() || viewer.right() < screen.right() {
        return None;
    }
    let strip = screen.with_max_y(bottom);
    let areas = auxiliary.map(|area| {
        let pixels = area.intersect(strip) * scale;
        Rect::from_min_max(pixels.min.ceil(), pixels.max.floor()) / scale
    });
    let [left, right] = areas;
    (left.right() <= right.left()
        && areas.iter().all(|area| {
            area.height() >= super::table::TEXT.line + 2.0
                && area.width() > 2.0 * super::table::SIDE
        }))
    .then_some(areas)
}

#[cfg(test)]
pub(super) const PREVIEW_SIZE: egui::Vec2 = egui::vec2(1512.0, 982.0);

#[cfg(test)]
pub(super) fn preview_areas() -> (Rect, Rect, [Rect; 2]) {
    let screen = Rect::from_min_size(egui::Pos2::ZERO, PREVIEW_SIZE);
    let strip = screen.with_max_y(37.0);
    (
        screen,
        screen.with_min_y(strip.bottom()),
        [strip.with_max_x(668.0), strip.with_min_x(844.0)],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_areas_use_the_displays_origin_and_round_inward() {
        let (screen, viewer, [left, right]) = preview_areas();
        let offset = egui::vec2(-1728.0, 80.0);
        let [left, right] = [left, right].map(|area| area.translate(offset));
        let screen = screen.translate(offset);
        let viewer = viewer.translate(offset);
        let auxiliary = [left.with_max_x(left.right() + 0.3), right.expand(0.3)];
        assert_eq!(
            areas(screen, viewer, 37.0, auxiliary, 2.0),
            Some([left, right])
        );
    }

    #[test]
    fn camera_requires_both_areas_and_a_full_width_viewer_below_them() {
        let (screen, viewer, [left, right]) = preview_areas();
        let auxiliary = [left, right];
        assert_eq!(areas(screen, viewer, 0.0, [Rect::ZERO; 2], 1.0), None);
        assert_eq!(areas(screen, screen, 37.0, auxiliary, 1.0), None);
        assert_eq!(
            areas(screen, viewer.with_max_x(756.0), 37.0, auxiliary, 1.0),
            None
        );
        assert_eq!(areas(screen, viewer, 37.0, [left, Rect::ZERO], 1.0), None);
        assert_eq!(areas(screen, viewer, 37.0, [left, left], 1.0), None);
    }
}
