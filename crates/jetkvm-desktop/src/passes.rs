//! When egui looks at its panels, and when that draws the viewer again.

use std::time::{Duration, Instant};

use egui::FullOutput;
use egui::epaint::ClippedShape;

/// How long egui waits at least for a pass that it wants itself.
///
/// It wants two at once after every event, and more while it scrolls smoothly.
const PACE: Duration = Duration::from_millis(8);

/// When egui gets its next pass, and whether one changed what lies over the picture.
///
/// egui wants a pass after every event, also for a pointer that only moves over the picture.
/// A draw for each would present the same picture once more, and with `Fifo` the next picture waits until
/// the display has shown that.
///
/// While a draw is awaited, no pass runs but the one of that draw.
/// So egui is never more than a pass ahead of what the user sees, and clicks.
#[derive(Default)]
pub struct Passes {
    due: Option<Instant>,
    awaits_draw: bool,
    /// What egui had over the picture at the last draw.
    shown: Vec<ClippedShape>,
}

impl Passes {
    /// Makes a pass due for input that egui got at `now`.
    pub fn on_input(&mut self, now: Instant) {
        self.due = Some(now);
    }

    /// Leaves the next pass to a draw that was asked for.
    pub fn await_draw(&mut self) {
        self.awaits_draw = true;
    }

    /// Returns when the next pass has to run without a draw, if ever.
    pub fn due(&self) -> Option<Instant> {
        self.due.filter(|_| !self.awaits_draw)
    }

    /// Takes the `output` of a pass that ran at `now` without a draw, and returns whether that has to be
    /// drawn.
    pub fn changed(&mut self, output: &FullOutput, now: Instant) -> bool {
        self.schedule(output, now);
        output.shapes != self.shown
    }

    /// Takes the `output` of a pass that ran at `now` and is drawn.
    pub fn drawn(&mut self, output: &FullOutput, now: Instant) {
        self.schedule(output, now);
        self.awaits_draw = false;
        self.shown.clone_from(&output.shapes);
    }

    /// Makes the next pass due when egui wants it: soon, after a while, as for a blinking cursor, or never.
    fn schedule(&mut self, output: &FullOutput, now: Instant) {
        let viewports = output.viewport_output.values();
        let delay = viewports.map(|viewport| viewport.repaint_delay).min();
        self.due = delay.and_then(|delay| now.checked_add(delay.max(PACE)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts;
    use egui::{Event, Modifiers, PointerButton, pos2, vec2};
    use googletest::prelude::*;

    /// The viewer's button at the top edge, with a clock that goes on by a second at each pass.
    struct Viewer {
        egui: egui::Context,
        passes: Passes,
        offered: bool,
        began: Instant,
        now: Instant,
    }

    impl Viewer {
        fn new() -> Self {
            let began = Instant::now();
            let mut viewer = Self {
                egui: egui::Context::default(),
                passes: Passes::default(),
                offered: false,
                began,
                now: began,
            };
            viewer.draw();
            viewer
        }

        fn pass(&mut self, events: Vec<Event>) -> FullOutput {
            self.now += Duration::from_secs(1);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some((self.now - self.began).as_secs_f64()),
                events,
                ..Default::default()
            };
            self.egui.run_pass(input, |context| {
                prompts::side_window_button(context, &mut self.offered);
            })
        }

        fn draw(&mut self) {
            let output = self.pass(Vec::new());
            self.passes.drawn(&output, self.now);
            output.drop_without_applying_deltas();
        }

        /// Runs the pass for `events`, and returns whether the window has to be drawn.
        fn changes_with(&mut self, events: Vec<Event>) -> bool {
            self.passes.on_input(self.now);
            assert_that!(self.passes.due(), some(eq(self.now)));
            let output = self.pass(events);
            let changed = self.passes.changed(&output, self.now);
            output.drop_without_applying_deltas();
            changed
        }
    }

    fn moved_to(x: f32, y: f32) -> Event {
        Event::PointerMoved(pos2(x, y))
    }

    fn button(x: f32, y: f32, pressed: bool) -> Event {
        Event::PointerButton {
            pos: pos2(x, y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    /// The pointer over the picture never draws the window, while the button at the top edge does as it
    /// comes and goes.
    #[test]
    fn only_a_change_over_the_picture_draws_the_window() {
        let mut viewer = Viewer::new();
        for step in 0_u8..20 {
            let place = 300.0 + f32::from(step);
            assert_that!(viewer.changes_with(vec![moved_to(place, place)]), eq(false));
        }

        // The first pass that has the button only measures it.
        viewer.changes_with(vec![moved_to(400.0, 1.0)]);
        assert_that!(viewer.changes_with(Vec::new()), eq(true));
        viewer.draw();
        assert_that!(viewer.changes_with(Vec::new()), eq(false));
        assert_that!(viewer.changes_with(vec![moved_to(400.0, 300.0)]), eq(true));
    }

    /// A press on the button that ends over the picture leaves nothing held, and a pointer that leaves
    /// right from the top edge leaves no button.
    #[test]
    fn egui_misses_nothing_that_is_not_drawn() {
        let mut viewer = Viewer::new();
        viewer.changes_with(vec![moved_to(400.0, 1.0)]);
        viewer.changes_with(vec![moved_to(400.0, 20.0), button(400.0, 20.0, true)]);
        viewer.changes_with(vec![moved_to(400.0, 300.0)]);
        assert_that!(
            viewer.changes_with(vec![button(400.0, 300.0, false)]),
            eq(false)
        );
        assert_that!(
            viewer.egui.input(|input| input.pointer.any_down()),
            eq(false)
        );

        let left = vec![moved_to(400.0, 1.0), Event::PointerGone];
        assert_that!(viewer.changes_with(left), eq(false));
    }

    /// Input waits for the draw that was asked for, whose pass takes it.
    #[test]
    fn no_pass_runs_ahead_of_an_awaited_draw() {
        let mut viewer = Viewer::new();
        viewer.passes.await_draw();
        viewer.passes.on_input(viewer.now);
        assert_that!(viewer.passes.due(), none());
        viewer.draw();
        assert_that!(viewer.changes_with(Vec::new()), eq(false));
    }

    /// The two passes that egui wants at once after every event come no sooner than the pace allows, and
    /// are the last ones.
    #[test]
    fn egui_sets_no_pace_of_its_own() {
        let mut viewer = Viewer::new();
        viewer.changes_with(vec![moved_to(300.0, 300.0)]);
        for _ in 0..2 {
            assert_that!(viewer.passes.due(), some(eq(viewer.now + PACE)));
            viewer.changes_with(Vec::new());
        }
        assert_that!(viewer.passes.due(), none());
    }
}
