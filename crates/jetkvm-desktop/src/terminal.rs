//! The guest terminal panel: the target's shell, emulated with vt100 and drawn with egui.

use std::num::NonZeroU16;

use jetkvm_desktop_client::guest::{Terminal, TerminalOutput};
use jetkvm_desktop_client::session::Session;
use tokio::sync::mpsc;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// Lines kept above the visible screen.
const SCROLLBACK_LINES: usize = 2000;

const FONT_SIZE: f32 = 13.0;

/// What the panel sends to the terminal task.
enum TerminalInput {
    Bytes(Vec<u8>),
    Resize { rows: u16, columns: u16 },
}

/// What the terminal task sends to the window.
#[derive(Debug)]
pub enum TerminalEvent {
    Bytes(Vec<u8>),
    Closed(String),
}

/// An open guest terminal and its window.
pub struct TerminalPanel {
    parser: vt100::Parser,
    input: mpsc::UnboundedSender<TerminalInput>,
    /// Why the terminal ended, once it has.
    closed: Option<String>,
}

impl TerminalPanel {
    /// Opens a terminal on the target; its output arrives as [`UserEvent::Terminal`].
    pub fn open(
        session: &Session,
        runtime: &tokio::runtime::Handle,
        proxy: &EventLoopProxy<UserEvent>,
    ) -> Self {
        let (input, input_receiver) = mpsc::unbounded_channel();
        let parser = vt100::Parser::new(
            NonZeroU16::MIN.saturating_add(23),
            NonZeroU16::MIN.saturating_add(79),
            SCROLLBACK_LINES,
        );
        let (rows, columns) = parser.screen().size();
        runtime.spawn(run(
            session.clone(),
            rows.get(),
            columns.get(),
            input_receiver,
            proxy.clone(),
        ));
        Self {
            parser,
            input,
            closed: None,
        }
    }

    pub fn on_event(&mut self, event: TerminalEvent) {
        match event {
            TerminalEvent::Bytes(bytes) => self.parser.process(&bytes),
            TerminalEvent::Closed(reason) => {
                self.closed = Some(if reason.is_empty() {
                    "the terminal ended".into()
                } else {
                    reason
                });
            }
        }
    }

    /// Draws the panel, which sends keys to the shell only while `takes_input` and it has
    /// the focus; returns `false` once the user closed it.
    pub fn show(&mut self, context: &egui::Context, takes_input: bool) -> bool {
        let mut open = true;
        egui::Window::new("Terminal")
            .open(&mut open)
            .default_size([760.0, 420.0])
            .show(context, |ui| self.contents(ui, takes_input));
        open
    }

    fn contents(&mut self, ui: &mut egui::Ui, takes_input: bool) {
        if let Some(reason) = &self.closed {
            ui.label(reason.as_str());
        }
        let font = egui::FontId::monospace(FONT_SIZE);
        let (cell_width, cell_height) =
            ui.fonts_mut(|fonts| (fonts.glyph_width(&font, 'M'), fonts.row_height(&font)));
        self.fit(ui.available_size(), cell_width, cell_height);

        let (rows, columns) = self.parser.screen().size();
        let size = egui::vec2(
            f32::from(columns.get()) * cell_width,
            f32::from(rows.get()) * cell_height,
        );
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        if response.clicked() {
            response.request_focus();
        }
        if response.has_focus() && takes_input {
            // Keep Tab, arrows and Escape for the shell instead of egui's focus movement.
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                );
            });
            let events = ui.input(|input| input.events.clone());
            for event in events {
                if let Some(bytes) = encode_event(&event) {
                    self.send(TerminalInput::Bytes(bytes));
                }
            }
        }
        self.paint(
            ui,
            rect,
            &font,
            cell_width,
            cell_height,
            response.has_focus(),
        );
    }

    /// Resizes the terminal to fill `available`.
    fn fit(&mut self, available: egui::Vec2, cell_width: f32, cell_height: f32) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the counts are clamped to small positive numbers"
        )]
        let (rows, columns) = (
            (available.y / cell_height).floor().clamp(5.0, 500.0) as u16,
            (available.x / cell_width).floor().clamp(20.0, 1000.0) as u16,
        );
        let (Some(rows), Some(columns)) = (NonZeroU16::new(rows), NonZeroU16::new(columns)) else {
            return;
        };
        if self.parser.screen().size() != (rows, columns) {
            self.parser.set_size(rows, columns);
            self.send(TerminalInput::Resize {
                rows: rows.get(),
                columns: columns.get(),
            });
        }
    }

    fn paint(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        font: &egui::FontId,
        cell_width: f32,
        cell_height: f32,
        focused: bool,
    ) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, BACKGROUND);
        let screen = self.parser.screen();
        let (rows, _) = screen.size();
        let paint_run = |run: Run, row: u16| {
            let min = egui::pos2(
                rect.left() + f32::from(run.start) * cell_width,
                rect.top() + f32::from(row) * cell_height,
            );
            if run.background != BACKGROUND {
                let size = egui::vec2(f32::from(run.cells) * cell_width, cell_height);
                painter.rect_filled(egui::Rect::from_min_size(min, size), 0.0, run.background);
            }
            // Only the blank cells a run gathered are trimmed, never a character of a cell
            // of its own, such as another kind of space.
            let text = run.text.trim_end_matches(' ');
            if !text.is_empty() {
                painter.text(
                    min,
                    egui::Align2::LEFT_TOP,
                    text,
                    font.clone(),
                    run.foreground,
                );
            }
        };
        for row in 0..rows.get() {
            for run in row_runs(screen, row) {
                paint_run(run, row);
            }
        }
        if focused && !screen.hide_cursor() {
            let (row, column) = screen.cursor_position();
            let cursor = egui::Rect::from_min_size(
                egui::pos2(
                    rect.left() + f32::from(column) * cell_width,
                    rect.top() + f32::from(row) * cell_height,
                ),
                egui::vec2(cell_width, cell_height),
            );
            painter.rect_filled(cursor, 0.0, FOREGROUND.gamma_multiply(0.6));
        }
    }

    fn send(&self, input: TerminalInput) {
        // A terminal that ended takes no more input; the panel shows why it ended.
        if self.input.send(input).is_err() {
            tracing::debug!("input for an ended terminal");
        }
    }
}

const BACKGROUND: egui::Color32 = egui::Color32::from_rgb(16, 16, 16);
const FOREGROUND: egui::Color32 = egui::Color32::from_rgb(220, 220, 220);

/// The xterm colours of indexes 0 to 15.
const BASIC_COLORS: [[u8; 3]; 16] = [
    [0, 0, 0],
    [205, 0, 0],
    [0, 205, 0],
    [205, 205, 0],
    [0, 0, 238],
    [205, 0, 205],
    [0, 205, 205],
    [229, 229, 229],
    [127, 127, 127],
    [255, 0, 0],
    [0, 255, 0],
    [255, 255, 0],
    [92, 92, 255],
    [255, 0, 255],
    [0, 255, 255],
    [255, 255, 255],
];

/// Cells of one row that share their colors, painted as one rectangle and one text.
struct Run {
    /// The column of the first cell.
    start: u16,
    cells: u16,
    foreground: egui::Color32,
    background: egui::Color32,
    /// The cells' characters, which start at the first cell.
    text: String,
    /// Whether every character is ASCII, one cell wide in the monospace font, so the next
    /// such cell may join the run and still line up with the grid.
    narrow: bool,
}

/// Groups the cells of `row` into runs, in order: neighbours of the same colors whose
/// characters are ASCII share a run, and any other character, as wide or fallback glyphs
/// are, has a run of its own at its cell.
fn row_runs(screen: &vt100::Screen, row: u16) -> Vec<Run> {
    let (_, columns) = screen.size();
    let mut runs: Vec<Run> = Vec::new();
    for column in 0..columns.get() {
        let Some(cell) = screen.cell(row, column) else {
            continue;
        };
        let (mut foreground, mut background) = (
            color(cell.fgcolor(), FOREGROUND),
            color(cell.bgcolor(), BACKGROUND),
        );
        if cell.inverse() {
            std::mem::swap(&mut foreground, &mut background);
        }
        let contents = cell.contents();
        let narrow = contents.len() <= 1 && contents.is_ascii();
        let character = contents.chars().next().unwrap_or(' ');
        match runs.last_mut() {
            Some(run)
                if narrow
                    && run.narrow
                    && run.start + run.cells == column
                    && run.foreground == foreground
                    && run.background == background =>
            {
                run.cells += 1;
                run.text.push(character);
            }
            _ => runs.push(Run {
                start: column,
                cells: 1,
                foreground,
                background,
                text: if narrow {
                    character.to_string()
                } else {
                    contents.to_owned()
                },
                narrow,
            }),
        }
    }
    runs
}

/// Returns the colour of a cell attribute, with `default` for the terminal's own.
fn color(color: vt100::Color, default: egui::Color32) -> egui::Color32 {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Rgb(red, green, blue) => egui::Color32::from_rgb(red, green, blue),
        vt100::Color::Idx(index) => {
            if let Some(&[red, green, blue]) = BASIC_COLORS.get(usize::from(index)) {
                egui::Color32::from_rgb(red, green, blue)
            } else if index >= 232 {
                // A grey ramp from 8 to 238 in steps of 10.
                let level = 8 + (index - 232) * 10;
                egui::Color32::from_gray(level)
            } else {
                // A 6x6x6 cube of the levels 0, 95, 135, 175, 215 and 255.
                let cube = index - 16;
                let level = |step: u8| if step == 0 { 0 } else { 55 + step * 40 };
                egui::Color32::from_rgb(level(cube / 36), level(cube / 6 % 6), level(cube % 6))
            }
        }
    }
}

/// Returns the bytes a terminal expects for an egui input event, if it has any.
fn encode_event(event: &egui::Event) -> Option<Vec<u8>> {
    match event {
        egui::Event::Text(text) | egui::Event::Paste(text) => Some(text.as_bytes().to_vec()),
        // egui turns the copy and cut shortcuts into events; outside macOS those are
        // Ctrl+C and Ctrl+X, which a shell needs as interrupt and its own key.
        egui::Event::Copy if !cfg!(target_os = "macos") => Some(vec![0x03]),
        egui::Event::Cut if !cfg!(target_os = "macos") => Some(vec![0x18]),
        egui::Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => encode_key(*key, *modifiers),
        _ => None,
    }
}

/// Returns the bytes of a key that produces no text, such as Enter or Ctrl+A.
fn encode_key(key: egui::Key, modifiers: egui::Modifiers) -> Option<Vec<u8>> {
    use egui::Key;
    if modifiers.ctrl {
        let name = key.name();
        if let [letter] = name.as_bytes()
            && letter.is_ascii_alphabetic()
        {
            return Some(vec![letter.to_ascii_lowercase() & 0x1f]);
        }
    }
    let sequence: &[u8] = match key {
        Key::Enter => b"\r",
        Key::Tab => b"\t",
        Key::Backspace => b"\x7f",
        Key::Escape => b"\x1b",
        Key::ArrowUp => b"\x1b[A",
        Key::ArrowDown => b"\x1b[B",
        Key::ArrowRight => b"\x1b[C",
        Key::ArrowLeft => b"\x1b[D",
        Key::Home => b"\x1b[H",
        Key::End => b"\x1b[F",
        Key::Insert => b"\x1b[2~",
        Key::Delete => b"\x1b[3~",
        Key::PageUp => b"\x1b[5~",
        Key::PageDown => b"\x1b[6~",
        _ => return None,
    };
    Some(sequence.to_vec())
}

async fn run(
    session: Session,
    rows: u16,
    columns: u16,
    mut input: mpsc::UnboundedReceiver<TerminalInput>,
    proxy: EventLoopProxy<UserEvent>,
) {
    let send = |event| {
        if proxy.send_event(UserEvent::Terminal(event)).is_err() {
            tracing::debug!("terminal output after the window closed");
        }
    };
    let mut terminal = match Terminal::open(&session, rows, columns).await {
        Ok(terminal) => terminal,
        Err(err) => {
            send(TerminalEvent::Closed(format!(
                "the terminal did not open: {err}"
            )));
            return;
        }
    };
    loop {
        tokio::select! {
            message = input.recv() => {
                // The panel closed; dropping the terminal closes its channel.
                let Some(message) = message else { return };
                let written = match message {
                    TerminalInput::Bytes(bytes) => terminal.write(&bytes).await,
                    TerminalInput::Resize { rows, columns } => terminal.resize(rows, columns).await,
                };
                if written.is_err() {
                    send(TerminalEvent::Closed(String::new()));
                    return;
                }
            }
            output = terminal.recv() => match output {
                Some(TerminalOutput::Bytes(bytes)) => send(TerminalEvent::Bytes(bytes)),
                Some(TerminalOutput::Closed(reason)) => {
                    send(TerminalEvent::Closed(reason));
                    return;
                }
                None => {
                    send(TerminalEvent::Closed(String::new()));
                    return;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Same-colored ASCII cells share a run, a color change starts one, and a wide character
    /// keeps a run of its own, so the cells after it start at their own column.
    #[test]
    fn cells_group_into_runs_that_line_up_with_the_grid() {
        let mut parser = vt100::Parser::new(NonZeroU16::MIN, NonZeroU16::MIN.saturating_add(9), 0);
        parser.process("ab\x1b[31mcd\x1b[0m\u{4e2d}e".as_bytes());
        let red = color(vt100::Color::Idx(1), FOREGROUND);

        let runs = row_runs(parser.screen(), 0);
        let summary: Vec<_> = runs
            .iter()
            .map(|run| (run.start, run.cells, run.text.as_str(), run.foreground))
            .collect();

        // The wide character takes columns 4 and 5; its continuation cell starts the next
        // run, which `e` and the blank cells after it join.
        assert_that!(
            summary,
            elements_are![
                eq(&(0, 2, "ab", FOREGROUND)),
                eq(&(2, 2, "cd", red)),
                eq(&(4, 1, "\u{4e2d}", FOREGROUND)),
                eq(&(5, 5, " e   ", FOREGROUND)),
            ]
        );
    }

    /// Keys without text map to the sequences an xterm sends.
    #[test]
    fn keys_encode_as_xterm_sequences() {
        let plain = egui::Modifiers::NONE;
        assert_that!(encode_key(egui::Key::Enter, plain), some(eq(b"\r")));
        assert_that!(encode_key(egui::Key::ArrowLeft, plain), some(eq(b"\x1b[D")));
        assert_that!(encode_key(egui::Key::A, plain), none());

        // Control letters become the C0 control codes.
        let ctrl = egui::Modifiers::CTRL;
        assert_that!(encode_key(egui::Key::C, ctrl), some(eq(&[0x03])));
        assert_that!(encode_key(egui::Key::D, ctrl), some(eq(&[0x04])));
    }

    /// The 256-colour palette's cube and grey ramp match xterm.
    #[test]
    fn indexed_colours_follow_xterm() {
        let default = egui::Color32::BLACK;
        assert_that!(
            color(vt100::Color::Idx(196), default),
            eq(egui::Color32::from_rgb(255, 0, 0))
        );
        assert_that!(
            color(vt100::Color::Idx(232), default),
            eq(egui::Color32::from_gray(8))
        );
    }
}
