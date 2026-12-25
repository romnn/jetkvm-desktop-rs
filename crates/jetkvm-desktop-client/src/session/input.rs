//! The session's HID input: the bounded queue the app admits reports into, and the input
//! state the reports SCTP has taken leave on the target.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::hid::{AbsoluteCoordinate, ClientMessage, KeyUsage, Modifiers, MouseButtons};

/// Reports the queue holds at most; more means the device has stopped taking input.
pub(super) const QUEUE_LIMIT: usize = 256;

/// The shortest time between a pointer report and a pointer move after it, 60 moves a second.
///
/// Firmware 0.5.12 writes every pointer report to USB in order, through a queue that never
/// merges them, and it took about 43 a second while busy with its own Tailscale and 4K video,
/// against the 110 moves a second of a fast sweep; the moves left over replayed late.
/// 60 a second matches the stream's frame rate, so no position the picture could show is lost.
pub(super) const MOTION_INTERVAL: Duration = Duration::from_micros(16_667);

/// How long after its press a key that is still held here is pressed again, once the device no
/// longer holds it.
///
/// By then most systems repeat a held key, so the new press is no more than that.
/// An earlier one could type the character of a slow tap twice.
const REPEAT_DELAY: Duration = Duration::from_millis(500);

/// HID reports waiting for SCTP, in the order they were admitted.
///
/// The session's handles admit reports from the app's thread and its task hands them to
/// SCTP, so a report waits in no other queue on its way.
#[derive(Debug, Default)]
pub(super) struct HidQueue {
    waiting: Mutex<Waiting>,
    /// Wakes the session's task when a report was admitted or refused.
    admitted: Notify,
}

#[derive(Debug, Default)]
struct Waiting {
    reports: VecDeque<Queued>,
    /// Whether reports are admitted: from the HID handshake until the session ends.
    open: bool,
    /// Whether a report found the queue full, which ends the session.
    overflowed: bool,
    /// The buttons the last pointer report admitted leaves held.
    buttons: MouseButtons,
    /// When SCTP took the last pointer report.
    pointer_sent: Option<Instant>,
    /// When the move the last flush held back for [`MOTION_INTERVAL`] may go out.
    held_until: Option<Instant>,
}

#[derive(Debug)]
struct Queued {
    message: ClientMessage,
    /// Whether the report is a pointer move with the buttons unchanged, which the next such
    /// move may replace.
    motion: bool,
}

impl Waiting {
    /// Queues or merges `message`, or refuses it when the queue is full; returns whether
    /// the session's task has something new to act on.
    fn admit(&mut self, message: ClientMessage) -> bool {
        if !self.open {
            tracing::debug!(?message, "input outside a ready session dropped");
            return false;
        }
        let motion = match &message {
            ClientMessage::Pointer { buttons, .. } => {
                let motion = *buttons == self.buttons;
                self.buttons = *buttons;
                motion
            }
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
            }) = self.reports.back_mut()
        {
            *last_x = x;
            *last_y = y;
        } else if self.reports.len() >= QUEUE_LIMIT {
            self.open = false;
            self.overflowed = true;
        } else {
            self.reports.push_back(Queued { message, motion });
        }
        true
    }

    /// When the waiting move may go out, if a move waits alone for [`MOTION_INTERVAL`] to pass
    /// since the last pointer report.
    ///
    /// A move with a report behind it goes at once, so a press or a key is never held back.
    fn motion_due(&self) -> Option<Instant> {
        let lone_motion = self.reports.len() == 1 && self.reports.front().is_some_and(|q| q.motion);
        self.pointer_sent
            .filter(|_| lone_motion)
            .map(|sent| sent + MOTION_INTERVAL)
    }
}

/// The queue overflowed: the device has stopped taking input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the device stopped taking input: {QUEUE_LIMIT} reports wait")]
pub(super) struct Backlog;

/// What the target holds after the reports SCTP has taken.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct InputState {
    /// The ordinary keys, and when SCTP took the last press of each.
    keys: HashMap<KeyUsage, Instant>,
    modifiers: Modifiers,
    buttons: MouseButtons,
    position: Option<(AbsoluteCoordinate, AbsoluteCoordinate)>,
    /// The ordinary keys the device last reported as down.
    reported: Vec<KeyUsage>,
}

/// The usages of the eight modifier keys, from left control to right GUI, in the order of
/// the bits of a keyboard report's modifier byte.
const MODIFIER_USAGES: std::ops::RangeInclusive<u8> = 0xE0..=0xE7;

impl HidQueue {
    /// Queues `message` after the reports already waiting, once the HID handshake opened
    /// the queue; earlier reports are dropped, as the device would ignore them.
    ///
    /// A pointer move that keeps the buttons as they are replaces such a move waiting at
    /// the end of the queue; every other report, button changes included, keeps its place.
    /// A report that finds the queue full is dropped and ends the session.
    pub(super) fn admit(&self, message: ClientMessage) {
        if self.waiting.lock().admit(message) {
            self.admitted.notify_one();
        }
    }

    /// Completes when a report was admitted or refused since the last call.
    pub(super) async fn admitted(&self) {
        self.admitted.notified().await;
    }

    /// Returns [`Backlog`] once a report found the queue full.
    pub(super) fn check(&self) -> Result<(), Backlog> {
        if self.waiting.lock().overflowed {
            Err(Backlog)
        } else {
            Ok(())
        }
    }

    /// Puts `message` ahead of every waiting report, as the handshake that opens the
    /// protocol must be.
    pub(super) fn push_front(&self, message: ClientMessage) {
        self.waiting.lock().reports.push_front(Queued {
            message,
            motion: false,
        });
    }

    /// Keeps the keys `delivered` holds down on the target, and presses those again that the
    /// device let go of, as it does when the network holds the keep-alives back.
    ///
    /// Such a press goes ahead of the waiting reports, which may have a release of the same key.
    pub(super) fn keep_alive(&self, delivered: &InputState, now: Instant) {
        for (&key, &pressed) in &delivered.keys {
            if !delivered.reported.contains(&key) && now.duration_since(pressed) >= REPEAT_DELAY {
                tracing::debug!(?key, "the device let go of a held key; pressing it again");
                self.push_front(ClientMessage::Keypress { key, pressed: true });
            }
        }
        self.admit(ClientMessage::KeypressKeepAlive);
    }

    /// Starts admitting the app's reports, once the HID handshake completed.
    pub(super) fn open(&self) {
        self.waiting.lock().open = true;
    }

    /// Stops admitting reports, as the session ends.
    pub(super) fn close(&self) {
        self.waiting.lock().open = false;
    }

    /// Hands waiting reports to `write` in order until it refuses one or a move must wait
    /// for [`MOTION_INTERVAL`] to pass at `now`, and returns whether any was taken.
    ///
    /// `delivered` advances with each report `write` takes.
    ///
    /// # Errors
    ///
    /// Returns the error of `write`, leaving the refused report first in the queue.
    pub(super) fn flush<E>(
        &self,
        delivered: &mut InputState,
        now: Instant,
        mut write: impl FnMut(&[u8]) -> Result<bool, E>,
    ) -> Result<bool, E> {
        let mut waiting = self.waiting.lock();
        let mut any_taken = false;
        // Only a move held for its interval wakes the session; one SCTP refused waits for SCTP.
        waiting.held_until = None;
        while let Some(front) = waiting.reports.front() {
            if let Some(due) = waiting.motion_due().filter(|&due| now < due) {
                waiting.held_until = Some(due);
                break;
            }
            if !write(&front.message.encode())? {
                break;
            }
            if let Some(Queued { message, .. }) = waiting.reports.pop_front() {
                if matches!(message, ClientMessage::Pointer { .. }) {
                    waiting.pointer_sent = Some(now);
                }
                delivered.apply(&message, now);
            }
            any_taken = true;
        }
        Ok(any_taken)
    }

    /// When the move the last flush held back may go out, for the session's task to wake then.
    pub(super) fn held_until(&self) -> Option<Instant> {
        self.waiting.lock().held_until
    }

    /// Whether reports wait for SCTP.
    pub(super) fn is_empty(&self) -> bool {
        self.waiting.lock().reports.is_empty()
    }

    /// Replaces the waiting reports with ones that release every key and button
    /// `delivered` says the target holds.
    ///
    /// Waiting reports have not reached the target, so dropping them leaves nothing held.
    pub(super) fn release_all(&self, delivered: &InputState) {
        let InputState {
            keys,
            modifiers,
            buttons,
            position,
            reported: _,
        } = delivered;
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
        let mut waiting = self.waiting.lock();
        waiting.reports = keyboard
            .into_iter()
            .chain(pointer)
            .map(|message| Queued {
                message,
                motion: false,
            })
            .collect();
        waiting.buttons = MouseButtons::default();
    }
}

impl InputState {
    /// Whether ordinary keys are held on the target, which the firmware releases unless
    /// kept alive.
    pub(super) fn keys_held(&self) -> bool {
        !self.keys.is_empty()
    }

    /// Takes the device's report of the ordinary keys it holds.
    pub(super) fn set_reported(&mut self, keys: Vec<KeyUsage>) {
        self.reported = keys;
    }

    fn apply(&mut self, message: &ClientMessage, now: Instant) {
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
                    self.keys.insert(*key, now);
                } else {
                    self.keys.remove(key);
                }
            }
            ClientMessage::KeyboardReport { modifiers, keys } => {
                self.modifiers = *modifiers;
                self.keys = keys.iter().map(|key| (*key, now)).collect();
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

    /// Returns a queue the HID handshake opened, with the handshake already taken by SCTP.
    fn open_queue(delivered: &mut InputState) -> HidQueue {
        let queue = HidQueue::default();
        queue.push_front(ClientMessage::Handshake);
        queue.open();
        let result: Result<bool, std::convert::Infallible> =
            queue.flush(delivered, Instant::now(), |_| Ok(true));
        assert_that!(result, ok(eq(true)));
        queue
    }

    /// Returns every waiting report, as SCTP would take them.
    fn take_all(queue: &HidQueue, delivered: &mut InputState, now: Instant) -> Vec<Vec<u8>> {
        let mut sent = Vec::new();
        let result: Result<bool, std::convert::Infallible> = queue.flush(delivered, now, |bytes| {
            sent.push(bytes.to_vec());
            Ok(true)
        });
        assert_that!(result, ok(anything()));
        sent
    }

    /// A press, a drag, a release and a hover reach the target where they happened: the
    /// press at A, the drag's end at C, the release at C, and the hover's end at E.
    #[test]
    fn button_changes_keep_their_place_and_position() {
        let up = MouseButtons::default();
        let down = up.with(MouseButtons::PRIMARY, true);
        let mut delivered = InputState::default();
        let queue = open_queue(&mut delivered);

        // Down at A, then moves to B and C with the button held
        queue.admit(pointer(0.1, 0.1, down));
        queue.admit(pointer(0.2, 0.2, down));
        queue.admit(pointer(0.3, 0.3, down));
        // Up at C, then hovering to D and E
        queue.admit(pointer(0.3, 0.3, up));
        queue.admit(pointer(0.4, 0.4, up));
        queue.admit(pointer(0.5, 0.5, up));

        // Only the adjacent moves merged; the press and the release stayed where they were,
        // and the drag went out at once because the release followed it.
        let now = Instant::now();
        assert_that!(
            take_all(&queue, &mut delivered, now),
            eq(&vec![
                pointer(0.1, 0.1, down).encode(),
                pointer(0.3, 0.3, down).encode(),
                pointer(0.3, 0.3, up).encode(),
            ])
        );
        // The hover waits one interval behind the release, and then nothing is left to send.
        assert_that!(
            take_all(&queue, &mut delivered, now + MOTION_INTERVAL),
            eq(&vec![pointer(0.5, 0.5, up).encode()])
        );
        assert_that!(
            take_all(&queue, &mut delivered, now + MOTION_INTERVAL),
            is_empty()
        );
    }

    /// Moves go out at most once per interval, each the newest position, while a button
    /// change sends the waiting move and itself at once, so a click lands where it was made.
    #[test]
    fn moves_are_paced_and_clicks_are_not() {
        let up = MouseButtons::default();
        let down = up.with(MouseButtons::PRIMARY, true);
        let mut delivered = InputState::default();
        let queue = open_queue(&mut delivered);
        let start = Instant::now();

        // The first move goes at once.
        queue.admit(pointer(0.1, 0.1, up));
        assert_that!(
            take_all(&queue, &mut delivered, start),
            eq(&vec![pointer(0.1, 0.1, up).encode()])
        );

        // Moves inside the interval merge and wait for its end.
        queue.admit(pointer(0.2, 0.2, up));
        queue.admit(pointer(0.3, 0.3, up));
        let soon = start + Duration::from_millis(5);
        assert_that!(take_all(&queue, &mut delivered, soon), is_empty());
        assert_that!(queue.held_until(), some(eq(start + MOTION_INTERVAL)));

        // Refused by SCTP when it is due, the held move waits for SCTP, without a wake-up of its
        // own that would spin the session; once SCTP takes it, it goes out.
        let next = start + MOTION_INTERVAL;
        let result: Result<bool, std::convert::Infallible> =
            queue.flush(&mut delivered, next, |_| Ok(false));
        assert_that!(result, ok(eq(false)));
        assert_that!(queue.held_until(), none());
        assert_that!(
            take_all(&queue, &mut delivered, next),
            eq(&vec![pointer(0.3, 0.3, up).encode()])
        );

        // A press right after a move sends both at once, in order.
        queue.admit(pointer(0.4, 0.4, up));
        queue.admit(pointer(0.4, 0.4, down));
        assert_that!(
            take_all(&queue, &mut delivered, next + Duration::from_millis(1)),
            eq(&vec![
                pointer(0.4, 0.4, up).encode(),
                pointer(0.4, 0.4, down).encode(),
            ])
        );
        assert_that!(queue.held_until(), none());
    }

    /// Reports from before the HID handshake are dropped, as the device would ignore them.
    #[test]
    fn reports_before_the_handshake_are_dropped() {
        let queue = HidQueue::default();
        queue.admit(ClientMessage::KeypressKeepAlive);
        assert_that!(
            take_all(&queue, &mut InputState::default(), Instant::now()),
            is_empty()
        );
    }

    /// A button the target holds is released at the last delivered position when the
    /// session closes, and reports that never left are dropped instead of sent.
    #[test]
    fn release_all_releases_what_the_target_holds() {
        let up = MouseButtons::default();
        let down = up.with(MouseButtons::PRIMARY, true);
        let mut delivered = InputState::default();
        let queue = open_queue(&mut delivered);
        queue.admit(pointer(0.25, 0.75, down));
        queue.admit(ClientMessage::Keypress {
            key: KeyUsage(0xE1),
            pressed: true,
        });

        // SCTP takes only the press; the shift press stays queued.
        let mut room = 1;
        let now = Instant::now();
        let result: Result<bool, std::convert::Infallible> =
            queue.flush(&mut delivered, now, |_| {
                let accepted = room > 0;
                room -= 1;
                Ok(accepted)
            });
        assert_that!(result, ok(eq(true)));

        queue.close();
        queue.release_all(&delivered);
        // The undelivered shift press is gone, so only the button needs releasing.
        assert_that!(
            take_all(&queue, &mut delivered, now),
            eq(&vec![pointer(0.25, 0.75, up).encode()])
        );
    }

    /// A write error leaves the refused report queued, and the target's state reflects
    /// only what was taken.
    #[test]
    fn refused_reports_stay_queued() {
        let mut delivered = InputState::default();
        let queue = open_queue(&mut delivered);
        queue.admit(ClientMessage::Keypress {
            key: KeyUsage(0x04),
            pressed: true,
        });
        let now = Instant::now();
        let result: Result<bool, &str> = queue.flush(&mut delivered, now, |_| Err("broken"));
        assert_that!(result, err(eq("broken")));
        assert_that!(delivered.keys_held(), eq(false));

        // The next flush sends the refused press, and only then does the target hold it.
        let result: Result<bool, &str> = queue.flush(&mut delivered, now, |_| Ok(true));
        assert_that!(result, ok(eq(true)));
        assert_that!(delivered.keys_held(), eq(true));
    }

    /// A report that finds the queue full is dropped and ends the session, instead of the
    /// queue growing.
    #[test]
    fn a_full_queue_ends_the_session() {
        let mut delivered = InputState::default();
        let queue = open_queue(&mut delivered);
        for _ in 0..QUEUE_LIMIT {
            queue.admit(ClientMessage::KeypressKeepAlive);
        }
        assert_that!(queue.check(), ok(()));

        queue.admit(ClientMessage::KeypressKeepAlive);
        assert_that!(queue.check(), err(eq(Backlog)));
        assert_that!(
            take_all(&queue, &mut delivered, Instant::now()),
            len(eq(QUEUE_LIMIT))
        );
    }

    /// A held key the device let go of is pressed again once the target would repeat it, ahead of
    /// its waiting release, while a key the device still holds is only kept alive.
    #[test]
    fn a_key_the_device_let_go_of_is_pressed_again() {
        let [lost, held] = [0x04, 0x05].map(KeyUsage);
        let keypress = |key, pressed| ClientMessage::Keypress { key, pressed };
        let keep_alive = ClientMessage::KeypressKeepAlive.encode();
        let mut delivered = InputState::default();
        let queue = open_queue(&mut delivered);
        let start = Instant::now();
        queue.admit(keypress(lost, true));
        queue.admit(keypress(held, true));
        take_all(&queue, &mut delivered, start);
        delivered.set_reported(vec![held]);

        // A tap may still end, which must not type twice.
        let tap = start + Duration::from_millis(200);
        queue.keep_alive(&delivered, tap);
        assert_that!(
            take_all(&queue, &mut delivered, tap),
            eq(&vec![keep_alive.clone()])
        );

        let repeat = start + REPEAT_DELAY;
        queue.admit(keypress(lost, false));
        queue.keep_alive(&delivered, repeat);
        assert_that!(
            take_all(&queue, &mut delivered, repeat),
            eq(&vec![
                keypress(lost, true).encode(),
                keypress(lost, false).encode(),
                keep_alive,
            ])
        );
    }
}
