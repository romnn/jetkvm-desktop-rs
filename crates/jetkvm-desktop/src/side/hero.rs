//! Draws the README's picture of the two windows, light and dark.
//!
//! The side window draws itself, from the made-up measurements of its preview.
//! The viewer shows its target's screen, so it needs only a made-up one.
//! The title bars are plain ones of no particular system.

use std::path::Path;
use std::time::Instant;

use color_eyre::eyre;
use egui::{
    Align2, Color32, CornerRadius, Mesh, Pos2, Rect, Shape, Stroke, StrokeKind, Theme, Ui, pos2,
    vec2,
};
use indoc::indoc;
use jetkvm_desktop_offscreen::Gpu;

use super::preview::{State, draw, snapshot};
use super::theme::{Face, Palette, mix};
use super::view::{TEXT, View, write};

/// The picture's size, in points.
const SIZE: [u16; 2] = [1328, 1032];

const RADIUS: u8 = 12;
const TITLE_BAR: f32 = 34.0;

/// The height of the target's title bars and its panel.
const BAR: f32 = 30.0;

/// The size of the target's text, and the height of a line of it.
const PRINT: f32 = 18.0;
const LINE: f32 = 31.0;

const PROMPT: &str = "admin@office:~$";

const TERMINAL: &str = indoc! {"
    admin@office:~$ df -h / /home /srv
    Filesystem      Size  Used Avail Use% Mounted on
    /dev/nvme0n1p2  234G   61G  161G  28% /
    /dev/nvme0n1p3  1.6T  742G  794G  49% /home
    /dev/sda1       3.6T  2.0T  1.4T  59% /srv
    admin@office:~$ uptime -p
    up 6 weeks, 1 day, 3 hours, 12 minutes
    admin@office:~$ systemctl is-system-running
    running
    admin@office:~$
"};

/// The target's screen in one theme, in a style of its own beside the app's windows.
pub struct Desktop {
    sky: Color32,
    /// From the farthest to the nearest.
    ridges: [Color32; 3],
    panel: Color32,
    bar: Color32,
    surface: Color32,
    ink: Color32,
    quiet: Color32,
    prompt: Color32,
}

pub const LIGHT: Desktop = Desktop {
    sky: Color32::from_rgb(0xd6, 0xe5, 0xf1),
    ridges: [
        Color32::from_rgb(0xb0, 0xcb, 0xdf),
        Color32::from_rgb(0x85, 0xab, 0xc7),
        Color32::from_rgb(0x5d, 0x88, 0xa9),
    ],
    panel: Color32::from_rgb(0x2c, 0x4b, 0x63),
    bar: Color32::from_rgb(0xcd, 0xdb, 0xe6),
    surface: Color32::from_rgb(0xfa, 0xfc, 0xfd),
    ink: Color32::from_rgb(0x1f, 0x2d, 0x38),
    quiet: Color32::from_rgb(0x66, 0x78, 0x86),
    prompt: Color32::from_rgb(0x1f, 0x6d, 0xa3),
};

pub const DARK: Desktop = Desktop {
    sky: Color32::from_rgb(0x4c, 0x70, 0x8b),
    ridges: [
        Color32::from_rgb(0x3e, 0x60, 0x79),
        Color32::from_rgb(0x31, 0x4f, 0x67),
        Color32::from_rgb(0x26, 0x3f, 0x54),
    ],
    panel: Color32::from_rgb(0x1f, 0x44, 0x60),
    bar: Color32::from_rgb(0x24, 0x38, 0x48),
    surface: Color32::from_rgb(0x15, 0x21, 0x2b),
    ink: Color32::from_rgb(0xe4, 0xec, 0xf2),
    quiet: Color32::from_rgb(0x8a, 0x9c, 0xaa),
    prompt: Color32::from_rgb(0x86, 0xc0, 0xe8),
};

impl Desktop {
    pub fn show(&self, ui: &Ui, screen: Rect) {
        self.wallpaper(ui, screen);

        let panel = screen.with_max_y(screen.top() + BAR);
        ui.painter().rect_filled(panel, 0, self.panel);
        for (at, text) in [
            (panel.left_center() + vec2(16.0, 0.0), "office"),
            (panel.center() - vec2(34.0, 0.0), "Thu 10:24"),
        ] {
            print(ui, at, Face::Medium, text, Color32::WHITE);
        }

        let terminal = Rect::from_min_size(screen.min + vec2(200.0, 190.0), vec2(584.0, 376.0));
        let page = self.window(ui, terminal, "Terminal");
        let mut at = page.min + vec2(24.0, 6.0);
        let mut end = at.x;
        for line in TERMINAL.lines() {
            at.y += LINE;
            let (prompt, text) = match line.strip_prefix(PROMPT) {
                Some(text) => (PROMPT, text),
                None => ("", line),
            };
            let x = print(ui, at, Face::Number, prompt, self.prompt);
            end = print(ui, pos2(x, at.y), Face::Number, text, self.ink);
        }
        let cursor = Rect::from_center_size(pos2(end + 13.0, at.y), vec2(9.5, 20.0));
        ui.painter().rect_filled(cursor, 0, self.ink);

        // The mouse pointer
        let tip = screen.min + vec2(860.0, 520.0);
        let corners = [
            vec2(0.0, 0.0),
            vec2(0.0, 18.0),
            vec2(4.8, 13.2),
            vec2(12.6, 12.6),
        ];
        let [tip, foot, notch, side] = corners.map(|corner| tip + corner);
        let painter = ui.painter();
        // Only convex shapes can be filled.
        for half in [vec![tip, foot, notch], vec![tip, notch, side]] {
            painter.add(Shape::convex_polygon(half, Color32::BLACK, Stroke::NONE));
        }
        let outline = Stroke::new(1.4, Color32::WHITE);
        painter.add(Shape::closed_line(vec![tip, foot, notch, side], outline));
    }

    /// Paints ridges, one behind the other, whose foot has the round corners of the viewer.
    fn wallpaper(&self, ui: &Ui, screen: Rect) {
        let [far, middle, near] = self.ridges;
        let corners = CornerRadius {
            sw: RADIUS,
            se: RADIUS,
            ..CornerRadius::ZERO
        };
        ui.painter().rect_filled(screen, corners, near);
        let foot = screen.bottom() - f32::from(RADIUS);
        ui.painter()
            .rect_filled(screen.with_max_y(foot), 0, self.sky);
        for (depth, color) in [(0.0, far), (1.0, middle), (2.0, near)] {
            let mut mesh = Mesh::default();
            let mut line = Vec::new();
            for step in 0..=240_u16 {
                let share = f32::from(step) / 240.0;
                let slow = (share * (4.0 + depth) + 1.9 * depth).sin();
                let quick = (share * (9.0 + 3.0 * depth) + depth).sin();
                let height = 0.45 + 0.17 * depth + 0.07 * slow + 0.02 * quick;
                let top = screen.min + vec2(share, height) * screen.size();
                line.push(top);
                mesh.colored_vertex(top, color);
                mesh.colored_vertex(pos2(top.x, foot), color);
                if let Some(last) = u32::from(step).checked_sub(1) {
                    mesh.add_triangle(2 * last, 2 * last + 1, 2 * last + 2);
                    mesh.add_triangle(2 * last + 1, 2 * last + 2, 2 * last + 3);
                }
            }
            ui.painter().add(mesh);
            // A mesh has hard edges, and a line has smooth ones.
            ui.painter().line(line, Stroke::new(1.0, color));
        }
    }

    /// Draws a window of the target's, and returns the space below its title bar.
    fn window(&self, ui: &Ui, rect: Rect, title: &str) -> Rect {
        let painter = ui.painter();
        painter.add(shadow(24).as_shape(rect, 0));
        painter.rect_filled(rect, 0, self.surface);
        let (bar, page) = rect.split_top_bottom_at_y(rect.top() + BAR);
        painter.rect_filled(bar, 0, self.bar);
        let at = bar.left_center() + vec2(12.0, 0.0);
        print(ui, at, Face::Medium, title, self.ink);
        let button = bar.right_center() - vec2(14.0, 0.0);
        cross(ui, button, 3.0, self.quiet);
        let stroke = Stroke::new(1.0, self.quiet);
        let square = Rect::from_center_size(button - vec2(18.0, 0.0), vec2(6.0, 6.0));
        painter.rect_stroke(square, 0, stroke, StrokeKind::Middle);
        painter.hline(button.x - 39.0..=button.x - 33.0, button.y, stroke);
        page
    }
}

/// Writes `text` on the target's screen from `at` on, its middle at that height, and returns
/// where it ends.
fn print(ui: &Ui, at: Pos2, face: Face, text: &str, color: Color32) -> f32 {
    write(ui, at, Align2::LEFT_CENTER, text, face, PRINT, color).right()
}

fn cross(ui: &Ui, middle: Pos2, arm: f32, color: Color32) {
    for arm in [vec2(arm, arm), vec2(arm, -arm)] {
        ui.painter()
            .line_segment([middle - arm, middle + arm], Stroke::new(1.1, color));
    }
}

fn shadow(blur: u8) -> egui::Shadow {
    egui::Shadow {
        offset: [0, 8],
        blur,
        spread: 0,
        color: Color32::from_black_alpha(48),
    }
}

/// Draws a window of the app's with a plain title bar, and returns the space below it.
fn window(ui: &Ui, rect: Rect, title: &str, palette: &Palette) -> Rect {
    let painter = ui.painter();
    painter.add(shadow(32).as_shape(rect, RADIUS));
    painter.rect(
        rect,
        RADIUS,
        palette.surface,
        Stroke::new(1.0, mix(palette.surface, palette.ink, 0.22)),
        StrokeKind::Outside,
    );
    let (bar, page) = rect.split_top_bottom_at_y(rect.top() + TITLE_BAR);
    write(
        ui,
        bar.center(),
        Align2::CENTER_CENTER,
        title,
        Face::Medium,
        TEXT,
        palette.quiet,
    );
    let button = bar.left_center() + vec2(0.5 * TITLE_BAR, 0.0);
    cross(ui, button, 4.0, palette.quiet);
    page
}

/// Writes the README's picture to `docs/screenshots`.
#[test]
#[ignore = "draws on a GPU, for the README"]
fn draw_the_hero() -> eyre::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screenshots");
    std::fs::create_dir_all(&directory)?;
    let gpu = Gpu::new(wgpu::Features::empty())?;
    let start = Instant::now();
    let mut snapshot = snapshot(State::Normal, start);
    snapshot.tv = crate::tv::State::Off;
    let viewer = Rect::from_min_size(pos2(16.0, 118.0), vec2(1200.0, 750.0 + TITLE_BAR));
    let side = Rect::from_min_size(pos2(1000.0, 16.0), vec2(312.0, 988.0));
    for (theme, desktop, name) in [
        (Theme::Light, LIGHT, "hero-light.png"),
        (Theme::Dark, DARK, "hero.png"),
    ] {
        let palette = Palette::of(theme);
        let mut view = View::new();
        draw(
            &gpu,
            &directory.join(name),
            SIZE,
            theme,
            &[],
            |ui, elapsed| {
                let screen = window(ui, viewer, snapshot.computers.title(), &palette);
                desktop.show(ui, screen);
                let mut page = window(ui, side, super::TITLE, &palette);
                // The view has square corners, so it ends above the window's round ones.
                page.max.y -= f32::from(RADIUS);
                ui.scope_builder(egui::UiBuilder::new().max_rect(page), |ui| {
                    view.show(ui, &snapshot, start + elapsed);
                });
            },
        )?;
    }
    Ok(())
}
