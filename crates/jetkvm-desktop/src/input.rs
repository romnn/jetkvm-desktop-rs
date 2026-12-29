//! Tracks which viewer owns each key press and turns scrolling into reports for the target.

use std::time::{Duration, Instant};

use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage, MediaKey, Modifiers, MouseButtons};
use serde::{Deserialize, Serialize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey};

use crate::keymap::{self, Usage};
use crate::shortcut::{self, MODIFIERS, Shortcut};

const CONTROLS: [KeyCode; 2] = [KeyCode::ControlLeft, KeyCode::ControlRight];

/// How long a Mac waits for Escape before treating Control alone as a hold.
const EXIT_CHORD: Duration = Duration::from_millis(200);

/// The button's bit in a pointer report, if the device supports it.
pub fn mouse_button(button: MouseButton) -> Option<MouseButtons> {
    Some(match button {
        MouseButton::Left => MouseButtons::PRIMARY,
        MouseButton::Right => MouseButtons::SECONDARY,
        MouseButton::Middle => MouseButtons::MIDDLE,
        MouseButton::Back => MouseButtons::BACK,
        MouseButton::Forward => MouseButtons::FORWARD,
        MouseButton::Other(_) => return None,
    })
}

/// The shortcut as it reaches the target, after the host key mapping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PasteShortcut {
    ControlV,
    CommandV,
    ShiftInsert,
}

/// A physical V can type another letter, and keypad zero can mean Insert.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum PasteKey {
    V,
    Insert,
}

impl PasteKey {
    fn of(code: KeyCode, typed: &Key) -> Option<Self> {
        match (code, typed.as_ref()) {
            (KeyCode::Insert, _) | (KeyCode::Numpad0, Key::Named(NamedKey::Insert)) => {
                Some(Self::Insert)
            }
            (_, Key::Character("v" | "V")) => Some(Self::V),
            _ => None,
        }
    }
}

/// A key's physical place and what a shortcut means by it on this layout.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Stroke {
    position: Position,
    meant: Option<KeyCode>,
    paste: Option<PasteKey>,
    /// A press or its release.
    pub state: ElementState,
    source: Source,
    alt_gr: bool,
    /// Only the window with native focus knows whether the desktop permits a Super tap.
    #[cfg(target_os = "linux")]
    pub super_tap: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum Source {
    /// Includes latched modifiers such as Sticky Keys.
    Window(ModifiersState),
    /// The hook or menu has already decided where the key goes.
    #[cfg(any(windows, target_os = "macos", test))]
    Captured { exit: bool },
}

/// Only the physical position or brightness key crosses between viewers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "WireKey", into = "WireKey")]
enum Position {
    Code(KeyCode, Usage),
    BrightnessUp,
    BrightnessDown,
}

#[derive(Serialize, Deserialize)]
enum WireKey {
    Code(KeyCode),
    BrightnessUp,
    BrightnessDown,
}

impl TryFrom<WireKey> for Position {
    type Error = &'static str;

    fn try_from(wire: WireKey) -> Result<Self, Self::Error> {
        Ok(match wire {
            WireKey::Code(code) => {
                let key = Usage::of(code).ok_or("key has no USB usage")?;
                Self::Code(code, key)
            }
            WireKey::BrightnessUp => Self::BrightnessUp,
            WireKey::BrightnessDown => Self::BrightnessDown,
        })
    }
}

impl From<Position> for WireKey {
    fn from(position: Position) -> Self {
        match position {
            Position::Code(code, _) => Self::Code(code),
            Position::BrightnessUp => Self::BrightnessUp,
            Position::BrightnessDown => Self::BrightnessDown,
        }
    }
}

impl Stroke {
    pub fn code(self) -> Option<KeyCode> {
        match self.position {
            Position::Code(code, _) => Some(code),
            Position::BrightnessUp | Position::BrightnessDown => None,
        }
    }

    pub fn key(self) -> Usage {
        match self.position {
            Position::Code(_, key) => key,
            Position::BrightnessUp => Usage::Consumer(MediaKey::BrightnessUp),
            Position::BrightnessDown => Usage::Consumer(MediaKey::BrightnessDown),
        }
    }

    /// The hook matched the shortcuts of the focused window only.
    pub fn forwarded(self) -> Self {
        match self.source {
            #[cfg(any(windows, target_os = "macos", test))]
            Source::Captured { exit: false } => Self {
                source: Source::Window(ModifiersState::empty()),
                ..self
            },
            _ => self,
        }
    }

    /// A key the desktop handed to the window, with any latched modifiers.
    pub fn of(event: &KeyEvent, counting: ModifiersState) -> Option<Self> {
        let (code, key) = keymap::resolve(keymap::code(event.physical_key), &event.logical_key)?;
        let position = match (code, key) {
            (Some(code), key) => Position::Code(code, key),
            (None, Usage::Consumer(MediaKey::BrightnessUp)) => Position::BrightnessUp,
            (None, Usage::Consumer(MediaKey::BrightnessDown)) => Position::BrightnessDown,
            (None, _) => return None,
        };
        Some(Self {
            position,
            meant: code.map(|code| shortcut::meant(code, event)),
            paste: code.and_then(|code| PasteKey::of(code, &event.logical_key)),
            state: event.state,
            source: Source::Window(counting),
            alt_gr: shortcut::is_alt_gr(event),
            #[cfg(target_os = "linux")]
            super_tap: false,
        })
    }

    /// The hook has already matched this press against the local shortcuts.
    #[cfg(any(windows, test))]
    pub fn from_hook(code: KeyCode, key: Usage, logical: Option<KeyCode>, exit: bool) -> Self {
        Self {
            position: Position::Code(code, key),
            meant: Some(logical.unwrap_or(code)),
            paste: match logical {
                Some(KeyCode::KeyV) => Some(PasteKey::V),
                Some(KeyCode::Insert) => Some(PasteKey::Insert),
                _ => None,
            },
            state: ElementState::Pressed,
            source: Source::Captured { exit },
            alt_gr: false,
            #[cfg(target_os = "linux")]
            super_tap: false,
        }
    }

    #[cfg(target_os = "macos")]
    pub fn captured(mut self, exit: bool) -> Self {
        self.source = Source::Captured { exit };
        self
    }
}

/// A modifier must go down in the order it was pressed, even when it waits for another key.
#[derive(Debug, Default)]
pub struct Keys {
    held: Vec<(Usage, Held)>,
}

/// Who took the press of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// Nobody here, so its repeats and its release are none of the viewer's business.
    No,
    /// Its press belongs elsewhere, even if the system calls its first repeat a press.
    Elsewhere,
    /// The full-screen viewer on the other monitor took this press.
    Forwarded,
    /// The viewer itself.
    Here,
    /// A possible Super tap, with a deadline only for Control mapped to Super on a Mac.
    Pending(KeyCode, Option<Instant>),
    /// The desktop may take the next key without telling the viewer.
    Waiting(KeyCode),
    /// The target has this key, which meant this letter or position when pressed.
    There(KeyCode),
    /// The target got a tap and can take another brightness step on repeat.
    Tapped,
    /// The target has right Alt, which types a third character here.
    AltGr,
}

impl Keys {
    /// A newly installed hook must let Windows finish these presses.
    #[cfg(any(windows, test))]
    pub fn down(&self) -> impl Iterator<Item = Usage> + '_ {
        self.held.iter().map(|&(key, _)| key)
    }

    fn held(&self, key: impl Into<Usage>) -> Held {
        let key = key.into();
        self.held
            .iter()
            .find(|&&(usage, _)| usage == key)
            .map_or(Held::No, |&(_, held)| held)
    }

    fn set(&mut self, key: impl Into<Usage>, owner: Held) {
        let key = key.into();
        if owner == Held::No {
            self.held.retain(|&(usage, _)| usage != key);
        } else if let Some((_, held)) = self.held.iter_mut().find(|(usage, _)| *usage == key) {
            *held = owner;
        } else {
            self.held.push((key, owner));
        }
    }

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
        // X11 repeats held presses on focus gain and synthesizes releases on focus loss.
        // Only a physical release can settle a forwarded press.
        if let Some((_, key)) =
            keymap::resolve(keymap::code(event.physical_key), &event.logical_key)
            && match event.state {
                ElementState::Pressed => self.held(key) == Held::No,
                ElementState::Released => self.held(key) != Held::Forwarded,
            }
        {
            self.inherit(key, event.state);
        }
    }

    pub(crate) fn inherit(&mut self, key: impl Into<Usage>, state: ElementState) {
        self.set(
            key,
            match state {
                ElementState::Pressed => Held::Elsewhere,
                ElementState::Released => Held::No,
            },
        );
    }

    /// A reused window can still receive events for presses from either the old prompt or its target.
    pub fn leave(&mut self) {
        for (_, held) in &mut self.held {
            *held = Held::Elsewhere;
        }
    }

    /// Forgets which keys the target has, as the session with it has ended.
    pub fn end_session(&mut self) {
        for (_, held) in &mut self.held {
            if !matches!(*held, Held::Here | Held::Forwarded) {
                *held = Held::Elsewhere;
            }
        }
    }

    /// Discards waiting modifiers and leaves repeats and releases with the old press.
    pub fn release(&mut self) -> ClientMessage {
        self.end_session();
        ClientMessage::KeyboardReport {
            modifiers: Modifiers::default(),
            keys: Vec::new(),
        }
    }

    /// Only a new press follows the pointer.
    pub fn forward(&mut self, stroke: Stroke, repeat: bool, away: bool) -> bool {
        let held = self.held(stroke.key());
        if held == Held::Forwarded {
            if !stroke.state.is_pressed() {
                self.set(stroke.key(), Held::No);
            }
            return true;
        }
        if !away || repeat || held != Held::No {
            return false;
        }
        if cfg!(windows) && stroke.code() == Some(KeyCode::PrintScreen) {
            return true;
        }
        if stroke.state.is_pressed() {
            self.set(stroke.key(), Held::Forwarded);
            return true;
        }
        false
    }

    pub fn has_presses(&self) -> bool {
        !self.held.is_empty()
    }

    /// Only keys still physically held at native focus can keep their remote press.
    pub fn release_unconfirmed(
        &mut self,
        confirmed: &[KeyUsage],
        kept: &[Shortcut],
    ) -> Vec<ClientMessage> {
        self.release_where(
            |key, _| !matches!(key, Usage::Keyboard(key) if confirmed.contains(&key)),
            kept,
        )
    }

    /// Releases an inactive modifier even when macOS reports no individual key release.
    #[cfg(any(target_os = "macos", test))]
    pub fn release_inactive_modifiers(
        &mut self,
        active: ModifiersState,
        kept: &[Shortcut],
    ) -> Vec<ClientMessage> {
        self.release_where(
            |key, held| {
                held != Held::Forwarded
                    && MODIFIERS.into_iter().any(|(code, modifier)| {
                        !active.contains(modifier) && Usage::of(code) == Some(key)
                    })
            },
            kept,
        )
    }

    fn release_where(
        &mut self,
        release: impl Fn(Usage, Held) -> bool,
        kept: &[Shortcut],
    ) -> Vec<ClientMessage> {
        let keys: Vec<_> = self
            .held
            .iter()
            .filter_map(|&(key, held)| release(key, held).then_some(key))
            .collect();
        let mut reports = Vec::new();
        for key in keys {
            self.release_key(key, Held::No, kept, &mut reports);
        }
        reports
    }

    /// Releases a key held on the target after parting any local shortcut that would appear.
    fn release_key(
        &mut self,
        key: Usage,
        next: Held,
        kept: &[Shortcut],
        reports: &mut Vec<ClientMessage>,
    ) {
        let held = self.held(key);
        self.set(key, next);
        if let Usage::Keyboard(key) = key
            && matches!(held, Held::There(_) | Held::AltGr)
        {
            self.part_shortcuts(kept, reports);
            reports.push(ClientMessage::Keypress {
                key,
                pressed: false,
            });
        }
    }

    /// The next viewer must not inherit releases owed to one that went away.
    pub fn stop_forwarding(&mut self) {
        for (_, held) in &mut self.held {
            if *held == Held::Forwarded {
                *held = Held::Elsewhere;
            }
        }
    }

    /// Returns whether this event belongs to the viewer, before a local prompt sees it.
    pub fn take(&mut self, key: impl Into<Usage>, state: ElementState, repeats: bool) -> bool {
        let key = key.into();
        let held = self.held(key);
        if held == Held::Elsewhere {
            if state == ElementState::Released {
                self.set(key, Held::No);
            }
            return false;
        }
        match (state, repeats) {
            (ElementState::Pressed, false) => {
                self.set(key, Held::Here);
                true
            }
            (ElementState::Pressed, true) => held != Held::No,
            (ElementState::Released, _) => true,
        }
    }

    /// The computer repeats ordinary keys itself, but a brightness tap is a single step.
    pub fn repeats(&self, key: Usage) -> bool {
        matches!(
            key,
            Usage::Consumer(MediaKey::BrightnessUp | MediaKey::BrightnessDown)
        ) && self.held(key) == Held::Tapped
    }

    /// Only the outgoing press can authorize a paste, after any waiting modifiers went down.
    pub fn paste(
        &self,
        stroke: Stroke,
        report: &ClientMessage,
    ) -> Option<(KeyUsage, PasteShortcut)> {
        let paste = stroke.paste?;
        let ClientMessage::Keypress { key, pressed: true } = *report else {
            return None;
        };
        if Usage::Keyboard(key) != stroke.key() {
            return None;
        }
        // A Mac viewer swaps Control and Command when it maps keys to USB usages.
        let holds = |left, right| {
            [left, right]
                .into_iter()
                .any(|usage| matches!(self.held(KeyUsage(usage)), Held::There(_) | Held::AltGr))
        };
        let control = holds(0xE0, 0xE4);
        let shift = holds(0xE1, 0xE5);
        let alt = holds(0xE2, 0xE6);
        let command = holds(0xE3, 0xE7);
        let shortcut = match (paste, control, shift, alt, command) {
            (PasteKey::V, true, false, false, false) => PasteShortcut::ControlV,
            (PasteKey::V, false, false, false, true) => PasteShortcut::CommandV,
            (PasteKey::Insert, false, true, false, false) => PasteShortcut::ShiftInsert,
            _ => return None,
        };
        Some((key, shortcut))
    }

    /// Even a key without a USB usage ends a possible Super tap.
    #[cfg(target_os = "linux")]
    pub fn cancel_super_tap(&mut self) {
        if let [(_, owner)] = self.held.as_mut_slice()
            && let Held::Pending(code, None) = *owner
        {
            *owner = Held::Waiting(code);
        }
    }

    #[cfg(target_os = "linux")]
    pub fn forwarded_super(&self) -> bool {
        [KeyCode::SuperLeft, KeyCode::SuperRight]
            .into_iter()
            .filter_map(keymap::usage)
            .any(|key| self.held(key) == Held::Forwarded)
    }

    /// Only a lone Super press needs to check whether the desktop allows the tap.
    #[cfg(target_os = "linux")]
    pub fn wait_for_super(&mut self, stroke: Stroke) -> bool {
        if stroke.state.is_pressed()
            && let Some(code @ (KeyCode::SuperLeft | KeyCode::SuperRight)) = stroke.code()
            && self.held.len() == 1
            && stroke.super_tap
        {
            self.set(stroke.key(), Held::Pending(code, None));
            return true;
        }
        false
    }

    /// Keep the lock key through release, including a Super latched by Sticky Keys.
    #[cfg(target_os = "linux")]
    pub fn take_lock(&mut self, stroke: Stroke) -> bool {
        if stroke.state.is_pressed()
            && matches!(stroke.source, Source::Window(counting)
                if stroke.meant.is_some_and(|key| shortcut::locks(counting, key)))
        {
            self.set(stroke.key(), Held::Elsewhere);
            return true;
        }
        false
    }

    /// The window receiving physical events sees the whole chord across the two viewers.
    pub fn exits(&self, stroke: Stroke, repeats: bool) -> bool {
        stroke.state.is_pressed()
            && !repeats
            && stroke.code() == Some(KeyCode::Escape)
            && self.held(stroke.key()) == Held::No
            && match stroke.source {
                Source::Window(_) => self.physical_modifiers() == ModifiersState::CONTROL,
                #[cfg(any(windows, target_os = "macos", test))]
                Source::Captured { exit } => exit,
            }
    }

    /// Takes Ctrl+Escape until release and releases any Control keys sent to the target.
    pub fn take_exit(&mut self, stroke: Stroke, kept: &[Shortcut]) -> Vec<ClientMessage> {
        let mut reports = Vec::new();
        for control in CONTROLS.into_iter().filter_map(keymap::usage) {
            if !matches!(self.held(control), Held::No | Held::Here | Held::Forwarded) {
                self.release_key(control.into(), Held::Elsewhere, kept, &mut reports);
            }
        }
        self.set(stroke.key(), Held::Elsewhere);
        reports
    }

    /// A prompt or a previous session can own Control when Escape arrives.
    fn physical_modifiers(&self) -> ModifiersState {
        MODIFIERS
            .into_iter()
            .filter_map(|(code, modifier)| {
                (self.held(keymap::usage(code)?) != Held::No).then_some(modifier)
            })
            .collect()
    }

    fn modifiers(&self, include_waiting: bool) -> ModifiersState {
        MODIFIERS
            .into_iter()
            .filter_map(|(code, modifier)| match self.held(keymap::usage(code)?) {
                Held::There(_) => Some(modifier),
                Held::Waiting(_) | Held::Pending(..) if include_waiting => Some(modifier),
                _ => None,
            })
            .collect()
    }

    /// Release a key before changing the target's modifiers would complete a local shortcut.
    fn part_shortcuts(&mut self, kept: &[Shortcut], reports: &mut Vec<ClientMessage>) {
        let modifiers = self.modifiers(false);
        for (key, held) in &mut self.held {
            if let (Usage::Keyboard(key), Held::There(meant)) = (key, *held)
                && shortcut::keep(kept, modifiers, meant)
            {
                *held = Held::Elsewhere;
                reports.push(ClientMessage::Keypress {
                    key: *key,
                    pressed: false,
                });
            }
        }
    }

    /// Returns only the reports the target needs, in physical order.
    pub fn route(
        &mut self,
        stroke: Stroke,
        kept: &[Shortcut],
        takes_input: bool,
        defer_control: bool,
    ) -> Vec<ClientMessage> {
        let code = stroke.code();
        let key = stroke.key();
        let Stroke {
            meant,
            state,
            source,
            alt_gr,
            ..
        } = stroke;
        let mut reports = Vec::new();
        let pressed = state.is_pressed();
        let modifier = MODIFIERS
            .into_iter()
            .find(|&(place, _)| Some(place) == code);
        let print = cfg!(windows) && code == Some(KeyCode::PrintScreen);
        if takes_input && modifier.is_none() && (pressed || print) {
            let local = match source {
                Source::Window(counting) => {
                    let held = self.modifiers(true);
                    meant.is_some_and(|key| {
                        shortcut::keep(kept, held | counting, key)
                            || shortcut::keep(kept, held, key)
                    })
                }
                #[cfg(any(windows, target_os = "macos", test))]
                Source::Captured { exit } => exit,
            };
            if local {
                self.set(key, if pressed { Held::Elsewhere } else { Held::No });
                return reports;
            }
            self.press_modifiers(kept, &mut reports);
        }
        let (key, meant) = match (key, meant) {
            (Usage::Keyboard(key), Some(meant)) => (key, meant),
            (Usage::Keyboard(_), None) => return reports,
            (Usage::Consumer(media), _) => {
                if !pressed {
                    self.set(key, Held::No);
                } else if takes_input {
                    self.set(key, Held::Tapped);
                    reports.push(ClientMessage::TapMediaKey(media));
                }
                return reports;
            }
        };
        if takes_input && pressed {
            if alt_gr {
                self.press_modifiers(kept, &mut reports);
                self.set(key, Held::AltGr);
                reports.push(ClientMessage::Keypress { key, pressed });
                return reports;
            }
            if let Some((code, modifier)) = modifier
                && (modifier.intersects(ModifiersState::SUPER | ModifiersState::ALT)
                    || kept
                        .iter()
                        .any(|shortcut| shortcut.modifiers.contains(modifier))
                    || self
                        .held
                        .iter()
                        .any(|(_, owner)| matches!(owner, Held::Waiting(_) | Held::Pending(..))))
            {
                // Once another modifier joins Control, the desktop can take the rest of the chord.
                for (_, held) in &mut self.held {
                    if let Held::Pending(control, _) = *held {
                        *held = Held::Waiting(control);
                    }
                }
                self.set(key, Held::Waiting(code));
                return reports;
            }
        }
        if state == ElementState::Released
            && !(cfg!(windows) && meant == KeyCode::PrintScreen)
            && !matches!(self.held(key), Held::Pending(..))
        {
            self.release_key(key.into(), Held::No, kept, &mut reports);
            return reports;
        }
        let changes = self.send(meant, key, state, takes_input, defer_control);
        if modifier.is_some() && !changes.is_empty() {
            self.part_shortcuts(kept, &mut reports);
        }
        reports.extend(
            changes
                .iter()
                .map(|&pressed| ClientMessage::Keypress { key, pressed }),
        );
        reports
    }

    /// Returns the changes of a key in order, taking a new press only while the target takes input.
    fn send(
        &mut self,
        code: KeyCode,
        key: KeyUsage,
        state: ElementState,
        takes_input: bool,
        defer_control: bool,
    ) -> &'static [bool] {
        // Windows tells only of its release, which stands for the press too.
        if cfg!(windows) && code == KeyCode::PrintScreen {
            self.set(key, Held::No);
            let is_whole = state == ElementState::Released && takes_input;
            return if is_whole { &[true, false] } else { &[] };
        }
        match state {
            ElementState::Pressed if !takes_input => &[],
            ElementState::Pressed if defer_control && CONTROLS.contains(&code) => {
                self.set(key, Held::Pending(code, Some(Instant::now() + EXIT_CHORD)));
                &[]
            }
            ElementState::Pressed => {
                self.set(key, Held::There(code));
                &[true]
            }
            ElementState::Released => {
                let held = self.held(key);
                self.set(key, Held::No);
                match held {
                    Held::Pending(..) => &[true, false],
                    Held::There(_) | Held::AltGr => &[false],
                    Held::No
                    | Held::Here
                    | Held::Elsewhere
                    | Held::Forwarded
                    | Held::Tapped
                    | Held::Waiting(_) => &[],
                }
            }
        }
    }

    /// Sends waiting modifiers before the input they modify, including clicks and scrolls.
    pub fn reports(
        &mut self,
        message: ClientMessage,
        kept: &[Shortcut],
    ) -> impl Iterator<Item = ClientMessage> + use<> {
        let needs_modifiers = match message {
            ClientMessage::Pointer { buttons, .. } => buttons != MouseButtons::default(),
            ClientMessage::Keypress { pressed: true, .. }
            | ClientMessage::Wheel { .. }
            | ClientMessage::Scroll { .. } => true,
            _ => false,
        };
        let mut reports = Vec::new();
        if needs_modifiers {
            self.press_modifiers(kept, &mut reports);
        }
        reports.into_iter().chain([message])
    }

    /// Returns when a held Control key first needs a report without further input.
    pub fn control_at(&self) -> Option<Instant> {
        self.held.iter().find_map(|&(_, held)| match held {
            Held::Pending(_, at) => at,
            _ => None,
        })
    }

    /// Presses the Control keys still held after the wait for Escape.
    pub fn controls_due(
        &mut self,
        now: Instant,
        kept: &[Shortcut],
    ) -> impl Iterator<Item = ClientMessage> {
        let mut reports = Vec::new();
        if self.control_at().is_some_and(|at| at <= now) {
            self.press_modifiers(kept, &mut reports);
        }
        reports.into_iter()
    }

    fn press_modifiers(&mut self, kept: &[Shortcut], reports: &mut Vec<ClientMessage>) {
        while let Some((key, code)) = self.held.iter().find_map(|&(key, held)| match (key, held) {
            (Usage::Keyboard(key), Held::Waiting(code) | Held::Pending(code, _)) => {
                Some((key, code))
            }
            _ => None,
        }) {
            self.set(key, Held::There(code));
            self.part_shortcuts(kept, reports);
            reports.push(ClientMessage::Keypress { key, pressed: true });
        }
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
pub(crate) mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::AbsoluteCoordinate;
    use winit::dpi::PhysicalPosition;

    pub(crate) fn stroke(code: KeyCode, state: ElementState) -> Stroke {
        Stroke {
            position: Position::try_from(WireKey::Code(code)).unwrap(),
            meant: Some(code),
            paste: None,
            state,
            source: Source::Window(ModifiersState::empty()),
            alt_gr: false,
            #[cfg(target_os = "linux")]
            super_tap: false,
        }
    }

    /// Follows the same handover, shortcut and report order as the viewer.
    pub(crate) fn deliver(
        keys: &mut Keys,
        stroke: Stroke,
        kept: &[Shortcut],
    ) -> Vec<ClientMessage> {
        if !keys.take(stroke.key(), stroke.state, false) {
            return Vec::new();
        }
        keys.route(stroke, kept, true, false)
    }

    #[gtest]
    fn native_modifier_changes_release_a_transferred_shift() -> googletest::Result<()> {
        use ElementState::{Pressed, Released};
        use KeyCode::{AltLeft, KeyA, KeyD, ShiftLeft};

        let shift_usage = keymap::usage(ShiftLeft).or_fail()?;
        let alt_usage = keymap::usage(AltLeft).or_fail()?;
        let a_usage = keymap::usage(KeyA).or_fail()?;
        let d_usage = keymap::usage(KeyD).or_fail()?;
        let release = |key| ClientMessage::Keypress {
            key,
            pressed: false,
        };

        let shift = stroke(ShiftLeft, Pressed);
        let letter = stroke(KeyA, Pressed);
        let mut keys = Keys::default();
        expect_that!(deliver(&mut keys, shift, &[]), len(eq(1)));
        expect_that!(deliver(&mut keys, letter, &[]), len(eq(1)));
        expect_that!(
            keys.release_unconfirmed(&[shift_usage, a_usage], &[]),
            is_empty()
        );
        expect_that!(
            keys.release_inactive_modifiers(ModifiersState::SHIFT, &[]),
            is_empty()
        );
        expect_that!(
            keys.release_inactive_modifiers(ModifiersState::empty(), &[]),
            elements_are![eq(&release(shift_usage))]
        );
        expect_that!(keys.held(a_usage), eq(Held::There(KeyA)));
        expect_that!(
            keys.release_inactive_modifiers(ModifiersState::empty(), &[]),
            is_empty()
        );

        // Reconciling a transferred Shift release must part Alt+D before releasing Shift.
        let kept = ["Alt+D".parse()?];
        for reconcile_by_modifiers in [true, false] {
            let mut keys = Keys::default();
            expect_that!(deliver(&mut keys, shift, &kept), len(eq(1)));
            expect_that!(keys.release_unconfirmed(&[shift_usage], &kept), is_empty());
            expect_that!(
                deliver(&mut keys, stroke(AltLeft, Pressed), &kept),
                is_empty()
            );
            expect_that!(deliver(&mut keys, stroke(KeyD, Pressed), &kept), len(eq(2)));
            let released = if reconcile_by_modifiers {
                keys.release_inactive_modifiers(ModifiersState::ALT, &kept)
            } else {
                keys.release_unconfirmed(&[alt_usage, d_usage], &kept)
            };
            expect_that!(
                released,
                elements_are![eq(&release(d_usage)), eq(&release(shift_usage))]
            );
            expect_that!(keys.held(d_usage), eq(Held::Elsewhere));
            expect_that!(keys.held(alt_usage), eq(Held::There(AltLeft)));
            expect_that!(
                deliver(&mut keys, stroke(KeyD, Released), &kept),
                is_empty()
            );
            expect_that!(
                deliver(&mut keys, stroke(AltLeft, Released), &kept),
                elements_are![eq(&release(alt_usage))]
            );
            expect_that!(keys.has_presses(), eq(false));
        }
        Ok(())
    }

    #[gtest]
    fn brightness_repeats_only_for_the_session_that_took_the_press() -> googletest::Result<()> {
        use ElementState::{Pressed, Released};
        use KeyCode::AltLeft;

        let mut keys = Keys::default();
        let alt = stroke(AltLeft, Pressed);
        assert_that!(deliver(&mut keys, alt, &[]), is_empty());
        let (code, key) = keymap::resolve(None, &Key::Named(NamedKey::BrightnessUp)).or_fail()?;
        assert_that!(code, none());
        let brighter = Stroke {
            position: Position::BrightnessUp,
            meant: None,
            paste: None,
            state: Pressed,
            source: Source::Window(ModifiersState::ALT),
            alt_gr: false,
            #[cfg(target_os = "linux")]
            super_tap: false,
        };
        let round_trip: Stroke = serde_json::from_slice(&serde_json::to_vec(&brighter)?)?;
        expect_that!(round_trip.code(), none());
        expect_that!(round_trip.key(), eq(key));
        let press = ClientMessage::Keypress {
            key: keymap::usage(AltLeft).or_fail()?,
            pressed: true,
        };
        let tap = ClientMessage::TapMediaKey(MediaKey::BrightnessUp);
        expect_that!(
            deliver(&mut keys, brighter, &[]),
            elements_are![eq(&press), eq(&tap)]
        );
        assert!(keys.take(key, Pressed, true) && keys.repeats(key));
        expect_that!(
            keys.route(brighter, &[], true, false),
            elements_are![eq(&tap)]
        );
        keys.end_session();
        expect_that!(keys.take(key, Pressed, true), eq(false));
        expect_that!(keys.take(key, Released, false), eq(false));
        expect_that!(keys.repeats(key), eq(false));
        Ok(())
    }

    #[gtest]
    fn a_kept_shortcut_sends_neither_the_letter_nor_a_modifier_tap() {
        use ElementState::{Pressed, Released};
        use KeyCode::{AltLeft, AltRight, ControlRight, KeyD, KeyE};

        let kept = ["Alt+D", "Ctrl+Alt+D"].map(|text| text.parse().unwrap());
        for alt in [AltLeft, AltRight] {
            for order in [[alt, KeyD], [KeyD, alt]] {
                let mut keys = Keys::default();
                for code in [ControlRight, alt, KeyD] {
                    expect_that!(deliver(&mut keys, stroke(code, Pressed), &kept), is_empty());
                }
                expect_that!(
                    keys.take(keymap::usage(KeyD).unwrap(), Pressed, true),
                    eq(false)
                );
                for code in [ControlRight, order[0], order[1]] {
                    expect_that!(
                        deliver(&mut keys, stroke(code, Released), &kept),
                        is_empty()
                    );
                }
                // The next shortcut still works with the same keys.
                let mut sent = Vec::new();
                for (code, state) in [
                    (alt, Pressed),
                    (KeyE, Pressed),
                    (KeyE, Released),
                    (alt, Released),
                ] {
                    sent.extend(deliver(&mut keys, stroke(code, state), &kept));
                }
                let press = |code, pressed| ClientMessage::Keypress {
                    key: keymap::usage(code).unwrap(),
                    pressed,
                };
                expect_that!(
                    sent,
                    elements_are![
                        eq(&press(alt, true)),
                        eq(&press(KeyE, true)),
                        eq(&press(KeyE, false)),
                        eq(&press(alt, false))
                    ]
                );
            }
        }
    }

    #[gtest]
    fn a_letter_follows_the_layout_and_alt_gr_is_not_alt() {
        use ElementState::{Pressed, Released};
        use KeyCode::{AltLeft, AltRight, KeyD, KeyE};

        let kept = ["Alt+D".parse().unwrap()];
        let mut keys = Keys::default();
        let d = Stroke {
            meant: Some(KeyD),
            ..stroke(KeyE, Pressed)
        };
        for event in [
            stroke(AltLeft, Pressed),
            d,
            stroke(AltLeft, Released),
            stroke(KeyE, Released),
        ] {
            expect_that!(deliver(&mut keys, event, &kept), is_empty());
        }
        let sticky = Stroke {
            source: Source::Window(ModifiersState::ALT),
            ..d
        };
        expect_that!(deliver(&mut keys, sticky, &kept), is_empty());
        expect_that!(
            deliver(&mut keys, stroke(KeyE, Released), &kept),
            is_empty()
        );

        let alt_gr = Stroke {
            alt_gr: true,
            ..stroke(AltRight, Pressed)
        };
        for event in [
            alt_gr,
            d,
            stroke(KeyE, Released),
            stroke(AltRight, Released),
        ] {
            expect_that!(deliver(&mut keys, event, &kept), len(eq(1)));
        }
    }

    #[gtest]
    fn no_order_of_alt_shift_and_d_assembles_alt_d_on_the_target() {
        use ElementState::{Pressed, Released};
        use KeyCode::{AltLeft, KeyD, ShiftLeft};

        let kept = ["Alt+D".parse().unwrap()];
        // Each step toggles one of the three keys, including while the other two are down.
        for steps in 0..3_usize.pow(8) {
            let mut keys = Keys::default();
            let mut down = [false; 3];
            let mut there = Vec::new();
            for step in 0..8 {
                let index = (steps / 3_usize.pow(step)) % 3;
                down[index] = !down[index];
                let code = [AltLeft, ShiftLeft, KeyD][index];
                let event = stroke(code, if down[index] { Pressed } else { Released });
                for report in deliver(&mut keys, event, &kept) {
                    let ClientMessage::Keypress { key, pressed } = report else {
                        panic!("unexpected report");
                    };
                    assert_ne!(there.contains(&key), pressed, "{steps} at {step}");
                    there.retain(|held| *held != key);
                    if pressed {
                        there.push(key);
                    }
                    let has = |code| there.contains(&keymap::usage(code).unwrap());
                    assert!(
                        !(has(AltLeft) && !has(ShiftLeft) && has(KeyD)),
                        "{steps} at {step}"
                    );
                }
            }
        }
    }

    #[gtest]
    fn waiting_modifiers_follow_the_press_order_and_never_complete_ctrl_d() {
        use ElementState::{Pressed, Released};
        use KeyCode::{ControlLeft, KeyD, KeyE, SuperLeft};

        let kept = ["Ctrl+D".parse().unwrap()];
        let press = |code, pressed| ClientMessage::Keypress {
            key: keymap::usage(code).unwrap(),
            pressed,
        };
        for (first, second) in [(SuperLeft, ControlLeft), (ControlLeft, SuperLeft)] {
            let mut keys = Keys::default();
            let mut sent = Vec::new();
            for code in [KeyD, first, second, KeyE] {
                sent.extend(deliver(&mut keys, stroke(code, Pressed), &kept));
            }
            let mut expected = vec![press(KeyD, true)];
            if first == ControlLeft {
                expected.push(press(KeyD, false));
            }
            expected.extend([press(first, true), press(second, true), press(KeyE, true)]);
            expect_that!(sent, eq(&expected));

            // Lifting Super can also expose Ctrl+D on the target.
            let mut release = vec![press(SuperLeft, false)];
            if first == SuperLeft {
                release.insert(0, press(KeyD, false));
            }
            expect_that!(
                deliver(&mut keys, stroke(SuperLeft, Released), &kept),
                eq(&release)
            );
        }
    }

    #[gtest]
    fn leaving_full_screen_cannot_uncover_a_kept_key() {
        use ElementState::Pressed;
        use KeyCode::{ControlLeft, Escape, KeyD};

        let mut keys = Keys::default();
        let kept = ["D".parse().unwrap()];
        for code in [ControlLeft, KeyD] {
            expect_that!(deliver(&mut keys, stroke(code, Pressed), &kept), len(eq(1)));
        }
        let escape = stroke(Escape, Pressed);
        assert!(keys.exits(escape, false));
        let released = keys.take_exit(escape, &kept);
        let release = |code| ClientMessage::Keypress {
            key: keymap::usage(code).unwrap(),
            pressed: false,
        };
        expect_that!(
            released,
            elements_are![eq(&release(KeyD)), eq(&release(ControlLeft))]
        );
    }

    #[gtest]
    fn a_native_exit_never_turns_into_a_remote_escape() {
        use ElementState::{Pressed, Released};
        use KeyCode::Escape;
        let mut keys = Keys::default();
        let event = Stroke {
            source: Source::Captured { exit: true },
            ..stroke(Escape, Pressed)
        };
        assert!(keys.exits(event, false));
        expect_that!(keys.take_exit(event, &[]), is_empty());
        expect_that!(keys.take(event.key(), Pressed, true), eq(false));
        expect_that!(keys.take(event.key(), Released, false), eq(false));
        // A queued press may arrive after the window has already been restored.
        expect_that!(deliver(&mut keys, event, &[]), is_empty());
    }

    #[gtest]
    fn a_click_flushes_only_modifiers_that_are_still_held() {
        let kept = ["Ctrl+Alt+D".parse().unwrap()];
        let mut keys = Keys::default();
        let alt = stroke(KeyCode::AltLeft, ElementState::Pressed);
        let ctrl = stroke(KeyCode::ControlLeft, ElementState::Pressed);
        for event in [alt, ctrl] {
            expect_that!(deliver(&mut keys, event, &kept), is_empty());
        }
        let click = ClientMessage::Pointer {
            x: AbsoluteCoordinate::FIRST,
            y: AbsoluteCoordinate::FIRST,
            buttons: MouseButtons::PRIMARY,
        };
        let sent: Vec<_> = keys.reports(click.clone(), &kept).collect();
        let press = |key| ClientMessage::Keypress { key, pressed: true };
        expect_that!(
            sent,
            elements_are![
                eq(&press(keymap::usage(KeyCode::AltLeft).unwrap())),
                eq(&press(keymap::usage(KeyCode::ControlLeft).unwrap())),
                eq(&click)
            ]
        );
        keys.end_session();
        let sent: Vec<_> = keys.reports(click.clone(), &kept).collect();
        expect_that!(sent, elements_are![eq(&click)]);
    }

    #[gtest]
    fn a_switch_takes_neither_a_waiting_modifier_nor_a_kept_key_along() {
        use ElementState::{Pressed, Released};
        use KeyCode::{AltLeft, KeyD};

        let kept = ["Alt+D".parse().unwrap()];
        for pressed in [vec![AltLeft], vec![AltLeft, KeyD]] {
            let mut keys = Keys::default();
            for &code in &pressed {
                expect_that!(deliver(&mut keys, stroke(code, Pressed), &kept), is_empty());
            }
            keys.leave();
            for code in pressed {
                expect_that!(deliver(&mut keys, stroke(code, Pressed), &[]), is_empty());
                expect_that!(deliver(&mut keys, stroke(code, Released), &[]), is_empty());
            }
        }
    }

    #[gtest]
    fn a_desktop_shortcut_can_take_the_letter_without_telling_the_viewer() {
        // A desktop's shortcuts begin with one of these keys, not with any other.
        // ast-grep-ignore: no-hand-listed-enum-variants
        for code in [KeyCode::AltLeft, KeyCode::SuperLeft, KeyCode::ControlLeft] {
            let mut keys = Keys::default();
            let kept = ["Ctrl+D".parse().unwrap()];
            for state in [ElementState::Pressed, ElementState::Released] {
                expect_that!(deliver(&mut keys, stroke(code, state), &kept), is_empty());
            }
        }
    }

    #[gtest]
    fn the_lock_shortcut_stays_local_without_a_setting() {
        let (modifiers, key) = if cfg!(any(windows, target_os = "linux")) {
            (ModifiersState::SUPER, KeyCode::KeyL)
        } else {
            (
                ModifiersState::CONTROL | ModifiersState::SUPER,
                KeyCode::KeyQ,
            )
        };
        let mut keys = Keys::default();
        let command = stroke(KeyCode::SuperLeft, ElementState::Pressed);
        expect_that!(deliver(&mut keys, command, &[]), is_empty());
        let event = Stroke {
            source: Source::Window(modifiers),
            ..stroke(key, ElementState::Pressed)
        };
        expect_that!(deliver(&mut keys, event, &[]), is_empty());
        expect_that!(
            deliver(
                &mut keys,
                stroke(KeyCode::SuperLeft, ElementState::Released),
                &[]
            ),
            is_empty()
        );
    }

    #[cfg(target_os = "linux")]
    #[gtest]
    fn only_a_lone_super_taps_the_remote_key() -> googletest::Result<()> {
        use ElementState::{Pressed, Released};
        use KeyCode::{KeyD, KeyL, SuperLeft, SuperRight};

        let kept = ["Super+D".parse()?];
        for code in [SuperLeft, SuperRight] {
            let command = stroke(code, Pressed);
            let key = keymap::usage(code).or_fail()?;
            let press = || {
                let mut keys = Keys::default();
                assert!(keys.take(key, Pressed, false));
                assert!(keys.wait_for_super(Stroke {
                    super_tap: true,
                    ..command
                }));
                keys
            };
            let mut keys = press();
            expect_that!(
                deliver(&mut keys, stroke(code, Released), &kept),
                elements_are![
                    eq(&ClientMessage::Keypress { key, pressed: true }),
                    eq(&ClientMessage::Keypress {
                        key,
                        pressed: false
                    })
                ]
            );
            for letter in [KeyD, KeyL] {
                let mut keys = press();
                keys.cancel_super_tap();
                let next = Stroke {
                    source: Source::Window(ModifiersState::SUPER),
                    ..stroke(letter, Pressed)
                };
                assert!(keys.take(next.key(), Pressed, false));
                let locks = keys.take_lock(next);
                expect_that!(locks, eq(letter == KeyL));
                if !locks {
                    expect_that!(keys.route(next, &kept, true, false), is_empty());
                }
                expect_that!(keys.take(next.key(), Pressed, true), eq(false));
                expect_that!(
                    deliver(&mut keys, stroke(letter, Released), &kept),
                    is_empty()
                );
                expect_that!(
                    deliver(&mut keys, stroke(code, Released), &kept),
                    is_empty()
                );
            }
            // A key with no report still cancels the tap.
            let mut keys = press();
            keys.cancel_super_tap();
            expect_that!(
                deliver(&mut keys, stroke(code, Released), &kept),
                is_empty()
            );

            let mut keys = press();
            keys.end_session();
            expect_that!(
                deliver(&mut keys, stroke(code, Released), &kept),
                is_empty()
            );
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[gtest]
    fn locking_uses_the_desktops_modifiers_even_when_alt_and_super_trade_places() {
        use ElementState::{Pressed, Released};
        use KeyCode::{AltLeft, KeyL, SuperLeft};

        for physical in [Some(AltLeft), None] {
            let mut keys = Keys::default();
            if let Some(code) = physical {
                expect_that!(deliver(&mut keys, stroke(code, Pressed), &[]), is_empty());
            }
            let letter = Stroke {
                source: Source::Window(ModifiersState::SUPER),
                ..stroke(KeyL, Pressed)
            };
            assert!(keys.take(letter.key(), Pressed, false));
            expect_that!(keys.take_lock(letter), eq(true));
            expect_that!(keys.take(letter.key(), Pressed, true), eq(false));
            expect_that!(keys.take(letter.key(), Released, false), eq(false));
            if let Some(code) = physical {
                expect_that!(deliver(&mut keys, stroke(code, Released), &[]), is_empty());
            }
        }

        let mut keys = Keys::default();
        expect_that!(
            deliver(&mut keys, stroke(SuperLeft, Pressed), &[]),
            is_empty()
        );
        let letter = Stroke {
            source: Source::Window(ModifiersState::ALT),
            ..stroke(KeyL, Pressed)
        };
        expect_that!(keys.take_lock(letter), eq(false));
    }

    #[cfg(target_os = "linux")]
    #[gtest]
    fn desktop_shortcuts_reach_the_target_in_press_order() {
        use ElementState::{Pressed, Released};
        use KeyCode::{AltLeft, KeyE, SuperLeft, Tab};

        for (modifier, letter) in [(SuperLeft, KeyE), (AltLeft, Tab)] {
            let mut keys = Keys::default();
            let first = stroke(modifier, Pressed);
            assert!(keys.take(first.key(), Pressed, false));
            if !keys.wait_for_super(Stroke {
                super_tap: true,
                ..first
            }) {
                expect_that!(keys.route(first, &[], true, false), is_empty());
            }
            let mut sent = deliver(&mut keys, stroke(letter, Pressed), &[]);
            sent.extend(deliver(&mut keys, stroke(letter, Released), &[]));
            sent.extend(deliver(&mut keys, stroke(modifier, Released), &[]));
            let report = |code, pressed| ClientMessage::Keypress {
                key: keymap::usage(code).unwrap(),
                pressed,
            };
            expect_that!(
                sent,
                elements_are![
                    eq(&report(modifier, true)),
                    eq(&report(letter, true)),
                    eq(&report(letter, false)),
                    eq(&report(modifier, false))
                ]
            );
        }
    }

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
                reports.extend(keys.route(stroke(code, state), &[], true, true));
            };

            // Ctrl+Escape leaves no Windows key tap behind.
            send(&mut keys, &mut reports, code, control, Pressed);
            assert!(keys.exits(stroke(Escape, Pressed), false));
            assert_that!(keys.take_exit(stroke(Escape, Pressed), &[]), is_empty());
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
            reports.extend(keys.reports(up.clone(), &[]));
            reports.extend(keys.reports(click.clone(), &[]));
            reports.extend(keys.reports(up.clone(), &[]));
            send(&mut keys, &mut reports, code, control, Released);
            expect_that!(
                reports,
                elements_are![eq(&up), eq(&down), eq(&click), eq(&up), eq(&released)]
            );
            reports.clear();

            for delta in [wheel(0.0, 1.0), touchpad(0.0, 1.0)] {
                let scroll = Scroll::default().add(delta, 1.0, true).next().or_fail()?;
                send(&mut keys, &mut reports, code, control, Pressed);
                reports.extend(keys.reports(scroll.clone(), &[]));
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
            reports.extend(keys.reports(click.clone(), &[]));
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
            assert_that!(
                keys.route(stroke(code, Pressed), &[], true, true),
                is_empty()
            );
            let deadline = keys.control_at().or_fail()?;
            expect_that!(deadline, ge(start + EXIT_CHORD));
            expect_that!(keys.controls_due(start, &[]).next(), none());
            let press = ClientMessage::Keypress { key, pressed: true };
            let reports: Vec<_> = keys.controls_due(deadline, &[]).collect();
            expect_that!(reports, elements_are![eq(&press)]);
            expect_that!(keys.control_at(), none());
            assert_that!(keys.take(key, Released, false), eq(true));
            let release = ClientMessage::Keypress {
                key,
                pressed: false,
            };
            expect_that!(
                keys.route(stroke(code, Released), &[], true, true),
                elements_are![eq(&release)]
            );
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
            assert!(keys.exits(stroke(Escape, Pressed), false));
            let released = keys.take_exit(stroke(Escape, Pressed), &[]);
            expect_that!(
                released,
                elements_are![eq(&ClientMessage::Keypress {
                    key: control,
                    pressed: false
                })]
            );

            // The window can be restored before either key comes up.
            expect_that!(keys.take(control, Released, false), eq(false));
            expect_that!(keys.take(escape, Pressed, true), eq(false));
            expect_that!(keys.take(escape, Released, false), eq(false));
            expect_that!(keys.send(KeyA, a, Released, true, false), eq(&[false]));
            expect_that!(keys.take(escape, Pressed, false), eq(true));
            expect_that!(keys.exits(stroke(Escape, Pressed), false), eq(false));
        }
        Ok(())
    }

    #[test]
    fn the_viewer_with_native_focus_matches_escape_with_a_forwarded_control() {
        let mut keys = Keys::default();
        let control = stroke(KeyCode::ControlLeft, ElementState::Pressed);
        assert!(keys.forward(control, false, true));
        let escape = stroke(KeyCode::Escape, ElementState::Pressed);
        assert!(keys.exits(escape, false));
        assert!(keys.forward(
            stroke(KeyCode::ControlLeft, ElementState::Released),
            false,
            false
        ));
    }

    #[gtest]
    fn only_ctrl_escape_leaves_full_screen() -> googletest::Result<()> {
        use ElementState::{Pressed, Released};
        use KeyCode::{ControlLeft, Escape, F11, ShiftLeft};

        let mut keys = Keys::default();
        let shift = keymap::usage(ShiftLeft).or_fail()?;
        let control = keymap::usage(ControlLeft).or_fail()?;
        assert_that!(keys.take(control, Pressed, false), eq(true));
        expect_that!(keys.exits(stroke(F11, Pressed), false), eq(false));
        expect_that!(keys.exits(stroke(Escape, Pressed), true), eq(false));
        expect_that!(keys.exits(stroke(Escape, Released), false), eq(false));
        assert_that!(keys.take(shift, Pressed, false), eq(true));
        expect_that!(keys.exits(stroke(Escape, Pressed), false), eq(false));
        keys.send(ShiftLeft, shift, Released, false, false);

        // A prompt took Control, so there is nothing to release on the other computer.
        assert!(keys.exits(stroke(Escape, Pressed), false));
        expect_that!(keys.take_exit(stroke(Escape, Pressed), &[]), is_empty());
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

    fn typed(code: KeyCode, logical: &Key) -> Stroke {
        Stroke {
            paste: PasteKey::of(code, logical),
            ..stroke(code, ElementState::Pressed)
        }
    }

    #[gtest]
    fn a_quick_paste_in_full_screen_includes_control() {
        use ElementState::{Pressed, Released};
        use KeyCode::{ControlLeft, KeyV};

        let mut keys = Keys::default();
        let control = stroke(ControlLeft, Pressed);
        assert!(keys.take(control.key(), Pressed, false));
        expect_that!(keys.route(control, &[], true, true), is_empty());
        let v = typed(KeyV, &Key::Character("v".into()));
        let reports = deliver(&mut keys, v, &[]);
        let press = |key| ClientMessage::Keypress { key, pressed: true };
        assert_that!(
            reports,
            elements_are![
                eq(&press(keymap::usage(ControlLeft).unwrap())),
                eq(&press(keymap::usage(KeyV).unwrap()))
            ]
        );
        let shortcut = if keymap::COMMAND_IS_CONTROL {
            PasteShortcut::CommandV
        } else {
            PasteShortcut::ControlV
        };
        expect_that!(keys.paste(v, &reports[0]), none());
        expect_that!(
            keys.paste(v, &reports[1]),
            some(eq((keymap::usage(KeyV).unwrap(), shortcut)))
        );
        let up = Stroke {
            state: Released,
            ..v
        };
        let reports = deliver(&mut keys, up, &[]);
        assert_that!(reports, len(eq(1)));
        expect_that!(keys.paste(up, &reports[0]), none());
    }

    #[gtest]
    fn keeping_paste_here_sends_neither_key() {
        use ElementState::{Pressed, Released};
        use KeyCode::{ControlLeft, KeyV};

        let kept = ["Ctrl+V".parse().unwrap()];
        let mut keys = Keys::default();
        for event in [
            stroke(ControlLeft, Pressed),
            typed(KeyV, &Key::Character("v".into())),
            stroke(ControlLeft, Released),
            stroke(KeyV, Released),
        ] {
            expect_that!(deliver(&mut keys, event, &kept), is_empty());
        }
    }

    /// Extra modifiers, a different letter at the V position and a keypad digit grant no permission.
    #[gtest]
    fn the_shortcuts_that_paste_are_known() {
        use ElementState::Pressed;
        use KeyCode::{
            ControlLeft, Insert, KeyC, KeyV, Numpad0, Period, ShiftLeft, ShiftRight, SuperRight,
        };
        use PasteShortcut::{CommandV, ControlV, ShiftInsert};

        let (control, command) = if keymap::COMMAND_IS_CONTROL {
            (CommandV, ControlV)
        } else {
            (ControlV, CommandV)
        };
        let text = |s: &str| Key::Character(s.into());
        let insert = Key::Named(NamedKey::Insert);
        for (held, code, logical, expected) in [
            (ControlLeft, KeyV, text("v"), Some(control)),
            (SuperRight, KeyV, text("V"), Some(command)),
            (ShiftRight, Insert, insert.clone(), Some(ShiftInsert)),
            (ShiftLeft, Numpad0, insert, Some(ShiftInsert)),
            (ControlLeft, Period, text("v"), Some(control)),
            (ControlLeft, KeyV, text("м"), None),
            (ShiftRight, Numpad0, text("0"), None),
            (ShiftLeft, KeyV, text("V"), None),
            (ControlLeft, KeyC, text("c"), None),
            (ControlLeft, Insert, text(""), None),
        ] {
            let mut keys = Keys::default();
            let event = typed(code, &logical);
            let press = ClientMessage::Keypress {
                key: keymap::usage(code).unwrap(),
                pressed: true,
            };
            expect_that!(keys.paste(event, &press), none());
            deliver(&mut keys, stroke(held, Pressed), &[]);
            let reports = deliver(&mut keys, event, &[]);
            let paste = reports.iter().find_map(|report| keys.paste(event, report));
            let expected = expected.map(|shortcut| (keymap::usage(code).unwrap(), shortcut));
            expect_that!(paste, eq(expected), "{held:?} {code:?}");
            keys.leave();
            expect_that!(keys.paste(event, &press), none());
        }
        let v = typed(KeyV, &text("v"));
        let alt_gr = Stroke {
            alt_gr: true,
            ..stroke(KeyCode::AltRight, Pressed)
        };
        for extra in [
            stroke(KeyCode::AltLeft, Pressed),
            stroke(ShiftRight, Pressed),
            stroke(SuperRight, Pressed),
            alt_gr,
        ] {
            let mut keys = Keys::default();
            deliver(&mut keys, stroke(ControlLeft, Pressed), &[]);
            deliver(&mut keys, extra, &[]);
            for report in deliver(&mut keys, v, &[]) {
                expect_that!(keys.paste(v, &report), none());
            }
        }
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
