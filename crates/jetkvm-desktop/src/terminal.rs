//! The guest terminal panel: the target's shell, emulated with vt100 and drawn with egui.

use std::collections::VecDeque;
use std::num::NonZeroU16;
use std::sync::Arc;

use jetkvm_desktop_client::guest::{Terminal, TerminalOutput, TerminalWriter};
use jetkvm_desktop_client::session::Session;
use parking_lot::Mutex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::AbortHandle;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

/// Lines kept above the visible screen.
const SCROLLBACK_LINES: usize = 2000;

const FONT_SIZE: f32 = 13.0;

/// The input the panel may have on its way to the shell; a paste longer than what is left
/// is refused whole.
const INPUT_BYTES: usize = 1024 * 1024;

/// The outputs one redraw feeds the emulator, so a flood of output leaves the window
/// drawing; the rest waits for the next redraw.
const OUTPUTS_PER_REDRAW: usize = 64;

/// What the panel sends to the terminal task, holding its share of [`INPUT_BYTES`] until
/// the task has sent it.
struct Input {
    kind: InputKind,
    #[expect(
        dead_code,
        reason = "held, never read: dropping the input returns its bytes to the budget"
    )]
    budget: OwnedSemaphorePermit,
}

enum InputKind {
    Bytes(Vec<u8>),
    Resize { rows: u16, columns: u16 },
}

/// The outputs the terminal task hands the panel, in order, and whether the window has
/// been woken for them.
///
/// Each output holds its share of the terminal channel's inbox until the panel has fed it to
/// the emulator, so what waits here is bounded by the channel.
#[derive(Default)]
struct Outputs {
    queue: VecDeque<TerminalOutput>,
    woken: bool,
}

impl Outputs {
    /// Queues `output`; returns whether the window needs waking for it, which it does only
    /// once until it takes what waits.
    fn push(&mut self, output: TerminalOutput) -> bool {
        self.queue.push_back(output);
        !std::mem::replace(&mut self.woken, true)
    }

    /// Takes at most `max` outputs, in order, and says whether more wait.
    fn take(&mut self, max: usize) -> (Vec<TerminalOutput>, bool) {
        self.woken = false;
        let count = self.queue.len().min(max);
        (self.queue.drain(..count).collect(), !self.queue.is_empty())
    }
}

/// An open guest terminal and its window.
pub struct TerminalPanel {
    parser: vt100::Parser,
    /// The terminal task, which the panel ends when it closes, closing the terminal's channel
    /// and letting go of the output that waits.
    task: AbortHandle,
    input: mpsc::UnboundedSender<Input>,
    input_budget: Arc<Semaphore>,
    outputs: Arc<Mutex<Outputs>>,
    /// Why the terminal ended, once it has.
    closed: Option<String>,
    /// Why the last paste was refused, until the next input goes through.
    refused: Option<&'static str>,
}

impl TerminalPanel {
    /// Opens a terminal on the target; [`UserEvent::TerminalOutput`] says when it has
    /// output for the panel.
    pub fn open(
        session: &Session,
        runtime: &tokio::runtime::Handle,
        proxy: &EventLoopProxy<UserEvent>,
    ) -> Self {
        let (input, input_receiver) = mpsc::unbounded_channel();
        let outputs = Arc::new(Mutex::new(Outputs::default()));
        let parser = vt100::Parser::new(
            NonZeroU16::MIN.saturating_add(23),
            NonZeroU16::MIN.saturating_add(79),
            SCROLLBACK_LINES,
        );
        let (rows, columns) = parser.screen().size();
        let task = runtime
            .spawn(run(
                session.clone(),
                rows.get(),
                columns.get(),
                input_receiver,
                Arc::clone(&outputs),
                proxy.clone(),
            ))
            .abort_handle();
        Self {
            parser,
            task,
            input,
            input_budget: Arc::new(Semaphore::new(INPUT_BYTES)),
            outputs,
            closed: None,
            refused: None,
        }
    }

    /// Feeds the emulator the outputs that waited, at most [`OUTPUTS_PER_REDRAW`], and asks
    /// for another redraw while more wait.
    fn take_outputs(&mut self, context: &egui::Context) {
        let (taken, more) = self.outputs.lock().take(OUTPUTS_PER_REDRAW);
        for output in taken {
            match output {
                TerminalOutput::Bytes(bytes) => self.parser.process(bytes.bytes()),
                TerminalOutput::Closed(reason) => {
                    self.closed = Some(if reason.is_empty() {
                        "the terminal ended".into()
                    } else {
                        reason
                    });
                }
            }
        }
        if more {
            context.request_repaint();
        }
    }

    /// Draws the panel, which sends keys to the shell only while `takes_input` and it has
    /// the focus; returns `false` once the user closed it.
    pub fn show(&mut self, context: &egui::Context, takes_input: bool) -> bool {
        self.take_outputs(context);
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
        } else if let Some(refused) = self.refused {
            ui.label(refused);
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
                let Some(bytes) = encode_event(&event) else {
                    continue;
                };
                if self.send(InputKind::Bytes(bytes)) {
                    self.refused = None;
                } else if matches!(event, egui::Event::Paste(_)) {
                    // A paste is queued whole or not at all, so a refused one sends the shell
                    // none of it.
                    self.refused = Some(
                        "the paste was refused: the terminal holds at most 1 MiB of input that \
                         the shell has yet to take",
                    );
                } else {
                    // A key lost before a later Enter would run another command than the one
                    // typed, so the terminal ends instead, and takes none of the keys after it.
                    self.end("the terminal ended: the shell stopped taking input");
                    break;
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
        // Resized here only once the shell gets the size too; the next redraw tries again.
        if self.parser.screen().size() != (rows, columns)
            && self.send(InputKind::Resize {
                rows: rows.get(),
                columns: columns.get(),
            })
        {
            self.parser.set_size(rows, columns);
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

    /// Queues `kind` for the shell; returns `false` when what is already on its way leaves
    /// no room for it, or the terminal ended.
    fn send(&self, kind: InputKind) -> bool {
        if self.closed.is_some() {
            return false;
        }
        let bytes = match &kind {
            InputKind::Bytes(bytes) => bytes.len(),
            InputKind::Resize { .. } => 0,
        };
        let cost = u32::try_from(bytes.max(1)).unwrap_or(u32::MAX);
        let Ok(budget) = Arc::clone(&self.input_budget).try_acquire_many_owned(cost) else {
            return false;
        };
        // A terminal that ended takes no more input; the panel shows why it ended.
        self.input.send(Input { kind, budget }).is_ok()
    }

    /// Ends the terminal for `reason`.
    fn end(&mut self, reason: &str) {
        self.task.abort();
        self.closed.get_or_insert_with(|| reason.to_owned());
    }
}

impl Drop for TerminalPanel {
    fn drop(&mut self) {
        self.task.abort();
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
    mut input: mpsc::UnboundedReceiver<Input>,
    outputs: Arc<Mutex<Outputs>>,
    proxy: EventLoopProxy<UserEvent>,
) {
    let push = |output| {
        let wake = outputs.lock().push(output);
        if wake && proxy.send_event(UserEvent::TerminalOutput).is_err() {
            tracing::debug!("terminal output after the window closed");
        }
    };
    let mut terminal = match Terminal::open(&session, rows, columns).await {
        Ok(terminal) => terminal,
        Err(err) => {
            push(TerminalOutput::Closed(format!(
                "the terminal did not open: {err}"
            )));
            return;
        }
    };
    let (writer, mut reader) = terminal.split();
    let read = async {
        loop {
            match reader.recv().await {
                Some(TerminalOutput::Bytes(bytes)) => push(TerminalOutput::Bytes(bytes)),
                Some(closed @ TerminalOutput::Closed(_)) => return push(closed),
                None => return push(TerminalOutput::Closed(String::new())),
            }
        }
    };
    // Input that cannot be sent once the terminal ended is let go, while the reader reports
    // how it ended.
    let write = async {
        while let Some(input) = input.recv().await {
            if write(&writer, &input).await.is_err() {
                tracing::debug!("input for an ended terminal");
            }
        }
    };
    // The task ends with the terminal's output; the panel ends it sooner when it closes.
    tokio::select! {
        () = read => {}
        () = write => {}
    }
}

/// Sends `input` to the shell, which holds its share of the budget until sent.
async fn write(
    writer: &TerminalWriter<'_>,
    input: &Input,
) -> Result<(), jetkvm_desktop_client::session::ChannelClosed> {
    match &input.kind {
        InputKind::Bytes(bytes) => writer.write(bytes).await,
        InputKind::Resize { rows, columns } => writer.resize(*rows, *columns).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The window is woken once for any number of outputs until it takes them, takes at most
    /// a redraw's worth in order, and is woken again for an output that comes after.
    #[test]
    fn outputs_wake_the_window_once_and_go_in_batches() {
        let mut outputs = Outputs::default();
        let ended = |index: usize| TerminalOutput::Closed(index.to_string());
        let reasons = |taken: Vec<TerminalOutput>| -> Vec<String> {
            taken
                .into_iter()
                .filter_map(|output| match output {
                    TerminalOutput::Closed(reason) => Some(reason),
                    TerminalOutput::Bytes(_) => None,
                })
                .collect()
        };

        // Only the first of three outputs wakes the window.
        let wakes: Vec<bool> = (0..3).map(|index| outputs.push(ended(index))).collect();
        assert_that!(wakes, elements_are![eq(&true), eq(&false), eq(&false)]);

        // A batch of two leaves one waiting, which the next redraw takes.
        let (taken, more) = outputs.take(2);
        assert_that!(reasons(taken), elements_are![eq("0"), eq("1")]);
        assert_that!(more, eq(true));
        let (taken, more) = outputs.take(2);
        assert_that!(reasons(taken), elements_are![eq("2")]);
        assert_that!(more, eq(false));

        // Taking cleared the wake, so the next output wakes the window again.
        assert_that!(outputs.push(ended(3)), eq(true));
    }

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
