//! What the side window draws, on the thread of its [`Drawing`](crate::drawing::Drawing), and the input
//! that waits there.

use std::sync::Arc;
use std::time::Instant;

use egui::RawInput;
use egui::accesskit::TreeUpdate;
use parking_lot::Mutex;
use winit::window::WindowId;

use super::snapshot::{Action, Snapshot};
use super::theme;
use super::view::View;
use crate::audio::controls::Control;
#[cfg(target_os = "linux")]
use crate::clipboard::{LocalClipboard, Pastes};
use crate::drawing::{self, Frame, Gate};
use crate::machine::QuestionId;
use crate::press::Shortcuts;
use crate::{UserEvent, WindowProxy};

/// What one viewer has the window show, and what the user did there since its last frame.
pub struct Inbox {
    /// Hears what the user does.
    viewer: WindowProxy,
    /// Names the window for the viewer, which can have closed it and opened another by then.
    window: WindowId,
    waiting: Mutex<Waiting>,
    gate: Arc<Gate>,
    /// A slow reader gets the newest tree without queuing a copy per frame.
    tree: Mutex<Option<TreeUpdate>>,
}

struct Waiting {
    reader: Option<bool>,
    snapshot: Arc<Snapshot>,
    input: RawInput,
    /// What is on the screen that a click must not be meant for by mistake, once anything of the viewer is
    /// there.
    shown: Option<Shown>,
}

/// What a frame is drawn from.
struct Content {
    reader: Option<bool>,
    snapshot: Arc<Snapshot>,
    input: RawInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shown {
    question: Option<QuestionId>,
    /// Whose switch, and what a click on it does.
    microphone: Control,
    shortcuts: Shortcuts,
}

impl Inbox {
    pub fn new(snapshot: Snapshot, viewer: WindowProxy, window: WindowId, gate: Arc<Gate>) -> Self {
        Self {
            viewer,
            window,
            tree: Mutex::default(),
            waiting: Mutex::new(Waiting {
                reader: Some(gate.has_reader()),
                snapshot: Arc::new(snapshot),
                input: RawInput::default(),
                shown: None,
            }),
            gate,
        }
    }

    pub fn read(&self, enabled: bool) {
        self.waiting.lock().reader = Some(enabled);
        self.gate.set_reader(enabled);
    }

    pub fn take_tree(&self) -> Option<TreeUpdate> {
        self.tree.lock().take()
    }

    pub fn put_snapshot(&self, snapshot: Snapshot) {
        self.waiting.lock().snapshot = Arc::new(snapshot);
        self.gate.wake();
    }

    pub fn put_input(&self, newer: RawInput) {
        let input = &mut self.waiting.lock().input;
        input.append(newer);
        drop_stale_moves(&mut input.events);
    }

    /// Takes the input for the next frame, with the snapshot to show.
    ///
    /// egui decides what was pressed by where the pointer is at the end of a frame, so what
    /// follows a press or a release waits for the frame after.
    fn take(&self) -> Content {
        let mut waiting = self.waiting.lock();
        // Nobody can mean what is not there to see yet.
        if waiting.shown.is_none() {
            forget_presses(&mut waiting.input.events);
        }
        let mut input = waiting.input.take();
        let button = input
            .events
            .iter()
            .position(|event| matches!(event, egui::Event::PointerButton { .. }));
        if let Some(button) = button {
            waiting.input.events = input.events.split_off(button + 1);
            if !waiting.input.events.is_empty() {
                self.gate.wake();
            }
        }
        Content {
            reader: waiting.reader.take(),
            snapshot: Arc::clone(&waiting.snapshot),
            input,
        }
    }

    /// A queued press cannot answer a new question, start another microphone or send a new shortcut.
    fn shown(&self, snapshot: &Snapshot) {
        let question = snapshot.machine.question.as_ref();
        let shown = Some(Shown {
            question: question.map(|question| question.id),
            microphone: snapshot.audio.microphone,
            shortcuts: snapshot.shortcuts,
        });
        let mut waiting = self.waiting.lock();
        if std::mem::replace(&mut waiting.shown, shown) != shown {
            forget_presses(&mut waiting.input.events);
        }
    }

    /// Drops what was pressed and scrolled since the last frame, for which the window did not
    /// show what it was meant for.
    fn forget_presses(&self) {
        forget_presses(&mut self.waiting.lock().input.events);
    }
}

/// Drops the presses from `events`.
///
/// egui may still wait for a release, of which the first is enough: each takes a frame.
fn forget_presses(events: &mut Vec<egui::Event>) {
    let mut released = false;
    events.retain(|event| match event {
        egui::Event::PointerButton { pressed: true, .. }
        | egui::Event::Key { pressed: true, .. }
        | egui::Event::MouseWheel { .. }
        | egui::Event::AccessKitActionRequest(_)
        | egui::Event::Text(_) => false,
        egui::Event::PointerButton { pressed: false, .. } => {
            !std::mem::replace(&mut released, true)
        }
        _ => true,
    });
    drop_stale_moves(events);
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

/// Draws the window for one viewer after the other.
pub struct Artist {
    /// The one of the viewer that has the window now.
    inbox: Arc<Mutex<Arc<Inbox>>>,
    scene: Scene,
    #[cfg(target_os = "linux")]
    clipboard: Option<LocalClipboard>,
}

/// The window as one viewer has it, which leaves nothing for the next one.
struct Scene {
    inbox: Arc<Inbox>,
    context: egui::Context,
    #[cfg(target_os = "linux")]
    pastes: Pastes,
    view: View,
    started: Instant,
    /// An animation that leaves the tree unchanged need not wake the viewer.
    last_tree: Option<TreeUpdate>,
    /// Glyphs first used by a reader still have to reach the next visible frame.
    textures: egui::TexturesDelta,
    drawn: Option<Drawn>,
}

struct Drawn {
    snapshot: Arc<Snapshot>,
    actions: Vec<Action>,
    tree: Option<TreeUpdate>,
}

impl Artist {
    pub fn new(
        inbox: Arc<Mutex<Arc<Inbox>>>,
        #[cfg(target_os = "linux")] clipboard: Option<LocalClipboard>,
    ) -> Self {
        let scene = Scene::new(Arc::clone(&inbox.lock()));
        Self {
            inbox,
            scene,
            #[cfg(target_os = "linux")]
            clipboard,
        }
    }
}

impl Scene {
    fn new(inbox: Arc<Inbox>) -> Self {
        let context = egui::Context::default();
        theme::dress(&context);
        Self {
            inbox,
            context,
            #[cfg(target_os = "linux")]
            pastes: Pastes::default(),
            view: View::new(),
            started: Instant::now(),
            last_tree: None,
            textures: egui::TexturesDelta::default(),
            drawn: None,
        }
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        self.textures.clear();
    }
}

impl drawing::Artist for Artist {
    fn read(&mut self) {
        self.scene.textures = self.draw().output.textures_delta;
        self.presented();
    }

    fn draw(&mut self) -> Frame {
        let inbox = Arc::clone(&self.inbox.lock());
        if !Arc::ptr_eq(&inbox, &self.scene.inbox) {
            self.scene = Scene::new(inbox);
        }
        let Scene {
            inbox,
            context,
            #[cfg(target_os = "linux")]
            pastes,
            view,
            started,
            last_tree,
            textures,
            drawn,
        } = &mut self.scene;
        let Content {
            reader,
            snapshot,
            mut input,
        } = inbox.take();
        if let Some(enabled) = reader {
            *last_tree = None;
            if enabled {
                context.enable_accesskit();
            } else {
                context.disable_accesskit();
            }
        }
        input.time = Some(started.elapsed().as_secs_f64());
        #[cfg(target_os = "linux")]
        if let Some(clipboard) = &self.clipboard {
            let gate = Arc::clone(&inbox.gate);
            clipboard.paste_fields(pastes, context, &mut input, move || gate.wake());
        }
        let mut actions = Vec::new();
        let mut output = context.run_ui(input, |ui| {
            actions = view.show(ui, &snapshot, Instant::now());
        });
        #[cfg(target_os = "linux")]
        if let Some(clipboard) = &self.clipboard {
            clipboard.copy_field(&mut output.platform_output);
        }
        if !textures.is_empty() {
            textures.append(output.textures_delta);
            output.textures_delta = std::mem::take(textures);
        }
        *drawn = Some(Drawn {
            snapshot,
            actions,
            tree: output.platform_output.accesskit_update.take(),
        });
        Frame {
            context: context.clone(),
            output,
        }
    }

    fn presented(&mut self) {
        let Scene {
            inbox,
            drawn,
            last_tree,
            ..
        } = &mut self.scene;
        let Some(Drawn {
            snapshot,
            actions,
            tree,
        }) = drawn.take()
        else {
            return;
        };
        inbox.shown(&snapshot);
        if let Some(tree) = tree
            && last_tree.as_ref() != Some(&tree)
        {
            let update = tree.clone();
            *last_tree = Some(tree);
            if inbox.tree.lock().replace(update).is_none() {
                inbox.viewer.tell(UserEvent::SideTree(inbox.window));
            }
        }
        for action in actions {
            inbox.viewer.tell(UserEvent::Side(inbox.window, action));
        }
    }

    fn skipped(&mut self) {
        self.scene.inbox.forget_presses();
    }
}

#[cfg(test)]
mod tests {
    use super::super::snapshot::Action;
    use super::super::{HEADER, preview};
    use super::*;
    use crate::audio::controls::{By, Change};
    use crate::audio::microphone::{Light, MicrophoneId, Switch};
    use crate::machine::Question;
    use egui::{Event, Modifiers, PointerButton, pos2};
    use googletest::prelude::*;
    use winit::dpi::PhysicalSize;

    fn new_inbox() -> Inbox {
        Inbox::new(
            preview::snapshot(preview::State::Normal, Instant::now()),
            WindowProxy::new(|_| Ok(())),
            WindowId::dummy(),
            Arc::new(Gate::new(Some(PhysicalSize::new(
                312,
                834 + u32::from(HEADER),
            )))),
        )
    }

    /// Returns the inbox of a viewer that is on the screen already.
    fn inbox() -> Inbox {
        let inbox = new_inbox();
        inbox.shown(&preview::snapshot(preview::State::Normal, Instant::now()));
        inbox
    }

    #[gtest]
    fn a_reader_can_open_controls_before_the_first_visible_frame() {
        use crate::drawing::Artist as _;

        let inbox = Arc::new(new_inbox());
        let mut artist = Artist::new(
            Arc::new(Mutex::new(Arc::clone(&inbox))),
            #[cfg(target_os = "linux")]
            None,
        );
        inbox.gate.put_size(None);
        inbox.read(true);
        artist.read();
        expect_that!(inbox.take_tree(), some(anything()));

        // Reading again must not lose the font atlas of the first pass.
        artist.read();
        let mut textures = artist.draw().output.textures_delta;
        expect_that!(textures.set.is_empty(), eq(false));
        textures.clear();
    }

    #[gtest]
    fn a_reader_can_follow_the_side_window_and_change_tabs() -> googletest::Result<()> {
        use crate::drawing::Artist as _;
        use crate::measure::Part;
        use egui::accesskit::{self, Live, Role, Toggled};

        let inbox = Arc::new(new_inbox());
        let mut artist = Artist::new(
            Arc::new(Mutex::new(Arc::clone(&inbox))),
            #[cfg(target_os = "linux")]
            None,
        );
        let mut draw = |events| {
            inbox.put_input(RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(312.0, 834.0 + f32::from(HEADER)),
                )),
                events,
                ..RawInput::default()
            });
            artist.draw().output.textures_delta.clear();
            artist.presented();
            inbox.take_tree()
        };
        expect_that!(draw(vec![]), none());
        inbox.read(true);
        let now = Instant::now();
        let slow = preview::snapshot(preview::State::Slow(Part::Network), now);
        let route = slow.path.tell(slow.computer().or_fail()?);
        inbox.put_snapshot(slow);
        let tree = draw(vec![]).or_fail()?;
        let named = |tree: &TreeUpdate, role, name: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(name))
                .cloned()
        };
        named(&tree, Role::Image, &route).or_fail()?;
        let (_, tab) = named(&tree, Role::Tab, "Metrics").or_fail()?;
        expect_that!(tab.is_selected(), some(eq(true)));
        let (_, jitter) = named(&tree, Role::Button, "Network, Jitter").or_fail()?;
        expect_that!(jitter.description(), some(contains_substring("ms")));

        // The number changes while the one live message stays the same.
        let latency = |tree: &TreeUpdate| {
            tree.nodes
                .iter()
                .filter_map(|(_, node)| node.value())
                .find(|value| value.starts_with("End-to-end latency"))
                .map(str::to_owned)
        };
        let announcements = |tree: &TreeUpdate| {
            tree.nodes
                .iter()
                .filter(|(_, node)| node.live() == Some(Live::Polite))
                .map(|(id, node)| (*id, node.label().map(str::to_owned)))
                .collect::<Vec<_>>()
        };
        let mut bad = preview::snapshot(preview::State::Bad(Part::Network), now);
        bad.machine.enabled = false;
        bad.audio.microphone = Control::Denied(By::Viewer);
        inbox.put_snapshot(bad);
        let later = draw(vec![]).or_fail()?;
        expect_that!(
            latency(&tree).or_fail()?,
            not(eq(&latency(&later).or_fail()?))
        );
        expect_that!(announcements(&later), eq(&announcements(&tree)));
        let (_, status) = named(&later, Role::Status, "Slow network").or_fail()?;
        expect_that!(status.live(), some(eq(Live::Polite)));

        let click = |role, name| -> googletest::Result<Event> {
            let (id, node) = named(&later, role, name).or_fail()?;
            expect_that!(node.supports_action(accesskit::Action::Click), eq(true));
            Ok(Event::AccessKitActionRequest(accesskit::ActionRequest {
                action: accesskit::Action::Click,
                target_tree: accesskit::TreeId::ROOT,
                target_node: id,
                data: None,
            }))
        };
        let metrics = draw(vec![click(Role::Button, "Network, Loss")?]).or_fail()?;
        for name in ["Bitrate", "Round trip", "Jitter", "Loss"] {
            let (_, button) =
                named(&metrics, Role::Button, &format!("Network, {name}")).or_fail()?;
            expect_that!(button.toggled(), some(eq(Toggled::from(name == "Loss"))));
            expect_that!(button.is_selected(), none());
        }
        let settings = draw(vec![click(Role::Tab, "Settings")?]).or_fail()?;
        for name in ["Metrics", "Power", "Settings"] {
            let (_, tab) = named(&settings, Role::Tab, name).or_fail()?;
            expect_that!(tab.is_selected(), some(eq(name == "Settings")));
        }
        for (name, on) in [
            ("Audio", true),
            ("Software decoding", false),
            ("Open at launch", true),
            ("Send all keys", false),
            ("Always on top", false),
        ] {
            let (_, switch) = named(&settings, Role::Switch, name).or_fail()?;
            expect_that!(switch.toggled(), some(eq(Toggled::from(on))));
            expect_that!(switch.supports_action(accesskit::Action::Click), eq(true));
        }
        for name in ["Address", "MQTT broker"] {
            let (_, field) = named(&settings, Role::TextInput, name).or_fail()?;
            expect_that!(field.live(), none());
        }
        let (_, mic) = named(&settings, Role::Switch, "Microphone").or_fail()?;
        expect_that!(mic.is_disabled(), eq(true));
        expect_that!(mic.toggled(), some(eq(Toggled::False)));
        expect_that!(mic.supports_action(accesskit::Action::Click), eq(false));
        named(&settings, Role::ComboBox, "Scaling").or_fail()?;
        named(&settings, Role::PasswordInput, "PIN on the TV").or_fail()?;
        let power = draw(vec![click(Role::Tab, "Power")?]).or_fail()?;
        let (_, reset) = named(&power, Role::Button, "Reset").or_fail()?;
        expect_that!(reset.is_disabled(), eq(true));
        inbox.read(false);
        expect_that!(draw(vec![]), none());
        Ok(())
    }

    /// What the user presses before anything of a viewer is on the screen was not meant for it.
    #[gtest]
    fn a_viewer_takes_no_press_before_it_is_shown() {
        let inbox = new_inbox();
        let press = |x| RawInput {
            events: vec![button(pos2(x, 0.0), true), button(pos2(x, 0.0), false)],
            ..RawInput::default()
        };
        inbox.put_input(press(1.0));
        let Content {
            snapshot, input, ..
        } = inbox.take();
        expect_that!(
            input.events,
            elements_are![eq(&button(pos2(1.0, 0.0), false))]
        );
        // While the first frame is being drawn
        inbox.put_input(press(2.0));
        inbox.shown(&snapshot);
        expect_that!(
            inbox.take().input.events,
            elements_are![eq(&button(pos2(2.0, 0.0), false))]
        );
        inbox.put_input(press(3.0));
        expect_that!(
            inbox.take().input.events,
            elements_are![eq(&button(pos2(3.0, 0.0), true))]
        );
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
        let frames: Vec<_> = (0..4).map(|_| inbox.take().input.events).collect();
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
        let frames: Vec<_> = (0..3).map(|_| inbox.take().input.events).collect();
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

    /// The window as the thread draws it, without a display.
    struct Drawn {
        inbox: Inbox,
        context: egui::Context,
        view: View,
    }

    impl Drawn {
        fn new() -> Self {
            let context = egui::Context::default();
            theme::dress(&context);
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

        fn show_settings(&mut self) {
            assert_that!(self.actions(), is_empty());
            let Some(settings) = self.place_of(egui::Id::unique(("tab", "Settings"))) else {
                panic!("the window has a tab for the settings");
            };
            self.input(vec![Event::PointerMoved(settings)]);
            self.input(vec![button(settings, true), button(settings, false)]);
            let left_metrics = matches_pattern!(Action::LookAtMetrics(eq(&false)));
            assert_that!(self.actions(), elements_are![left_metrics]);
        }

        /// Shows a session with a microphone.
        fn offer_microphone(&self, id: u64, light: Light) {
            let mut snapshot = preview::snapshot(preview::State::Normal, Instant::now());
            snapshot.audio.microphone =
                Control::microphone(Switch::Offered(MicrophoneId(id)), light);
            snapshot.audio.light = light;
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
                let Content {
                    snapshot,
                    mut input,
                    ..
                } = self.inbox.take();
                input.screen_rect = Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(312.0, 834.0 + f32::from(HEADER)),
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

    #[test]
    fn metrics_only_offer_the_changes_of_this_connection() {
        let mut drawn = Drawn::new();
        let mut snapshot = preview::snapshot(preview::State::Normal, Instant::now());
        let mic = pos2(231.0, f32::from(HEADER) + 106.0);
        let sound = mic + egui::vec2(42.0, 0.0);
        let mut click = |snapshot: &Snapshot, at| {
            drawn.inbox.put_snapshot(snapshot.clone());
            drawn.actions();
            drawn.input(vec![
                Event::PointerMoved(at),
                button(at, true),
                button(at, false),
            ]);
            match drawn.actions().as_slice() {
                [Action::Audio(change)] => Some(*change),
                [] => None,
                other => panic!("unexpected actions: {other:?}"),
            }
        };
        let id = MicrophoneId::default();
        assert_eq!(click(&snapshot, mic), Some(Change::Record(id)));
        assert_eq!(click(&snapshot, sound), Some(Change::Mute(true)));

        snapshot.audio.microphone = Control::On(Change::Stop(id));
        snapshot.audio.light = Light::On;
        snapshot.audio.sound = Control::Off(Change::Mute(false));
        assert_eq!(click(&snapshot, mic), Some(Change::Stop(id)));
        assert_eq!(click(&snapshot, sound), Some(Change::Mute(false)));

        snapshot.audio.microphone = Control::Denied(By::Computer);
        snapshot.audio.light = Light::Off;
        snapshot.audio.sound = Control::Denied(By::Viewer);
        assert_eq!(click(&snapshot, mic), None);
        assert_eq!(click(&snapshot, sound), None);
    }

    #[gtest]
    fn one_click_sends_the_shortcut_on_that_row() -> googletest::Result<()> {
        let mut drawn = Drawn::new();
        drawn.show_settings();
        let snapshot = preview::snapshot(preview::State::Normal, Instant::now());
        for press in snapshot.shortcuts.presses() {
            let at = drawn.place_of(egui::Id::unique(press)).or_fail()?;
            drawn.input(vec![
                Event::PointerMoved(at),
                button(at, true),
                button(at, false),
            ]);
            expect_that!(
                drawn.actions(),
                elements_are![matches_pattern!(Action::Press(eq(&press)))]
            );
        }
        Ok(())
    }

    #[gtest]
    fn disabled_audio_switches_take_no_clicks() -> googletest::Result<()> {
        let mut drawn = Drawn::new();
        drawn.show_settings();
        let sound = drawn.place_of(egui::Id::unique("Audio")).or_fail()?;
        let change = Change::Record(MicrophoneId::default());
        let mic = drawn
            .place_of(egui::Id::unique(("Microphone", Some(change))))
            .or_fail()?;

        let mut snapshot = preview::snapshot(preview::State::Normal, Instant::now());
        snapshot.audio.sound = Control::Denied(By::Computer);
        snapshot.audio.microphone = Control::Denied(By::Viewer);
        drawn.inbox.put_snapshot(snapshot);
        drawn.actions();
        for place in [sound, mic] {
            drawn.input(vec![
                Event::PointerMoved(place),
                button(place, true),
                button(place, false),
            ]);
            assert_that!(drawn.actions(), is_empty());
        }
        Ok(())
    }

    /// A press made before the session or the microphone changes cannot start a recording afterwards.
    #[gtest]
    fn a_click_never_turns_on_what_it_was_not_made_for() {
        let clicked = |before: (u64, Light), straddles: bool, settings: bool| {
            let mut drawn = Drawn::new();
            let (id, light) = before;
            drawn.offer_microphone(id, light);
            if settings {
                drawn.show_settings();
            } else {
                assert_that!(drawn.actions(), is_empty());
            }
            let place = |drawn: &Drawn, id, light| {
                let control = Control::microphone(Switch::Offered(MicrophoneId(id)), light);
                let widget = egui::Id::unique(("Microphone", control.change()));
                drawn.place_of(widget).expect("a microphone switch")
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
                for settings in [false, true] {
                    let switched =
                        matches_pattern!(Action::Audio(eq(&Change::Record(MicrophoneId(2)))));
                    expect_that!(
                        clicked(before, straddles, settings),
                        elements_are![switched]
                    );
                }
            }
        }
    }
}
