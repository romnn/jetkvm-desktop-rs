//! Tracks which viewer owns each key press and turns scrolling into reports for the target.

use std::time::{Duration, Instant};

use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage, MouseButtons};
use winit::event::{ElementState, KeyEvent, MouseScrollDelta};
use winit::keyboard::{Key, KeyCode, NamedKey};

use crate::keymap;

const CONTROLS: [KeyCode; 2] = [KeyCode::ControlLeft, KeyCode::ControlRight];

/// How long a Mac waits for Escape before treating Control alone as a hold.
const EXIT_CHORD: Duration = Duration::from_millis(200);

/// Returns the physical key and its USB usage, if it has one.
pub fn code_and_usage(event: &KeyEvent) -> Option<(KeyCode, KeyUsage)> {
    let code = keymap::code(event.physical_key)?;
    Some((code, keymap::usage(code)?))
}

/// The shortcut as it reaches the target, after the host key mapping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PasteShortcut {
    ControlV,
    CommandV,
    ShiftInsert,
}

/// The keys held in a window and who took each press.
#[derive(Debug)]
pub struct Keys {
    /// By the usage of the key.
    held: [Held; 256],
}

/// Who took the press of a key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Held {
    /// Nobody here, so its repeats and its release are none of the viewer's business.
    #[default]
    No,
    /// Its press belongs elsewhere, even if the system calls its first repeat a press.
    Elsewhere,
    /// The viewer itself.
    Here,
    /// Sending Control as Super before Escape would tap the Windows key on the target.
    Pending(Instant),
    /// The target.
    There,
}

impl Default for Keys {
    fn default() -> Self {
        Self {
            held: [Held::No; 256],
        }
    }
}

impl Keys {
    /// Windows reports only the release of Print Screen, so ask at each handover of the keyboard.
    pub fn begin(&mut self) {
        if keymap::print_screen_is_down()
            && let Some(key) = keymap::usage(KeyCode::PrintScreen)
        {
            self.inherit(key, ElementState::Pressed);
        }
    }

    /// On X11 a synthetic press can precede a repeat without the repeat flag.
    pub fn inherit_event(&mut self, event: &KeyEvent) {
        if let Some((_, key)) = code_and_usage(event) {
            self.inherit(key, event.state);
        }
    }

    fn inherit(&mut self, key: KeyUsage, state: ElementState) {
        *self.held(key) = match state {
            ElementState::Pressed => Held::Elsewhere,
            ElementState::Released => Held::No,
        };
    }

    /// A reused window can still receive events for presses from either the old prompt or its target.
    pub fn leave(&mut self) {
        for held in &mut self.held {
            if *held != Held::No {
                *held = Held::Elsewhere;
            }
        }
    }

    /// Forgets which keys the target has, as the session with it has ended.
    pub fn end_session(&mut self) {
        for held in &mut self.held {
            if matches!(held, Held::There | Held::Pending(_)) {
                *held = Held::Elsewhere;
            }
        }
    }

    /// Returns whether this event belongs to the viewer, before a local prompt sees it.
    pub fn take(&mut self, key: KeyUsage, state: ElementState, repeats: bool) -> bool {
        let held = self.held(key);
        if *held == Held::Elsewhere {
            if state == ElementState::Released {
                *held = Held::No;
            }
            return false;
        }
        match (state, repeats) {
            (ElementState::Pressed, false) => {
                *held = Held::Here;
                true
            }
            (ElementState::Pressed, true) => *held != Held::No,
            (ElementState::Released, _) => true,
        }
    }

    /// Only an unambiguous shortcut can authorize sending a marked password.
    pub fn paste(&self, code: KeyCode, typed: &Key) -> Option<PasteShortcut> {
        // A Mac viewer swaps Control and Command when it maps keys to USB usages.
        let holds = |left, right| {
            [left, right]
                .into_iter()
                .any(|usage| self.held.get(usage) == Some(&Held::There))
        };
        let control = holds(0xE0, 0xE4);
        let shift = holds(0xE1, 0xE5);
        let alt = holds(0xE2, 0xE6);
        let command = holds(0xE3, 0xE7);
        let insert = code == KeyCode::Insert
            || (code == KeyCode::Numpad0 && *typed == Key::Named(NamedKey::Insert));
        let v = matches!(typed.as_ref(), Key::Character("v" | "V"));
        match (control, shift, alt, command) {
            (true, false, false, false) if v => Some(PasteShortcut::ControlV),
            (false, false, false, true) if v => Some(PasteShortcut::CommandV),
            (false, true, false, false) if insert => Some(PasteShortcut::ShiftInsert),
            _ => None,
        }
    }

    /// Takes Ctrl+Escape until release and returns the Control keys to release on the target.
    pub fn take_exit(
        &mut self,
        key: KeyUsage,
        state: ElementState,
        repeats: bool,
    ) -> Option<Vec<KeyUsage>> {
        use KeyCode::{AltLeft, AltRight, ShiftLeft, ShiftRight, SuperLeft, SuperRight};

        if !state.is_pressed() || repeats || Some(key) != keymap::usage(KeyCode::Escape) {
            return None;
        }
        let others = [
            ShiftLeft, ShiftRight, AltLeft, AltRight, SuperLeft, SuperRight,
        ];
        if others
            .into_iter()
            .filter_map(keymap::usage)
            .any(|key| *self.held(key) != Held::No)
        {
            return None;
        }
        // On a Mac the physical Control keys send Super.
        let controls = CONTROLS.into_iter().filter_map(keymap::usage);
        if !controls.clone().any(|key| *self.held(key) != Held::No) {
            return None;
        }
        let mut sent = Vec::new();
        for control in controls {
            let held = self.held(control);
            if *held == Held::There {
                sent.push(control);
            }
            if matches!(held, Held::Pending(_) | Held::There) {
                *held = Held::Elsewhere;
            }
        }
        *self.held(key) = Held::Elsewhere;
        Some(sent)
    }

    /// Returns the changes of a key in order, taking a new press only while the target takes input.
    pub fn send(
        &mut self,
        code: KeyCode,
        key: KeyUsage,
        state: ElementState,
        takes_input: bool,
        defer_control: bool,
    ) -> &'static [bool] {
        // Windows tells only of its release, which stands for the press too.
        if cfg!(windows) && code == KeyCode::PrintScreen {
            let is_whole = state == ElementState::Released && takes_input;
            return if is_whole { &[true, false] } else { &[] };
        }
        let held = self.held(key);
        match state {
            ElementState::Pressed if !takes_input => &[],
            ElementState::Pressed if defer_control && CONTROLS.contains(&code) => {
                *held = Held::Pending(Instant::now() + EXIT_CHORD);
                &[]
            }
            ElementState::Pressed => {
                *held = Held::There;
                &[true]
            }
            ElementState::Released => match std::mem::take(held) {
                Held::Pending(_) => &[true, false],
                Held::There => &[false],
                Held::No | Held::Here | Held::Elsewhere => &[],
            },
        }
    }

    /// Sends Control before the input it modifies, even when that is a click or a scroll.
    pub fn reports(&mut self, message: ClientMessage) -> impl Iterator<Item = ClientMessage> {
        let needs_control = match message {
            ClientMessage::Pointer { buttons, .. } => buttons != MouseButtons::default(),
            ClientMessage::Keypress { .. }
            | ClientMessage::Wheel { .. }
            | ClientMessage::Scroll { .. } => true,
            _ => false,
        };
        self.press_controls(move |_| needs_control).chain([message])
    }

    /// A deferred Control must reach the target before we decide which shortcut follows it.
    pub fn controls_for_key(&mut self) -> impl Iterator<Item = ClientMessage> {
        self.press_controls(|_| true)
    }

    /// Returns when a held Control key first needs a report without further input.
    pub fn control_at(&self) -> Option<Instant> {
        CONTROLS
            .into_iter()
            .filter_map(keymap::usage)
            .filter_map(|KeyUsage(usage)| match self.held.get(usize::from(usage))? {
                Held::Pending(at) => Some(*at),
                _ => None,
            })
            .min()
    }

    /// Presses the Control keys still held after the wait for Escape.
    pub fn controls_due(&mut self, now: Instant) -> impl Iterator<Item = ClientMessage> {
        self.press_controls(move |at| at <= now)
    }

    fn press_controls(
        &mut self,
        due: impl Fn(Instant) -> bool,
    ) -> impl Iterator<Item = ClientMessage> {
        CONTROLS
            .into_iter()
            .filter_map(keymap::usage)
            .filter_map(move |key| {
                let held = self.held(key);
                if !matches!(*held, Held::Pending(at) if due(at)) {
                    return None;
                }
                *held = Held::There;
                Some(ClientMessage::Keypress { key, pressed: true })
            })
    }

    fn held(&mut self, KeyUsage(usage): KeyUsage) -> &mut Held {
        #[expect(clippy::indexing_slicing, reason = "there is one for every byte")]
        &mut self.held[usize::from(usage)]
    }
}

/// The parts of a wheel's notch, as the systems and the reports count them.
const NOTCH: f64 = 120.0;

/// The parts of a notch that scroll as far as one logical pixel of a touchpad.
///
/// A notch scrolls about three lines on a typical desktop, which is roughly 40 pixels on a
/// touchpad.
const PIXEL: f64 = 3.0;

/// The signed distance still too small for a report, in parts of a notch.
#[derive(Debug, Default)]
pub struct Scroll {
    vertical: f64,
    horizontal: f64,
}

impl Scroll {
    /// Returns every complete step of this scroll, keeping the rest for the next one.
    ///
    /// Only a target that is `fine` takes less than a notch.
    pub fn add(
        &mut self,
        delta: MouseScrollDelta,
        scale_factor: f64,
        fine: bool,
    ) -> impl Iterator<Item = ClientMessage> + use<> {
        // The reports count to the right, and winit to the left.
        let (right, up) = match delta {
            // A Mac smooths wheel notches itself, so keep them apart from touchpad motion.
            MouseScrollDelta::LineDelta(x, y) if x.fract() == 0.0 && y.fract() == 0.0 => {
                return reports(f64::from(y), -f64::from(x), false);
            }
            MouseScrollDelta::LineDelta(x, y) => (-wheel_parts(x), wheel_parts(y)),
            MouseScrollDelta::PixelDelta(position) => {
                let parts = PIXEL / scale_factor;
                (-position.x * parts, position.y * parts)
            }
        };
        let step = if fine { 1.0 } else { NOTCH };
        self.vertical += up;
        self.horizontal += right;
        let steps = reports(self.vertical / step, self.horizontal / step, fine);
        self.vertical %= step;
        self.horizontal %= step;
        steps
    }

    /// Forgets what waits, for example when the pointer leaves the picture.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Recovers integer wheel parts only when they give back the original winit value.
fn wheel_parts(lines: f32) -> f64 {
    let parts = f64::from(lines) * NOTCH;
    let nearest = parts.round();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "compare at winit's precision"
    )]
    let recovered = (nearest / NOTCH) as f32;
    if recovered.to_bits() == lines.to_bits() {
        nearest
    } else {
        parts
    }
}

/// Splits a large turn across as many reports as it needs.
fn reports(up: f64, right: f64, fine: bool) -> impl Iterator<Item = ClientMessage> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "only complete steps go out"
    )]
    let (mut up, mut right) = (up as i32, right as i32);
    let (min, max) = if fine {
        (i32::from(i16::MIN), i32::from(i16::MAX))
    } else {
        (i32::from(i8::MIN), i32::from(i8::MAX))
    };
    std::iter::from_fn(move || {
        if up == 0 && right == 0 {
            return None;
        }
        let vertical = up.clamp(min, max);
        let horizontal = right.clamp(min, max);
        up -= vertical;
        right -= horizontal;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "clamped to the report range"
        )]
        let report = if fine {
            ClientMessage::Scroll {
                vertical: vertical as i16,
                horizontal: horizontal as i16,
            }
        } else {
            ClientMessage::Wheel {
                vertical: vertical as i8,
                horizontal: horizontal as i8,
            }
        };
        Some(report)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::AbsoluteCoordinate;
    use winit::dpi::PhysicalPosition;

    #[gtest]
    fn mac_control_in_full_screen() -> googletest::Result<()> {
        use ClientMessage::{Keypress, Pointer};
        use ElementState::{Pressed, Released};
        use KeyCode::{Escape, KeyA};

        let escape = keymap::usage(Escape).or_fail()?;
        let a = keymap::usage(KeyA).or_fail()?;
        let press = |key, pressed| Keypress { key, pressed };
        let pointer = |buttons| Pointer {
            x: AbsoluteCoordinate::FIRST,
            y: AbsoluteCoordinate::FIRST,
            buttons,
        };
        let click = pointer(MouseButtons::PRIMARY);
        let up = pointer(MouseButtons::default());
        for code in CONTROLS {
            let control = keymap::usage(code).or_fail()?;
            let down = press(control, true);
            let released = press(control, false);
            let mut keys = Keys::default();
            let mut reports = Vec::new();
            let send = |keys: &mut Keys, reports: &mut Vec<_>, code, key, state| {
                assert_that!(keys.take(key, state, false), eq(true));
                for &pressed in keys.send(code, key, state, true, true) {
                    reports.extend(keys.reports(press(key, pressed)));
                }
            };

            // Ctrl+Escape leaves no Windows key tap behind.
            send(&mut keys, &mut reports, code, control, Pressed);
            assert_that!(keys.take(escape, Pressed, false), eq(true));
            assert_that!(keys.take_exit(escape, Pressed, false), some(is_empty()));
            expect_that!(keys.control_at(), none());
            expect_that!(keys.take(escape, Released, false), eq(false));
            expect_that!(keys.take(control, Released, false), eq(false));
            expect_that!(reports, is_empty());

            // A short tap goes down and up when released.
            send(&mut keys, &mut reports, code, control, Pressed);
            expect_that!(reports, is_empty());
            send(&mut keys, &mut reports, code, control, Released);
            expect_that!(reports, elements_are![eq(&down), eq(&released)]);
            reports.clear();

            send(&mut keys, &mut reports, code, control, Pressed);
            send(&mut keys, &mut reports, KeyA, a, Pressed);
            expect_that!(keys.control_at(), none());
            send(&mut keys, &mut reports, KeyA, a, Released);
            send(&mut keys, &mut reports, code, control, Released);
            expect_that!(
                reports,
                elements_are![
                    eq(&down),
                    eq(&press(a, true)),
                    eq(&press(a, false)),
                    eq(&released)
                ]
            );
            reports.clear();

            // Moving the pointer alone leaves the shortcut available.
            send(&mut keys, &mut reports, code, control, Pressed);
            reports.extend(keys.reports(up.clone()));
            reports.extend(keys.reports(click.clone()));
            reports.extend(keys.reports(up.clone()));
            send(&mut keys, &mut reports, code, control, Released);
            expect_that!(
                reports,
                elements_are![eq(&up), eq(&down), eq(&click), eq(&up), eq(&released)]
            );
            reports.clear();

            for delta in [wheel(0.0, 1.0), touchpad(0.0, 1.0)] {
                let scroll = Scroll::default().add(delta, 1.0, true).next().or_fail()?;
                send(&mut keys, &mut reports, code, control, Pressed);
                reports.extend(keys.reports(scroll.clone()));
                send(&mut keys, &mut reports, code, control, Released);
                expect_that!(
                    reports,
                    elements_are![eq(&down), eq(&scroll), eq(&released)]
                );
                reports.clear();
            }

            // A new session cannot inherit the pending press.
            send(&mut keys, &mut reports, code, control, Pressed);
            keys.end_session();
            expect_that!(keys.control_at(), none());
            reports.extend(keys.reports(click.clone()));
            expect_that!(keys.take(control, Released, false), eq(false));
            expect_that!(reports, elements_are![eq(&click)]);
        }
        Ok(())
    }

    #[gtest]
    fn mac_control_held_alone_reaches_the_target_before_release() -> googletest::Result<()> {
        use ElementState::{Pressed, Released};

        for code in CONTROLS {
            let key = keymap::usage(code).or_fail()?;
            let mut keys = Keys::default();
            let start = Instant::now();
            assert_that!(keys.take(key, Pressed, false), eq(true));
            assert_that!(keys.send(code, key, Pressed, true, true), is_empty());
            let deadline = keys.control_at().or_fail()?;
            expect_that!(deadline, ge(start + EXIT_CHORD));
            expect_that!(keys.controls_due(start).next(), none());
            let press = ClientMessage::Keypress { key, pressed: true };
            let reports: Vec<_> = keys.controls_due(deadline).collect();
            expect_that!(reports, elements_are![eq(&press)]);
            expect_that!(keys.control_at(), none());
            assert_that!(keys.take(key, Released, false), eq(true));
            expect_that!(keys.send(code, key, Released, true, true), eq(&[false]));
        }
        Ok(())
    }

    #[gtest]
    fn ctrl_escape_releases_only_the_controls_sent_and_keeps_escape() -> googletest::Result<()> {
        use ElementState::{Pressed, Released};
        use KeyCode::{ControlLeft, ControlRight, Escape, KeyA};

        let escape = keymap::usage(Escape).or_fail()?;
        let a = keymap::usage(KeyA).or_fail()?;
        for code in [ControlLeft, ControlRight] {
            let control = keymap::usage(code).or_fail()?;
            let mut keys = Keys::default();
            for (code, key) in [(KeyA, a), (code, control)] {
                assert_that!(keys.take(key, Pressed, false), eq(true));
                assert_that!(keys.send(code, key, Pressed, true, false), eq(&[true]));
            }
            assert_that!(keys.take(escape, Pressed, false), eq(true));
            let released = keys.take_exit(escape, Pressed, false).or_fail()?;
            expect_that!(released, elements_are![eq(&control)]);

            // The window can be restored before either key comes up.
            expect_that!(keys.take(control, Released, false), eq(false));
            expect_that!(keys.take(escape, Pressed, true), eq(false));
            expect_that!(keys.take(escape, Released, false), eq(false));
            expect_that!(keys.send(KeyA, a, Released, true, false), eq(&[false]));
            expect_that!(keys.take(escape, Pressed, false), eq(true));
            expect_that!(keys.take_exit(escape, Pressed, false), none());
        }
        Ok(())
    }

    #[gtest]
    fn only_ctrl_escape_leaves_full_screen() -> googletest::Result<()> {
        use ElementState::{Pressed, Released};
        use KeyCode::{ControlLeft, Escape, F11, ShiftLeft};

        let mut keys = Keys::default();
        let escape = keymap::usage(Escape).or_fail()?;
        let shift = keymap::usage(ShiftLeft).or_fail()?;
        let control = keymap::usage(ControlLeft).or_fail()?;
        let f11 = keymap::usage(F11).or_fail()?;
        assert_that!(keys.take(control, Pressed, false), eq(true));
        expect_that!(keys.take_exit(f11, Pressed, false), none());
        expect_that!(keys.take_exit(escape, Pressed, true), none());
        expect_that!(keys.take_exit(escape, Released, false), none());
        assert_that!(keys.take(shift, Pressed, false), eq(true));
        expect_that!(keys.take_exit(escape, Pressed, false), none());
        keys.send(ShiftLeft, shift, Released, false, false);

        // A prompt took Control, so there is nothing to release on the other computer.
        expect_that!(keys.take_exit(escape, Pressed, false), some(is_empty()));
        Ok(())
    }

    /// A key belongs to the viewer and the session that took its press, whoever is there by its release.
    #[gtest]
    fn a_release_belongs_to_whoever_took_the_press() {
        use ElementState::{Pressed, Released};
        const A: KeyUsage = KeyUsage(4);
        let send = |keys: &mut Keys, state, takes_input| {
            expect_that!(keys.take(A, state, false), eq(true));
            keys.send(KeyCode::KeyA, A, state, takes_input, false)
        };
        let mut last = Keys::default();
        expect_that!(send(&mut last, Pressed, true), eq(&[true]));

        // The window keeps the held key across a switch, even when the first repeat has no flag.
        last.leave();
        expect_that!(last.take(A, Pressed, false), eq(false));
        expect_that!(last.take(A, Released, false), eq(false));

        // A new window gets neither its repeats nor its release.
        let mut keys = Keys::default();
        keys.begin();
        expect_that!(keys.take(A, Pressed, true), eq(false));
        expect_that!(send(&mut keys, Released, true), is_empty());

        // A press of its own repeats, and is released once.
        expect_that!(send(&mut keys, Pressed, true), eq(&[true]));
        expect_that!(keys.take(A, Pressed, true), eq(true));
        expect_that!(send(&mut keys, Released, true), eq(&[false]));
        expect_that!(send(&mut keys, Released, true), is_empty());

        // Pressed before the target takes input
        expect_that!(send(&mut keys, Pressed, false), is_empty());
        expect_that!(send(&mut keys, Released, true), is_empty());

        // Held while one session follows on the other
        expect_that!(send(&mut keys, Pressed, true), eq(&[true]));
        keys.end_session();
        expect_that!(keys.take(A, Pressed, true), eq(false));
        expect_that!(keys.take(A, Released, false), eq(false));
        expect_that!(send(&mut keys, Pressed, true), eq(&[true]));
    }

    /// X11 first reports a held key synthetically, then repeats it without the repeat flag.
    #[gtest]
    fn a_key_held_on_focus_cannot_type_in_a_prompt() {
        use ElementState::{Pressed, Released};
        let digit = KeyUsage(30);
        let mut keys = Keys::default();
        keys.inherit(digit, Pressed);
        keys.begin();
        expect_that!(keys.take(digit, Pressed, false), eq(false));
        expect_that!(keys.take(digit, Pressed, true), eq(false));
        expect_that!(keys.take(digit, Released, false), eq(false));
        expect_that!(keys.take(digit, Pressed, false), eq(true));
    }

    /// The release of Print Screen, of which alone Windows tells, is a press only if it was not held before.
    #[gtest]
    fn print_screen_counts_from_its_press() {
        let mut keys = Keys::default();
        let key = KeyUsage(70);
        keys.inherit(key, ElementState::Pressed);
        let mut release = |takes_input| {
            let released = ElementState::Released;
            keys.take(key, released, false)
                && !keys
                    .send(KeyCode::PrintScreen, key, released, takes_input, false)
                    .is_empty()
        };
        for (takes_input, is_sent) in [(true, false), (false, false), (true, cfg!(windows))] {
            expect_that!(release(takes_input), eq(is_sent));
        }
    }

    #[gtest]
    fn a_quick_paste_in_full_screen_includes_control() -> googletest::Result<()> {
        let mut keys = Keys::default();
        let code = KeyCode::ControlLeft;
        let control = keymap::usage(code).or_fail()?;
        expect_that!(
            keys.send(code, control, ElementState::Pressed, true, true),
            is_empty()
        );
        expect_that!(
            keys.controls_for_key().collect::<Vec<_>>(),
            eq(&[ClientMessage::Keypress {
                key: control,
                pressed: true
            }])
        );
        let shortcut = if keymap::COMMAND_IS_CONTROL {
            PasteShortcut::CommandV
        } else {
            PasteShortcut::ControlV
        };
        expect_that!(
            keys.paste(KeyCode::KeyV, &Key::Character("v".into())),
            some(eq(shortcut))
        );
        Ok(())
    }

    /// Extra modifiers, a different letter at the V position and a keypad digit grant no permission.
    #[gtest]
    fn the_shortcuts_that_paste_are_known() -> googletest::Result<()> {
        let typed = |text: &str| Key::Character(text.into());
        for (held, code, text, is_paste) in [
            (KeyCode::ControlLeft, KeyCode::KeyV, "v", true),
            (KeyCode::SuperRight, KeyCode::KeyV, "v", true),
            (KeyCode::ShiftRight, KeyCode::Insert, "", true),
            // Dvorak moves V and a Russian layout changes its letter.
            (KeyCode::ControlLeft, KeyCode::Period, "v", true),
            (KeyCode::ControlLeft, KeyCode::KeyV, "м", false),
            (KeyCode::ShiftRight, KeyCode::Numpad0, "0", false),
            (KeyCode::ShiftLeft, KeyCode::KeyV, "V", false),
            (KeyCode::ControlLeft, KeyCode::KeyC, "c", false),
            (KeyCode::ControlLeft, KeyCode::Insert, "", false),
        ] {
            let mut keys = Keys::default();
            let key = keymap::usage(held).or_fail()?;
            keys.take(key, ElementState::Pressed, false);
            expect_that!(keys.paste(code, &typed(text)).is_some(), eq(false));
            keys.send(held, key, ElementState::Pressed, true, false);
            expect_that!(
                keys.paste(code, &typed(text)).is_some(),
                eq(is_paste),
                "{held:?} {code:?}"
            );
            keys.leave();
            expect_that!(keys.paste(code, &typed(text)).is_some(), eq(false));
        }
        for (usage, shortcut) in [
            (0xE0, PasteShortcut::ControlV),
            (0xE7, PasteShortcut::CommandV),
        ] {
            let mut keys = Keys::default();
            keys.send(
                KeyCode::ControlLeft,
                KeyUsage(usage),
                ElementState::Pressed,
                true,
                false,
            );
            expect_that!(keys.paste(KeyCode::KeyV, &typed("v")), some(eq(shortcut)));
        }
        // Each of these makes Ctrl+V another shortcut.
        // ast-grep-ignore: no-hand-listed-enum-variants
        for extra in [KeyCode::AltLeft, KeyCode::ShiftRight, KeyCode::SuperRight] {
            let mut keys = Keys::default();
            for held in [KeyCode::ControlLeft, extra] {
                keys.send(
                    held,
                    keymap::usage(held).or_fail()?,
                    ElementState::Pressed,
                    true,
                    false,
                );
            }
            expect_that!(keys.paste(KeyCode::KeyV, &typed("v")), none());
        }
        let mut keys = Keys::default();
        let shift = KeyCode::ShiftLeft;
        keys.send(
            shift,
            keymap::usage(shift).or_fail()?,
            ElementState::Pressed,
            true,
            false,
        );
        expect_that!(
            keys.paste(KeyCode::Numpad0, &Key::Named(NamedKey::Insert)),
            some(eq(PasteShortcut::ShiftInsert))
        );
        Ok(())
    }

    fn wheel(x: f32, y: f32) -> MouseScrollDelta {
        MouseScrollDelta::LineDelta(x, y)
    }

    fn touchpad(x: f64, y: f64) -> MouseScrollDelta {
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(x, y))
    }

    /// Counts parts of a notch up and to the right.
    fn distance(reports: impl Iterator<Item = ClientMessage>) -> (i32, i32) {
        let (mut up, mut right) = (0, 0);
        for report in reports {
            match report {
                ClientMessage::Wheel {
                    vertical,
                    horizontal,
                } => {
                    up += i32::from(vertical) * 120;
                    right += i32::from(horizontal) * 120;
                }
                ClientMessage::Scroll {
                    vertical,
                    horizontal,
                } => {
                    up += i32::from(vertical);
                    right += i32::from(horizontal);
                }
                _ => add_failure!("unexpected report {report:?}"),
            }
        }
        (up, right)
    }

    /// The error stays below one step and the total travel never exceeds the hand's.
    #[gtest]
    fn a_target_scrolls_as_far_as_the_hand() {
        for (fine, step) in [(false, 120.0), (true, 1.0)] {
            let mut scroll = Scroll::default();
            let (mut up, mut right) = (0.0, 0.0);
            let (mut travel, mut sent) = (0.0, 0);
            for (x, y) in [
                (0.0, 40.0),
                (0.0, -39.0),
                (0.0, 6.25),
                (0.0, 35.0),
                (3.0, -20.5),
                (-90.0, 0.25),
                (0.0, 400.0),
                (12.0, -399.0),
                (0.0, -0.125),
                (200.0, -80.0),
            ] {
                let (vertical, horizontal) = distance(scroll.add(touchpad(x, y), 1.0, fine));
                up += y * 3.0 - f64::from(vertical);
                right -= x * 3.0 + f64::from(horizontal);
                travel += (x.abs() + y.abs()) * 3.0;
                sent += vertical.abs() + horizontal.abs();
                expect_that!(f64::from(sent), le(travel));
                expect_that!(up.abs(), lt(step));
                expect_that!(right.abs(), lt(step));
            }
        }
    }

    #[gtest]
    fn a_dense_screen_scrolls_no_further() {
        let mut scroll = Scroll::default();
        expect_that!(
            distance(scroll.add(touchpad(-8.0, 20.0), 2.0, true)),
            eq((30, 12))
        );
    }

    #[gtest]
    fn wheel_notches_leave_the_touchpad_remainder_alone() {
        for (fine, pixels) in [(false, 10.0), (true, 0.25)] {
            let mut scroll = Scroll::default();
            expect_that!(
                scroll.add(touchpad(-pixels, pixels), 1.0, fine).next(),
                none()
            );
            let turned = ClientMessage::Wheel {
                vertical: -2,
                horizontal: -1,
            };
            expect_that!(
                scroll.add(wheel(1.0, -2.0), 1.0, fine).collect::<Vec<_>>(),
                eq(&[turned])
            );
            let rest = 40.0 - pixels;
            expect_that!(
                distance(scroll.add(touchpad(-rest, rest), 1.0, fine)),
                eq((120, 120))
            );
        }
    }

    #[gtest]
    fn a_wheel_turns_by_parts_of_a_notch() {
        for parts in 1_u8..120 {
            let first = f32::from(parts) / 120.0;
            let rest = f32::from(120 - parts) / 120.0;
            let mut scroll = Scroll::default();
            let report = ClientMessage::Scroll {
                vertical: i16::from(parts),
                horizontal: 0,
            };
            expect_that!(
                scroll.add(wheel(0.0, first), 1.0, true).next(),
                some(eq(&report))
            );
            expect_that!(scroll.add(wheel(0.0, first), 1.0, false).next(), none());
            expect_that!(
                distance(scroll.add(wheel(0.0, rest), 1.0, false)),
                eq((120, 0))
            );
        }
    }

    #[gtest]
    fn fractional_wheel_turns_do_not_drift() {
        for (fine, step) in [(false, NOTCH), (true, 1.0)] {
            let mut scroll = Scroll::default();
            let (mut turned, mut sent) = (0.0, 0);
            for lines in [0.02_f32, -0.02] {
                for _ in 0..3000 {
                    let (up, _) = distance(scroll.add(wheel(0.0, lines), 1.0, fine));
                    turned += f64::from(lines) * NOTCH;
                    sent += up;
                    assert_that!((turned - f64::from(sent)).abs(), lt(step));
                }
            }
        }
    }

    #[gtest]
    fn a_large_turn_goes_out_in_full_at_once() {
        let mut scroll = Scroll::default();
        for fine in [false, true] {
            let reports = scroll.add(wheel(128.0, 128.0), 1.0, fine);
            expect_that!(
                reports.collect::<Vec<_>>(),
                eq(&[
                    ClientMessage::Wheel {
                        vertical: 127,
                        horizontal: -128
                    },
                    ClientMessage::Wheel {
                        vertical: 1,
                        horizontal: 0
                    },
                ])
            );
        }
        let reports = scroll.add(touchpad(11_000.0, 11_000.0), 1.0, true);
        expect_that!(
            reports.collect::<Vec<_>>(),
            eq(&[
                ClientMessage::Scroll {
                    vertical: 32767,
                    horizontal: -32768
                },
                ClientMessage::Scroll {
                    vertical: 233,
                    horizontal: -232
                },
            ])
        );
        expect_that!(scroll.add(touchpad(0.0, 0.0), 1.0, true).next(), none());
    }
}
