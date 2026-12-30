//! Windows delivers modifiers and pointer actions to the window in input order.
//! Only a key withheld from Windows needs a place among them.

use std::collections::{HashMap, VecDeque};

use jetkvm_desktop_client::hid::MouseButtons;
use jetkvm_desktop_client::state::GuestOs;
use winit::event::ElementState;
use winit::keyboard::{KeyCode, ModifiersState};

use super::{Destination, destination};
use crate::input::{Keys, Stroke};
use crate::keymap::Usage;
use crate::shortcut::{MODIFIERS, Shortcut};

/// Limit outstanding input as in the session, plus one release per captured key.
const PRESS_LIMIT: usize = 256;

#[derive(Default)]
pub(super) struct Capture {
    /// Whether desktop shortcuts go to the target.
    pub shortcuts: bool,
    /// Whether `Ctrl+Escape` exits full screen or lets go of the mouse.
    pub can_exit: bool,
    pub media_key_system: Option<GuestOs>,
    /// Windows owns a press without a captured stroke, including its repeats.
    down: HashMap<Usage, Option<Stroke>>,
    pending: VecDeque<Captured>,
}

struct Captured {
    stroke: Stroke,
    time: u32,
    held: ModifiersState,
    buttons: MouseButtons,
}

#[derive(Clone, Copy)]
pub(super) enum Change {
    Modifier(ModifiersState, ElementState),
    Button(MouseButtons, ElementState),
}

#[derive(Clone, Copy)]
pub(super) struct Key {
    pub code: KeyCode,
    pub logical: Option<KeyCode>,
    pub state: ElementState,
    pub time: u32,
    pub held: ModifiersState,
    pub buttons: MouseButtons,
}

impl Capture {
    pub fn begin(&mut self, keys: &Keys) {
        self.down = keys.down().map(|key| (key, None)).collect();
    }

    pub fn has_presses(&self, keys: &Keys) -> bool {
        keys.down()
            .any(|key| self.down.get(&key).is_some_and(Option::is_some))
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Returns whether Windows must leave this event to the viewer.
    pub fn take(&mut self, event: Key, kept: &[Shortcut], foreground: bool) -> bool {
        let Key {
            code,
            logical,
            state,
            time,
            held,
            buttons,
        } = event;
        let Some(key) = Usage::of(code) else {
            return false;
        };
        let stroke = if state.is_pressed() {
            if let Some(owner) = self.down.get(&key) {
                return owner.is_some();
            }
            let active = (foreground && (self.shortcuts || self.can_exit)).then_some(self.can_exit);
            let owner = active.and_then(|full| {
                if !key.supported(self.media_key_system)
                    || self.pending.len() >= PRESS_LIMIT
                    || MODIFIERS.iter().any(|&(place, _)| place == code)
                    || held.super_key()
                    || code == KeyCode::Delete && held.control_key() && held.alt_key()
                {
                    return None;
                }
                let to = destination(kept, held, logical.unwrap_or(code), full);
                (to == Destination::Exit || (self.shortcuts && to != Destination::Desktop))
                    .then(|| Stroke::from_hook(code, key, logical, to == Destination::Exit))
            });
            self.down.insert(key, owner);
            owner
        } else {
            self.down.remove(&key).flatten()
        };
        let Some(mut stroke) = stroke else {
            return false;
        };
        stroke.state = state;
        self.pending.push_back(Captured {
            stroke,
            time,
            held,
            buttons,
        });
        true
    }

    /// Windows posts the wake before older hardware messages and its millisecond clock wraps.
    pub fn pop(&mut self, before: Option<u32>, change: Option<Change>) -> Option<Stroke> {
        self.pending
            .pop_front_if(|key| {
                let Some(time) = before else {
                    return true;
                };
                if time == key.time {
                    // The key came first if the hook still saw the old state.
                    return match change {
                        Some(Change::Modifier(modifier, state)) => {
                            key.held.contains(modifier) != state.is_pressed()
                        }
                        Some(Change::Button(button, state)) => {
                            key.buttons.with(button, state.is_pressed()) != key.buttons
                        }
                        None => false,
                    };
                }
                time.wrapping_sub(key.time).cast_signed() > 0
            })
            .map(|key| key.stroke)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::tests::{deliver, stroke};
    use crate::keymap::usage;
    use ElementState::{Pressed, Released};
    use KeyCode::{ControlLeft, Escape, KeyD, KeyV, ShiftLeft, Space};
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::{AbsoluteCoordinate, ClientMessage};

    fn event(code: KeyCode, state: ElementState, time: u32) -> Key {
        Key {
            code,
            logical: Some(code),
            state,
            time,
            held: ModifiersState::empty(),
            buttons: MouseButtons::default(),
        }
    }

    fn start(keys: &Keys) -> Capture {
        let mut capture = Capture::default();
        capture.begin(keys);
        (capture.shortcuts, capture.can_exit) = (true, true);
        capture
    }

    #[gtest]
    fn captured_media_keys_send_one_tap_even_when_held() {
        let mut keys = Keys::default();
        let mut capture = start(&keys);
        capture.media_key_system = Some(GuestOs::Linux);
        let mut reports = Vec::new();
        for state in [Pressed, Pressed, Released] {
            let play = event(KeyCode::MediaPlayPause, state, 1);
            assert_that!(capture.take(play, &[], true), eq(true));
            while let Some(stroke) = capture.pop(None, None) {
                reports.extend(deliver(&mut keys, stroke, &[]));
            }
        }
        let tap = ClientMessage::TapMediaKey(jetkvm_desktop_client::hid::MediaKey::PlayPause);
        expect_that!(reports, elements_are![eq(&tap)]);
        expect_that!(keys.down().next(), none());
    }

    #[gtest]
    fn a_media_key_keeps_its_owner_when_receiver_support_changes() {
        let mut capture = start(&Keys::default());
        let stop = |state| event(KeyCode::MediaStop, state, 1);
        capture.media_key_system = Some(GuestOs::MacOs);
        expect_that!(capture.take(stop(Pressed), &[], true), eq(false));
        capture.media_key_system = Some(GuestOs::Windows);
        expect_that!(capture.take(stop(Pressed), &[], true), eq(false));
        expect_that!(capture.take(stop(Released), &[], true), eq(false));
        expect_that!(capture.has_pending(), eq(false));

        expect_that!(capture.take(stop(Pressed), &[], true), eq(true));
        capture.media_key_system = Some(GuestOs::MacOs);
        expect_that!(capture.take(stop(Pressed), &[], true), eq(true));
        expect_that!(capture.take(stop(Released), &[], true), eq(true));
        expect_that!(
            capture.pop(None, None).map(|key| key.state),
            some(eq(Pressed))
        );
        expect_that!(
            capture.pop(None, None).map(|key| key.state),
            some(eq(Released))
        );
        expect_that!(capture.take(stop(Pressed), &[], true), eq(false));
    }

    #[gtest]
    fn entering_full_screen_with_shift_down_leaves_its_release_to_the_window() {
        let mut keys = Keys::default();
        let shift = stroke(ShiftLeft, Pressed);
        expect_that!(deliver(&mut keys, shift, &[]), len(eq(1)));
        let mut capture = start(&keys);
        expect_that!(
            capture.take(event(ShiftLeft, Released, 1), &[], true),
            eq(false)
        );
        expect_that!(
            deliver(&mut keys, stroke(ShiftLeft, Released), &[]),
            elements_are![eq(&ClientMessage::Keypress {
                key: usage(ShiftLeft).unwrap(),
                pressed: false
            })]
        );
        expect_that!(capture.has_pending(), eq(false));
    }

    #[gtest]
    fn capture_leaves_an_inherited_press_until_its_real_release() -> googletest::Result<()> {
        let mut keys = Keys::default();
        let key = stroke(KeyD, Pressed).key;
        keys.inherit(key, Pressed);
        let mut capture = start(&keys);
        for state in [Pressed, Released] {
            expect_that!(capture.take(event(KeyD, state, 1), &[], true), eq(false));
            expect_that!(deliver(&mut keys, stroke(KeyD, state), &[]), is_empty());
        }
        expect_that!(capture.take(event(KeyD, Pressed, 2), &[], true), eq(true));
        let next = capture.pop(None, None).or_fail()?;
        expect_that!(deliver(&mut keys, next, &[]), len(eq(1)));
        Ok(())
    }

    #[gtest]
    fn a_queued_ctrl_click_stays_between_the_two_native_control_events() {
        let mut keys = Keys::default();
        let mut capture = start(&keys);
        for state in [Pressed, Released] {
            expect_that!(
                capture.take(event(ControlLeft, state, 1), &[], true),
                eq(false)
            );
        }
        expect_that!(capture.pop(None, None), none());
        let control = stroke(ControlLeft, Pressed);
        let pointer = |buttons| ClientMessage::Pointer {
            x: AbsoluteCoordinate::FIRST,
            y: AbsoluteCoordinate::FIRST,
            buttons,
        };
        let down = pointer(MouseButtons::PRIMARY);
        let up = pointer(MouseButtons::default());
        let mut reports = deliver(&mut keys, control, &[]);
        reports.extend(keys.reports(down.clone(), &[]));
        reports.extend(keys.reports(up.clone(), &[]));
        reports.extend(deliver(&mut keys, stroke(ControlLeft, Released), &[]));
        let ctrl = |pressed| ClientMessage::Keypress {
            key: usage(ControlLeft).unwrap(),
            pressed,
        };
        expect_that!(
            reports,
            elements_are![eq(&ctrl(true)), eq(&down), eq(&up), eq(&ctrl(false))]
        );
    }

    #[gtest]
    fn releasing_alt_cannot_move_a_listed_key_to_the_other_computer() -> googletest::Result<()> {
        let mut capture = start(&Keys::default());
        let kept = ["Alt+D".parse()?];
        let shortcut = Key {
            held: ModifiersState::ALT,
            ..event(KeyD, Pressed, 1)
        };
        expect_that!(capture.take(shortcut, &kept, true), eq(false));
        for state in [Pressed, Released] {
            expect_that!(capture.take(event(KeyD, state, 2), &kept, true), eq(false));
        }
        expect_that!(capture.has_pending(), eq(false));
        expect_that!(capture.take(event(KeyD, Pressed, 3), &kept, true), eq(true));
        Ok(())
    }

    #[gtest]
    fn captured_keys_keep_their_place_across_clicks_and_clock_wrap() -> googletest::Result<()> {
        let mut keys = Keys::default();
        let mut capture = start(&keys);
        expect_that!(
            capture.take(event(KeyD, Pressed, u32::MAX), &[], true),
            eq(true)
        );
        expect_that!(capture.pop(Some(u32::MAX - 1), None), none());
        let press = capture.pop(Some(0), None).or_fail()?;
        expect_that!(deliver(&mut keys, press, &[]), len(eq(1)));
        (capture.shortcuts, capture.can_exit) = (false, false);
        expect_that!(capture.has_presses(&keys), eq(true));
        expect_that!(capture.take(event(KeyD, Pressed, 0), &[], true), eq(true));
        expect_that!(capture.take(event(KeyD, Released, 2), &[], true), eq(true));
        expect_that!(capture.pop(Some(1), None), none());
        let release = capture.pop(None, None).or_fail()?;
        expect_that!(release.state, eq(Released));
        expect_that!(deliver(&mut keys, release, &[]), len(eq(1)));
        expect_that!(capture.has_presses(&keys), eq(false));
        Ok(())
    }

    #[gtest]
    fn escape_before_mouse_up_can_cancel_a_drag_in_the_same_tick() -> googletest::Result<()> {
        let mut capture = start(&Keys::default());
        let escape = Key {
            buttons: MouseButtons::PRIMARY,
            ..event(Escape, Pressed, 1)
        };
        expect_that!(capture.take(escape, &[], true), eq(true));
        let up = Change::Button(MouseButtons::PRIMARY, Released);
        let cancel = capture.pop(Some(1), Some(up)).or_fail()?;
        expect_that!(cancel.code, some(eq(Escape)));
        Ok(())
    }

    #[gtest]
    fn escape_after_mouse_up_cannot_cancel_the_drop_in_the_same_tick() -> googletest::Result<()> {
        let mut capture = start(&Keys::default());
        expect_that!(capture.take(event(Escape, Pressed, 1), &[], true), eq(true));
        let up = Change::Button(MouseButtons::PRIMARY, Released);
        expect_that!(capture.pop(Some(1), Some(up)), none());
        let next = capture.pop(None, None).or_fail()?;
        expect_that!(next.code, some(eq(Escape)));
        Ok(())
    }

    #[gtest]
    fn mouse_down_stays_between_space_down_and_up_in_one_tick() -> googletest::Result<()> {
        let mut capture = start(&Keys::default());
        let release = Key {
            buttons: MouseButtons::PRIMARY,
            ..event(Space, Released, 1)
        };
        expect_that!(capture.take(event(Space, Pressed, 1), &[], true), eq(true));
        expect_that!(capture.take(release, &[], true), eq(true));
        let down = Change::Button(MouseButtons::PRIMARY, Pressed);
        let first = capture.pop(Some(1), Some(down)).or_fail()?;
        expect_that!(first.state, eq(Pressed));
        expect_that!(capture.pop(Some(1), Some(down)), none());
        let last = capture.pop(None, None).or_fail()?;
        expect_that!(last.state, eq(Released));
        Ok(())
    }

    #[gtest]
    fn a_pointer_move_in_the_same_tick_cannot_send_v_before_ctrl() -> googletest::Result<()> {
        let mut keys = Keys::default();
        let mut capture = start(&keys);
        let ctrl = ModifiersState::CONTROL;
        let paste = Key {
            held: ctrl,
            ..event(KeyV, Pressed, 1)
        };
        expect_that!(
            capture.take(event(ControlLeft, Pressed, 1), &[], true),
            eq(false)
        );
        expect_that!(capture.take(paste, &[], true), eq(true));

        // Windows delivers the earlier pointer move and then Ctrl before its input queue drains.
        expect_that!(capture.pop(Some(1), None), none());
        expect_that!(
            capture.pop(Some(1), Some(Change::Modifier(ctrl, Pressed))),
            none()
        );
        let control = stroke(ControlLeft, Pressed);
        let mut reports = deliver(&mut keys, control, &[]);
        let letter = capture.pop(None, None).or_fail()?;
        reports.extend(deliver(&mut keys, letter, &[]));
        let paste = reports
            .iter()
            .filter_map(|report| keys.paste(letter, report));
        expect_that!(paste.count(), eq(1));
        let press = |key| ClientMessage::Keypress { key, pressed: true };
        expect_that!(
            reports,
            elements_are![
                eq(&press(usage(ControlLeft).or_fail()?)),
                eq(&press(usage(KeyV).or_fail()?))
            ]
        );
        Ok(())
    }

    #[gtest]
    fn ctrl_escape_in_one_tick_exits_between_the_native_control_events() -> googletest::Result<()> {
        let mut keys = Keys::default();
        let mut capture = start(&keys);
        let ctrl = ModifiersState::CONTROL;
        let escape = Key {
            held: ctrl,
            ..event(Escape, Pressed, 1)
        };
        expect_that!(capture.take(escape, &[], true), eq(true));
        expect_that!(
            capture.pop(Some(1), Some(Change::Modifier(ctrl, Pressed))),
            none()
        );
        let control = stroke(ControlLeft, Pressed);
        expect_that!(deliver(&mut keys, control, &[]), len(eq(1)));
        let exit = capture
            .pop(Some(1), Some(Change::Modifier(ctrl, Released)))
            .or_fail()?;
        expect_that!(keys.take(exit.key, exit.state, false), eq(true));
        expect_that!(
            keys.take_exit(exit, false, &[]),
            some(elements_are![eq(&ClientMessage::Keypress {
                key: usage(ControlLeft).unwrap(),
                pressed: false
            })])
        );
        expect_that!(
            deliver(&mut keys, stroke(ControlLeft, Released), &[]),
            is_empty()
        );
        Ok(())
    }

    #[gtest]
    fn windowed_hold_captures_only_ctrl_escape() -> googletest::Result<()> {
        let mut c = Capture {
            can_exit: true,
            ..Capture::default()
        };
        let hit = |c: &mut Capture, held, code| {
            c.take(
                Key {
                    held,
                    ..event(code, Pressed, 1)
                },
                &[],
                true,
            )
        };
        assert!(!hit(&mut c, ModifiersState::ALT, KeyCode::Tab));
        assert!(!hit(&mut c, ModifiersState::empty(), KeyD));
        assert!(hit(&mut c, ModifiersState::CONTROL, Escape));
        expect_that!(c.pop(None, None).or_fail()?.code, some(eq(Escape)));
        Ok(())
    }
}
