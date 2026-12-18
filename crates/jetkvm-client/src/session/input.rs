//! The session's HID queue: reports in order until SCTP takes them, and the input state the
//! target has been sent.

use std::collections::{HashSet, VecDeque};

use crate::hid::{AbsoluteCoordinate, ClientMessage, KeyUsage, Modifiers, MouseButtons};

/// Reports the queue holds at most; more means the device has stopped taking input.
pub(super) const QUEUE_LIMIT: usize = 256;

/// HID reports waiting for SCTP, in the order they were sent.
#[derive(Default)]
pub(super) struct InputQueue {
    queued: VecDeque<Queued>,
    /// What every report SCTP has taken leaves held on the target.
    delivered: InputState,
}

struct Queued {
    message: ClientMessage,
    /// Whether the report is a pointer move with the buttons unchanged, which the next such
    /// move may replace.
    motion: bool,
}

/// The queue is full: the device has stopped taking input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the device stopped taking input: {QUEUE_LIMIT} reports wait")]
pub(super) struct Backlog;

/// What the target holds after the reports it has been sent.
#[derive(Debug, Default, PartialEq, Eq)]
struct InputState {
    keys: HashSet<KeyUsage>,
    modifiers: Modifiers,
    buttons: MouseButtons,
    position: Option<(AbsoluteCoordinate, AbsoluteCoordinate)>,
}

/// The usages of the eight modifier keys, from left control to right GUI, in the order of
/// the bits of a keyboard report's modifier byte.
const MODIFIER_USAGES: std::ops::RangeInclusive<u8> = 0xE0..=0xE7;

impl InputQueue {
    /// Queues `message` after the reports already waiting.
    ///
    /// A pointer move that keeps the buttons as they are replaces such a move waiting at
    /// the end of the queue; every other report, button changes included, keeps its place.
    ///
    /// # Errors
    ///
    /// Returns [`Backlog`] when the queue is full.
    pub(super) fn push(&mut self, message: ClientMessage) -> Result<(), Backlog> {
        let motion = match &message {
            ClientMessage::Pointer { buttons, .. } => *buttons == self.queued_buttons(),
            _ => false,
        };
        if motion
            && let ClientMessage::Pointer { x, y, .. } = message
            && let Some(Queued {
                message:
                    ClientMessage::Pointer {
                        x: last_x,
                        y: last_y,
                        ..
                    },
                motion: true,
            }) = self.queued.back_mut()
        {
            *last_x = x;
            *last_y = y;
            return Ok(());
        }
        if self.queued.len() >= QUEUE_LIMIT {
            return Err(Backlog);
        }
        self.queued.push_back(Queued { message, motion });
        Ok(())
    }

    /// Puts `message` ahead of every waiting report, as the handshake that opens the
    /// protocol must be.
    pub(super) fn push_front(&mut self, message: ClientMessage) {
        self.queued.push_front(Queued {
            message,
            motion: false,
        });
    }

    /// Hands waiting reports to `write` in order until it refuses one, and returns whether
    /// any was taken.
    ///
    /// The target's input state advances with each report `write` takes.
    ///
    /// # Errors
    ///
    /// Returns the error of `write`, leaving the refused report first in the queue.
    pub(super) fn flush<E>(
        &mut self,
        mut write: impl FnMut(&[u8]) -> Result<bool, E>,
    ) -> Result<bool, E> {
        let mut any_taken = false;
        while let Some(front) = self.queued.front() {
            if !write(&front.message.encode())? {
                break;
            }
            if let Some(Queued { message, .. }) = self.queued.pop_front() {
                self.delivered.apply(&message);
            }
            any_taken = true;
        }
        Ok(any_taken)
    }

    /// Whether reports wait for SCTP.
    pub(super) fn is_empty(&self) -> bool {
        self.queued.is_empty()
    }

    /// Whether ordinary keys are held on the target, which the firmware releases unless
    /// kept alive.
    pub(super) fn keys_held(&self) -> bool {
        !self.delivered.keys.is_empty()
    }

    /// Replaces the waiting reports with ones that release every key and button the
    /// target holds.
    ///
    /// Waiting reports have not reached the target, so dropping them leaves nothing held.
    pub(super) fn release_all(&mut self) {
        let InputState {
            keys,
            modifiers,
            buttons,
            position,
        } = &self.delivered;
        let keyboard = (!keys.is_empty() || *modifiers != Modifiers::default()).then(|| {
            ClientMessage::KeyboardReport {
                modifiers: Modifiers::default(),
                keys: Vec::new(),
            }
        });
        let pointer = (*buttons != MouseButtons::default()).then(|| {
            let (x, y) = position.unwrap_or_default();
            ClientMessage::Pointer {
                x,
                y,
                buttons: MouseButtons::default(),
            }
        });
        self.queued = keyboard
            .into_iter()
            .chain(pointer)
            .map(|message| Queued {
                message,
                motion: false,
            })
            .collect();
    }

    /// Returns the buttons the target holds once every waiting report has arrived.
    fn queued_buttons(&self) -> MouseButtons {
        self.queued
            .iter()
            .rev()
            .find_map(|queued| match queued.message {
                ClientMessage::Pointer { buttons, .. } => Some(buttons),
                _ => None,
            })
            .unwrap_or(self.delivered.buttons)
    }
}

impl InputState {
    fn apply(&mut self, message: &ClientMessage) {
        match message {
            ClientMessage::Keypress { key, pressed } => {
                if let Some(bit) = key.0.checked_sub(*MODIFIER_USAGES.start())
                    && MODIFIER_USAGES.contains(&key.0)
                {
                    let mask = 1 << bit;
                    self.modifiers.0 = if *pressed {
                        self.modifiers.0 | mask
                    } else {
                        self.modifiers.0 & !mask
                    };
                } else if *pressed {
                    self.keys.insert(*key);
                } else {
                    self.keys.remove(key);
                }
            }
            ClientMessage::KeyboardReport { modifiers, keys } => {
                self.modifiers = *modifiers;
                self.keys = keys.iter().copied().collect();
            }
            ClientMessage::Pointer { x, y, buttons } => {
                self.buttons = *buttons;
                self.position = Some((*x, *y));
            }
            ClientMessage::Handshake
            | ClientMessage::KeypressKeepAlive
            | ClientMessage::Wheel { .. }
            | ClientMessage::TypeText { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn pointer(x: f64, y: f64, buttons: MouseButtons) -> ClientMessage {
        ClientMessage::Pointer {
            x: AbsoluteCoordinate::from_fraction(x),
            y: AbsoluteCoordinate::from_fraction(y),
            buttons,
        }
    }

    /// A press, a drag, a release and a hover reach the target where they happened: the
    /// press at A, the drag's end at C, the release at C, and the hover's end at E.
    #[test]
    fn button_changes_keep_their_place_and_position() -> googletest::Result<()> {
        let up = MouseButtons::default();
        let down = up.with(MouseButtons::PRIMARY, true);
        let mut queue = InputQueue::default();

        // Down at A, then moves to B and C with the button held
        queue.push(pointer(0.1, 0.1, down))?;
        queue.push(pointer(0.2, 0.2, down))?;
        queue.push(pointer(0.3, 0.3, down))?;
        // Up at C, then hovering to D and E
        queue.push(pointer(0.3, 0.3, up))?;
        queue.push(pointer(0.4, 0.4, up))?;
        queue.push(pointer(0.5, 0.5, up))?;

        // Only the adjacent moves merged; the press and the release stayed where they were.
        let mut sent = Vec::new();
        let result: Result<bool, std::convert::Infallible> = queue.flush(|bytes| {
            sent.push(bytes.to_vec());
            Ok(true)
        });
        assert_that!(result, ok(eq(true)));
        assert_that!(
            sent,
            eq(&vec![
                pointer(0.1, 0.1, down).encode(),
                pointer(0.3, 0.3, down).encode(),
                pointer(0.3, 0.3, up).encode(),
                pointer(0.5, 0.5, up).encode(),
            ])
        );
        // Nothing is left to send.
        let result: Result<bool, std::convert::Infallible> = queue.flush(|_| Ok(true));
        assert_that!(result, ok(eq(false)));
        Ok(())
    }

    /// A button the target holds is released at the last delivered position when the
    /// session closes, and reports that never left are dropped instead of sent.
    #[test]
    fn release_all_releases_what_the_target_holds() -> googletest::Result<()> {
        let up = MouseButtons::default();
        let down = up.with(MouseButtons::PRIMARY, true);
        let mut queue = InputQueue::default();
        queue.push(pointer(0.25, 0.75, down))?;
        queue.push(ClientMessage::Keypress {
            key: KeyUsage(0xE1),
            pressed: true,
        })?;

        // SCTP takes only the press; the shift press stays queued.
        let mut room = 1;
        let result: Result<bool, std::convert::Infallible> = queue.flush(|_| {
            let accepted = room > 0;
            room -= 1;
            Ok(accepted)
        });
        assert_that!(result, ok(eq(true)));

        queue.release_all();
        let mut sent = Vec::new();
        let result: Result<bool, std::convert::Infallible> = queue.flush(|bytes| {
            sent.push(bytes.to_vec());
            Ok(true)
        });
        assert_that!(result, ok(eq(true)));
        // The undelivered shift press is gone, so only the button needs releasing.
        assert_that!(sent, eq(&vec![pointer(0.25, 0.75, up).encode()]));
        Ok(())
    }

    /// A write error leaves the refused report queued, and the target's state reflects
    /// only what was taken.
    #[test]
    fn refused_reports_stay_queued() -> googletest::Result<()> {
        let mut queue = InputQueue::default();
        queue.push(ClientMessage::Keypress {
            key: KeyUsage(0x04),
            pressed: true,
        })?;
        let result: Result<bool, &str> = queue.flush(|_| Err("broken"));
        assert_that!(result, err(eq("broken")));
        assert_that!(queue.keys_held(), eq(false));

        // The next flush sends the refused press, and only then does the target hold it.
        let result: Result<bool, &str> = queue.flush(|_| Ok(true));
        assert_that!(result, ok(eq(true)));
        assert_that!(queue.keys_held(), eq(true));
        Ok(())
    }

    /// A full queue refuses more reports instead of growing.
    #[test]
    fn a_full_queue_refuses_reports() -> googletest::Result<()> {
        let mut queue = InputQueue::default();
        for _ in 0..QUEUE_LIMIT {
            queue.push(ClientMessage::KeypressKeepAlive)?;
        }
        assert_that!(
            queue.push(ClientMessage::KeypressKeepAlive),
            err(eq(Backlog))
        );
        Ok(())
    }
}
