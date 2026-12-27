//! The thread that draws the side window.
//!
//! It animates all the time and may have to wait for its display, so it runs beside the thread
//! of the windows, on a graphics device of its own: neither such a wait nor configuring its
//! surface ever holds up the video.
//! See [ADR 21](../../../../adr/0021-a-viewer-and-a-side-window.md).

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::RawInput;
use parking_lot::{Condvar, Mutex};
use winit::dpi::PhysicalSize;
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

use super::canvas::{Acquired, Canvas};
use super::snapshot::Snapshot;
use super::theme;
use super::view::View;
use crate::UserEvent;
use crate::audio::microphone::{Light, Switch};
use crate::machine::QuestionId;

/// How long a frame that found nothing to draw on, as while the window is covered, waits
/// before it tries again.
const RETRY: Duration = Duration::from_millis(100);

/// The shortest time between two frames, a little less than one at 60 Hz, so that a display
/// that paces them too never skips one.
const FRAME: Duration = Duration::from_millis(14);

/// What waits for the drawing thread: the newest snapshot and size, and the input since its
/// last frame.
pub struct Inbox {
    waiting: Mutex<Waiting>,
    changed: Condvar,
}

struct Waiting {
    snapshot: Arc<Snapshot>,
    size: PhysicalSize<u32>,
    input: RawInput,
    /// What is on the screen that a click must not be meant for by mistake.
    shown: Shown,
    /// Whether the next frame may be presented, which only OpenGL under Wayland withholds.
    permission: Permission,
    /// Whether anything changed since the thread last looked.
    changed: bool,
    close: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Shown {
    question: Option<QuestionId>,
    /// Whose switch, and what a click on it does.
    microphone: (Switch, Light),
}

/// Whether the next frame may be presented, where the compositor has to ask for it first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    Granted,
    /// A frame was presented, and winit may have chosen a redraw before that.
    Presented,
    /// The next redraw is one that winit withheld until the compositor asked for another frame.
    Requested,
}

impl Inbox {
    pub fn new(snapshot: Snapshot, size: PhysicalSize<u32>) -> Self {
        Self {
            waiting: Mutex::new(Waiting {
                snapshot: Arc::new(snapshot),
                size,
                input: RawInput::default(),
                shown: Shown::default(),
                permission: Permission::Granted,
                changed: true,
                close: false,
            }),
            changed: Condvar::new(),
        }
    }

    pub fn put_snapshot(&self, snapshot: Snapshot) {
        self.change(|waiting| waiting.snapshot = Arc::new(snapshot));
    }

    pub fn put_size(&self, size: PhysicalSize<u32>) {
        self.change(|waiting| waiting.size = size);
    }

    pub fn put_input(&self, newer: RawInput) {
        self.change(|waiting| {
            waiting.input.append(newer);
            drop_stale_moves(&mut waiting.input.events);
        });
    }

    /// Takes a redraw of the window, which may permit the next frame; returns whether the event loop
    /// has to ask for another redraw.
    pub fn take_redraw(&self) -> bool {
        let mut waiting = self.waiting.lock();
        match waiting.permission {
            Permission::Granted => false,
            Permission::Presented => {
                // Winit chooses the next redraw only after this one was handled, and so after the
                // frame callback was registered.
                waiting.permission = Permission::Requested;
                true
            }
            Permission::Requested => {
                waiting.permission = Permission::Granted;
                self.changed.notify_one();
                false
            }
        }
    }

    /// Withholds the next frame until [`Self::take_redraw`] permits it.
    fn presented(&self) {
        self.waiting.lock().permission = Permission::Presented;
    }

    /// Ends the thread at its next step.
    pub fn close(&self) {
        self.change(|waiting| waiting.close = true);
    }

    fn change(&self, change: impl FnOnce(&mut Waiting)) {
        {
            let mut waiting = self.waiting.lock();
            change(&mut waiting);
            waiting.changed = true;
        }
        self.changed.notify_one();
    }

    /// Waits until the next frame is permitted, and something changes or `patience` has passed;
    /// returns the window's size, or `None` once the thread shall end.
    fn wait(&self, patience: Duration) -> Option<PhysicalSize<u32>> {
        let mut waiting = self.waiting.lock();
        while waiting.permission != Permission::Granted && !waiting.close {
            self.changed.wait(&mut waiting);
        }
        if !waiting.changed {
            // An endless wait has no deadline to compute.
            match Instant::now().checked_add(patience) {
                Some(deadline) => {
                    self.changed.wait_until(&mut waiting, deadline);
                }
                None => self.changed.wait(&mut waiting),
            }
        }
        waiting.changed = false;
        (!waiting.close).then_some(waiting.size)
    }

    /// Takes the input for the next frame, with the snapshot to show.
    ///
    /// egui decides what was pressed by where the pointer is at the end of a frame, so what
    /// follows a press or a release waits for the frame after.
    fn take(&self) -> (Arc<Snapshot>, RawInput) {
        let mut waiting = self.waiting.lock();
        let mut input = waiting.input.take();
        let button = input
            .events
            .iter()
            .position(|event| matches!(event, egui::Event::PointerButton { .. }));
        if let Some(button) = button {
            waiting.input.events = input.events.split_off(button + 1);
            waiting.changed |= !waiting.input.events.is_empty();
        }
        (Arc::clone(&waiting.snapshot), input)
    }

    /// Notes that `snapshot` is on the screen now. What was pressed before a question was there
    /// to read is no answer to it, and turns no microphone on that was on or another session's then.
    fn shown(&self, snapshot: &Snapshot) {
        let question = snapshot.machine.question.as_ref();
        let shown = Shown {
            question: question.map(|question| question.id),
            microphone: (snapshot.microphone.switch, snapshot.microphone.light),
        };
        let before = std::mem::replace(&mut self.waiting.lock().shown, shown);
        if before != shown {
            self.forget_presses();
        }
    }

    /// Drops what was pressed and scrolled since the last frame, for which the window did not
    /// show what it was meant for.
    ///
    /// egui may still wait for a release, of which the first is enough: each takes a frame.
    fn forget_presses(&self) {
        let mut released = false;
        let events = &mut self.waiting.lock().input.events;
        events.retain(|event| match event {
            egui::Event::PointerButton { pressed: true, .. }
            | egui::Event::Key { pressed: true, .. }
            | egui::Event::MouseWheel { .. }
            | egui::Event::Text(_) => false,
            egui::Event::PointerButton { pressed: false, .. } => {
                !std::mem::replace(&mut released, true)
            }
            _ => true,
        });
        drop_stale_moves(events);
    }
}

/// Keeps only the last of the pointer moves in a row.
fn drop_stale_moves(events: &mut Vec<egui::Event>) {
    events.dedup_by(|later, earlier| {
        let moves = matches!(
            (&*later, &*earlier),
            (egui::Event::PointerMoved(_), egui::Event::PointerMoved(_))
        );
        if moves {
            std::mem::swap(later, earlier);
        }
        moves
    });
}

/// What the thread needs to draw a window.
pub struct Worker {
    pub inbox: Arc<Inbox>,
    /// The window, if each frame has to wait for one of its redraws.
    pub redraws: Option<Arc<Window>>,
    pub surface: wgpu::Surface<'static>,
    pub adapter: wgpu::Adapter,
    pub runtime: tokio::runtime::Handle,
    pub proxy: EventLoopProxy<UserEvent>,
}

impl Worker {
    /// Starts the thread, which says with [`UserEvent::SideEnded`] that it has let go of the
    /// window's surface.
    pub fn spawn(self) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("side window".into())
            .spawn(move || {
                let proxy = self.proxy.clone();
                // wgpu panics on some failures, such as a surface it cannot configure.
                let drawn = std::panic::catch_unwind(AssertUnwindSafe(|| self.run()));
                let failed = match drawn {
                    Ok(Ok(())) => false,
                    Ok(Err(err)) => {
                        tracing::error!(%err, "drawing the side window failed");
                        true
                    }
                    Err(_) => true,
                };
                if proxy.send_event(UserEvent::SideEnded { failed }).is_err() {
                    tracing::debug!("the side window ended after the event loop");
                }
            })?;
        Ok(())
    }

    /// Draws until the window closes or loses its surface, which only a new window gets back.
    fn run(self) -> eyre::Result<()> {
        let Self {
            inbox,
            redraws,
            surface,
            adapter,
            runtime,
            proxy,
        } = self;
        let Some(size) = inbox.wait(Duration::ZERO) else {
            return Ok(());
        };
        let mut canvas = Canvas::create(surface, &adapter, size, &runtime)?;
        let context = egui::Context::default();
        context.set_fonts(theme::fonts());
        // The pages are laid out for the width that the window opens with.
        context.options_mut(|options| options.zoom_with_keyboard = false);
        let started = Instant::now();
        let mut view = View::new();
        let mut patience = Duration::ZERO;
        while let Some(size) = inbox.wait(patience) {
            let begun = Instant::now();
            canvas.resize(size);
            let texture = match canvas.acquire() {
                Acquired::Texture(texture) => texture,
                Acquired::NotNow => {
                    inbox.forget_presses();
                    patience = RETRY;
                    continue;
                }
                Acquired::Lost => return Ok(()),
            };
            let (snapshot, mut input) = inbox.take();
            input.time = Some(started.elapsed().as_secs_f64());
            let mut actions = Vec::new();
            let output = context.run_ui(input, |ui| {
                actions = view.show(ui, &snapshot, Instant::now());
            });
            if let Some(window) = &redraws {
                window.pre_present_notify();
            }
            patience = canvas.draw(texture, &context, output);
            if let Some(window) = &redraws {
                inbox.presented();
                window.request_redraw();
            }
            inbox.shown(&snapshot);
            for action in actions {
                if proxy.send_event(UserEvent::Side(action)).is_err() {
                    return Ok(());
                }
            }
            // Neither the animation nor input may ask for more frames.
            std::thread::sleep(FRAME.saturating_sub(begun.elapsed()));
            // Both count from where this frame began.
            patience = patience.saturating_sub(begun.elapsed());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::preview;
    use super::super::snapshot::Action;
    use super::*;
    use crate::audio::microphone::MicrophoneId;
    use crate::machine::Question;
    use egui::{Event, Modifiers, PointerButton, pos2};
    use googletest::prelude::*;

    fn inbox() -> Inbox {
        Inbox::new(
            preview::snapshot(preview::State::Normal, Instant::now()),
            PhysicalSize::new(312, 790),
        )
    }

    fn button(pos: egui::Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    /// Moves in a row collapse into the newest one, and each press and release ends a frame, so
    /// egui finds it under the pointer where it happened.
    #[gtest]
    fn a_frame_ends_with_each_press_and_release() {
        let inbox = inbox();
        let moved = |x| Event::PointerMoved(pos2(x, 0.0));
        let press = |pressed| button(pos2(2.0, 0.0), pressed);
        for event in [
            moved(1.0),
            moved(2.0),
            press(true),
            press(false),
            moved(3.0),
            moved(4.0),
        ] {
            inbox.put_input(RawInput {
                events: vec![event],
                ..RawInput::default()
            });
        }
        let frames: Vec<_> = (0..4).map(|_| inbox.take().1.events).collect();
        expect_that!(
            frames,
            elements_are![
                eq(&vec![moved(2.0), press(true)]),
                eq(&vec![press(false)]),
                eq(&vec![moved(4.0)]),
                is_empty(),
            ]
        );
    }

    /// However often a window that cannot draw is clicked, the next click waits for one frame at
    /// most.
    #[gtest]
    fn clicks_on_a_window_that_cannot_draw_leave_one_release() {
        let inbox = inbox();
        for x in [1.0, 2.0, 3.0] {
            let pos = pos2(x, 0.0);
            inbox.put_input(RawInput {
                events: vec![
                    Event::PointerMoved(pos),
                    button(pos, true),
                    button(pos, false),
                ],
                ..RawInput::default()
            });
            inbox.forget_presses();
        }
        let frames: Vec<_> = (0..3).map(|_| inbox.take().1.events).collect();
        expect_that!(
            frames,
            elements_are![
                eq(&vec![
                    Event::PointerMoved(pos2(1.0, 0.0)),
                    button(pos2(1.0, 0.0), false)
                ]),
                eq(&vec![Event::PointerMoved(pos2(3.0, 0.0))]),
                is_empty(),
            ]
        );
    }

    /// A redraw that winit chose before the frame was presented permits no other frame, only the one
    /// that the event loop asked for after it.
    #[gtest]
    fn a_redraw_under_way_permits_no_frame() {
        let inbox = inbox();
        let permission = || inbox.waiting.lock().permission;

        // A redraw that nobody waits for
        expect_that!(inbox.take_redraw(), eq(false));
        expect_that!(permission(), eq(Permission::Granted));

        // Under way as the frame was presented
        inbox.presented();
        expect_that!(inbox.take_redraw(), eq(true));
        expect_that!(permission(), eq(Permission::Requested));

        // Asked for by the event loop
        expect_that!(inbox.take_redraw(), eq(false));
        assert_that!(permission(), eq(Permission::Granted));

        // The next frame has the size the window got meanwhile
        let size = PhysicalSize::new(624, 1580);
        inbox.put_size(size);
        expect_that!(inbox.wait(Duration::MAX), some(eq(size)));
        expect_that!(permission(), eq(Permission::Granted));
    }

    /// Closing the window ends the thread's wait for either of the two redraws.
    #[gtest]
    fn closing_needs_no_redraw() {
        for permission in [Permission::Presented, Permission::Requested] {
            let inbox = inbox();
            inbox.waiting.lock().permission = permission;
            inbox.close();
            expect_that!(inbox.wait(Duration::MAX), none());
        }
    }

    /// The window as the thread draws it, without a display.
    struct Drawn {
        inbox: Inbox,
        context: egui::Context,
        view: View,
    }

    impl Drawn {
        fn new() -> Self {
            let context = egui::Context::default();
            context.set_fonts(theme::fonts());
            Self {
                inbox: inbox(),
                context,
                view: View::new(),
            }
        }

        fn ask(&self, id: u64) {
            let mut snapshot = preview::snapshot(preview::State::Normal, Instant::now());
            snapshot.machine.question = Some(Question {
                id: QuestionId(id),
                title: "Force off the machine?".into(),
                text: "Unsaved work on it is lost.".into(),
                verb: "Force Off".into(),
            });
            self.inbox.put_snapshot(snapshot);
        }

        /// Shows a session with a microphone.
        fn offer_microphone(&self, id: u64, light: Light) {
            let mut snapshot = preview::snapshot(preview::State::Normal, Instant::now());
            snapshot.microphone.switch = Switch::Offered(MicrophoneId(id));
            snapshot.microphone.light = light;
            self.inbox.put_snapshot(snapshot);
        }

        /// Draws until all input was used, and returns the answers given.
        fn answers(&mut self) -> Vec<(u64, bool)> {
            let answers = self
                .actions()
                .into_iter()
                .filter_map(|action| match action {
                    Action::Answer { question, send } => Some((question.0, send)),
                    _ => None,
                });
            answers.collect()
        }

        /// Draws until all input was used, and returns what it did.
        fn actions(&mut self) -> Vec<Action> {
            let mut done = Vec::new();
            for _ in 0..8 {
                let (snapshot, mut input) = self.inbox.take();
                input.screen_rect = Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(312.0, 790.0),
                ));
                let mut actions = Vec::new();
                let mut output = self.context.run_ui(input, |ui| {
                    actions = self.view.show(ui, &snapshot, Instant::now());
                });
                output.textures_delta.clear();
                self.inbox.shown(&snapshot);
                done.extend(actions);
            }
            done
        }

        fn place(&self, name: &str, id: u64) -> Option<egui::Pos2> {
            self.place_of(egui::Id::unique((name, QuestionId(id))))
        }

        fn place_of(&self, id: egui::Id) -> Option<egui::Pos2> {
            Some(self.context.read_response(id)?.rect.center())
        }

        fn input(&self, events: Vec<Event>) {
            self.inbox.put_input(RawInput {
                events,
                ..RawInput::default()
            });
        }
    }

    /// A click counts for the button it was made on, wherever the pointer went before the next
    /// frame was drawn.
    #[gtest]
    fn a_click_counts_where_it_was_made() {
        for (clicked, other, send) in [("cancel", "send", false), ("send", "cancel", true)] {
            let mut drawn = Drawn::new();
            drawn.ask(1);
            assert_that!(drawn.answers(), is_empty());
            let (Some(clicked), Some(other)) = (drawn.place(clicked, 1), drawn.place(other, 1))
            else {
                panic!("the question has two buttons");
            };
            drawn.input(vec![
                Event::PointerMoved(clicked),
                button(clicked, true),
                button(clicked, false),
                Event::PointerMoved(other),
            ]);
            expect_that!(drawn.answers(), elements_are![eq(&(1, send))]);
        }
    }

    /// Only a click made on a question that was there to read approves it.
    #[gtest]
    fn a_click_never_reaches_the_next_question() {
        let mut drawn = Drawn::new();
        drawn.ask(1);
        assert_that!(drawn.answers(), is_empty());
        let Some(send) = drawn.place("send", 1) else {
            panic!("the question has a button that sends");
        };
        drawn.input(vec![Event::PointerMoved(send), button(send, true)]);
        assert_that!(drawn.answers(), is_empty());
        drawn.ask(2);
        drawn.input(vec![button(send, false)]);
        expect_that!(drawn.answers(), is_empty());

        // The same place, clicked again and again just before the question appeared there.
        let mut drawn = Drawn::new();
        assert_that!(drawn.answers(), is_empty());
        drawn.input(vec![Event::PointerMoved(send)]);
        for _ in 0..3 {
            drawn.input(vec![button(send, true), button(send, false)]);
        }
        drawn.ask(3);
        expect_that!(drawn.answers(), is_empty());
        drawn.input(vec![button(send, true), button(send, false)]);
        expect_that!(drawn.answers(), elements_are![eq(&(3, true))]);
    }

    /// A press on the switch of a session that is gone turns on no other session's microphone, and one that
    /// was to turn it off never turns it on after it ended by itself.
    /// Neither does it where the click comes just before the change is there to see.
    #[gtest]
    fn a_click_never_turns_on_what_it_was_not_made_for() {
        let clicked = |before: (u64, Light), straddles: bool| {
            let mut drawn = Drawn::new();
            let (id, light) = before;
            drawn.offer_microphone(id, light);
            assert_that!(drawn.actions(), is_empty());
            let Some(settings) = drawn.place_of(egui::Id::unique(("tab", "Settings"))) else {
                panic!("the window has a tab for the settings");
            };
            drawn.input(vec![Event::PointerMoved(settings)]);
            drawn.input(vec![button(settings, true), button(settings, false)]);
            assert_that!(drawn.actions(), is_empty());
            // The bar that says that it is on moves the settings down.
            let place = |drawn: &Drawn, id, light| {
                let id = egui::Id::unique(("microphone", MicrophoneId(id), light == Light::On));
                let Some(place) = drawn.place_of(id) else {
                    panic!("the settings have a switch for the microphone");
                };
                place
            };
            let switch = place(&drawn, id, light);
            drawn.input(vec![Event::PointerMoved(switch), button(switch, true)]);
            if straddles {
                assert_that!(drawn.actions(), is_empty());
            }
            drawn.offer_microphone(2, Light::Off);
            let released = if straddles {
                // Where the new switch is, wherever that is.
                assert_that!(drawn.actions(), is_empty());
                place(&drawn, 2, Light::Off)
            } else {
                switch
            };
            drawn.input(vec![Event::PointerMoved(released), button(released, false)]);
            assert_that!(drawn.actions(), is_empty());

            // On the switch that is there to see, it counts.
            let switch = place(&drawn, 2, Light::Off);
            drawn.input(vec![Event::PointerMoved(switch)]);
            drawn.input(vec![button(switch, true), button(switch, false)]);
            drawn.actions()
        };
        for before in [(1, Light::Off), (1, Light::On), (2, Light::On)] {
            for straddles in [true, false] {
                let switched = matches_pattern!(Action::TurnMicrophoneOn(eq(&MicrophoneId(2))));
                expect_that!(clicked(before, straddles), elements_are![switched]);
            }
        }
    }
}
