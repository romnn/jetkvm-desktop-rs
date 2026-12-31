//! The session's HID input: the bounded queue the app admits reports into, and the input
//! state the reports SCTP has taken leave on the target.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::discovery::Kind;
use crate::hid::{AbsoluteCoordinate, ClientMessage, KeyUsage, Modifiers, MouseButtons};

/// Reports the queue holds at most; more means the device has stopped taking input.
pub(super) const QUEUE_LIMIT: usize = 256;

/// The shortest time between a pointer report and a pointer move after it to a JetKVM, 60 moves a second.
///
/// Firmware 0.5.12 writes every pointer report to USB in order, through a queue that never
/// merges them, and it took about 43 a second while busy with its own Tailscale and 4K video,
/// against the 110 moves a second of a fast sweep; the moves left over replayed late.
/// 60 a second matches the stream's frame rate, so no position the picture could show is lost.
const JETKVM_MOTION_INTERVAL: Duration = Duration::from_micros(16_667);

/// The same to a computer, where nothing slows them down, so that the position is fresh when its screen is
/// captured.
///
/// A mouse can report 1000 times a second, of which no display shows more than a part.
const COMPUTER_MOTION_INTERVAL: Duration = Duration::from_millis(4);

/// How long after its press a key that is still held here is pressed again, once the device no
/// longer holds it.
///
/// By then most systems repeat a held key, so the new press is no more than that.
/// An earlier one could type the character of a slow tap twice.
const REPEAT_DELAY: Duration = Duration::from_millis(500);

/// The interval at which held keys are kept down, from the firmware's keep-alive check.
pub(super) const KEEP_ALIVE_INTERVAL: Duration = Duration::from_millis(50);

/// How long the app's word that the keys are held counts, after which the target lets go of them.
///
/// An app that stands still does not hear of a release, and by default most systems repeat a key once
/// it is down for 500 ms, so a tap has to end well before that.
/// A held key has to outlast the short stops of daily use: configuring a surface again takes 10 to
/// 25 ms, and took up to 110 ms on a GTX 1080.
const HOLD_LIMIT: Duration = Duration::from_millis(200);

/// HID reports waiting for SCTP, in the order they were admitted.
///
/// The session's handles admit reports from the app's thread and its task hands them to
/// SCTP, so a report waits in no other queue on its way.
#[derive(Debug)]
pub(super) struct HidQueue {
    /// The shortest time between a pointer report and a pointer move after it.
    motion_interval: Duration,
    waiting: Mutex<Waiting>,
    /// Wakes the session's task when a report was admitted or refused.
    admitted: Notify,
}

#[derive(Debug, Default)]
struct Waiting {
    reports: VecDeque<Queued>,
    /// How many pastes were announced so far, which numbers them.
    pastes: u64,
    /// Whether reports are admitted: from the HID handshake until the session ends.
    open: bool,
    /// Whether a report found the queue full, which ends the session.
    overflowed: bool,
    /// What the reports SCTP has taken leave held on the target.
    delivered: InputState,
    /// The ordinary keys the app holds after the reports admitted, and when it pressed each.
    keys: HashMap<KeyUsage, Instant>,
    /// Up to when the app last said that it sent every key release.
    confirmed: Option<Instant>,
    /// The ordinary keys the device last reported as down.
    reported: Vec<KeyUsage>,
    /// When SCTP took the last pointer report.
    pointer_sent: Option<Instant>,
    /// When the move the last flush held back may go out.
    held_until: Option<Instant>,
}

#[derive(Debug)]
enum Queued {
    Report {
        message: ClientMessage,
        /// The next move can replace this one if neither changes the buttons.
        motion: bool,
    },
    /// An approved paste keeps its place until any earlier paste has been decided.
    Paste(Option<u64>),
}

impl Queued {
    /// Returns a report that no other one replaces.
    fn report(message: ClientMessage) -> Self {
        Self::Report {
            message,
            motion: false,
        }
    }

    fn is_scroll(&self) -> bool {
        matches!(
            self,
            Self::Report {
                message: ClientMessage::Wheel { .. } | ClientMessage::Scroll { .. },
                ..
            }
        )
    }
}

impl Waiting {
    /// Queues or merges the `message` made at `now`, or refuses it when the queue is full; returns
    /// whether the session's task has something new to act on.
    fn admit(&mut self, message: ClientMessage, now: Instant) -> bool {
        if !self.open {
            // Without what it was, as somebody may type a password meanwhile.
            tracing::debug!("input outside a ready session dropped");
            return false;
        }
        let motion = match &message {
            ClientMessage::Pointer { x, y, buttons } => {
                let previous = self
                    .reports
                    .iter()
                    .rev()
                    .find_map(|q| match q {
                        Queued::Report {
                            message: ClientMessage::Pointer { x, y, buttons },
                            ..
                        } => Some((*x, *y, *buttons)),
                        _ => None,
                    })
                    .or(self.delivered.pointer);
                // macOS repeats the position with each scroll, even while the last one waits.
                if self.reports.back().is_some_and(Queued::is_scroll)
                    && previous == Some((*x, *y, *buttons))
                {
                    return false;
                }
                previous.map(|(_, _, held)| held).unwrap_or_default() == *buttons
            }
            ClientMessage::Move { buttons, .. } => {
                let held =
                    self.reports.iter().rev().find_map(|q| match q {
                        Queued::Report {
                            message:
                                ClientMessage::Move { buttons, .. }
                                | ClientMessage::Pointer { buttons, .. },
                            ..
                        } => Some(*buttons),
                        _ => None,
                    });
                let delivered = self.delivered.pointer.map(|(_, _, held)| held);
                held.or(delivered).unwrap_or(self.delivered.move_buttons) == *buttons
            }
            _ => false,
        };
        track_keys(&mut self.keys, &message, now);
        self.queue(message, motion);
        true
    }

    /// Queues `message`, or merges a `motion` or a scroll into the one that waits last.
    fn queue(&mut self, message: ClientMessage, motion: bool) {
        if let Some(Queued::Report {
            message: last,
            motion: last_motion,
        }) = self.reports.back_mut()
        {
            if motion && *last_motion {
                match (&mut *last, &message) {
                    (
                        ClientMessage::Move { x, y, .. },
                        ClientMessage::Move { x: dx, y: dy, .. },
                    ) if let (Some(nx), Some(ny)) = (x.checked_add(*dx), y.checked_add(*dy)) => {
                        (*x, *y) = (nx, ny);
                        return;
                    }
                    (ClientMessage::Pointer { .. }, ClientMessage::Pointer { .. }) => {
                        *last = message;
                        return;
                    }
                    _ => {}
                }
            }
            if let Some(sum) = add_scrolls(last, &message) {
                *last = sum;
                return;
            }
        }
        if self.has_room() {
            self.reports.push_back(Queued::Report { message, motion });
        }
    }

    fn has_room(&mut self) -> bool {
        if self.reports.len() < QUEUE_LIMIT {
            return true;
        }
        self.open = false;
        self.overflowed = true;
        false
    }

    /// Returns the place of the first paste that waits.
    fn first_paste(&self) -> Option<usize> {
        let is_paste = |queued: &Queued| matches!(queued, Queued::Paste(Some(_)));
        self.reports.iter().position(is_paste)
    }

    /// Queues the `message` of the session's own ahead of a paste that waits.
    fn queue_ahead(&mut self, message: ClientMessage) {
        if self.has_room() {
            let place = self.first_paste().unwrap_or(self.reports.len());
            self.reports.insert(place, Queued::report(message));
        }
    }

    /// Ends the wait of this `paste`, and leaves it out unless it `goes`.
    ///
    /// The keys pressed after it were meant for what it pastes, such as Enter, so they go with it.
    /// Releases stay, or the target would hold a key for ever.
    fn settle(&mut self, paste: u64, goes: bool) {
        let is_it =
            |queued: &Queued| matches!(queued, Queued::Paste(Some(waiting)) if *waiting == paste);
        let Some(place) = self.reports.iter().position(is_it) else {
            return;
        };
        if goes {
            if let Some(Queued::Paste(number)) = self.reports.get_mut(place) {
                *number = None;
            }
            return;
        }
        self.reports.remove(place);
        let mut after = self.reports.split_off(place);
        let next = after
            .iter()
            .position(|queued| matches!(queued, Queued::Paste(_)));
        let later = after.split_off(next.unwrap_or(after.len()));
        after.retain(|queued| {
            let Queued::Report {
                message: ClientMessage::Keypress { key, pressed: true },
                ..
            } = queued
            else {
                return true;
            };
            let is_modifier = MODIFIER_USAGES.contains(&key.0);
            // The same key can already be down for the next paste.
            let pressed_again = later.iter().any(|report| {
                matches!(report, Queued::Report {
                    message: ClientMessage::Keypress { key: later_key, pressed: true }, ..
                } if later_key == key)
            });
            if !is_modifier && !pressed_again {
                self.keys.remove(key);
            }
            is_modifier
        });
        self.reports.extend(after);
        self.reports.extend(later);
    }

    /// When the waiting move may go out, if a move waits alone for `interval` to pass since the last
    /// pointer report.
    ///
    /// A move with a report behind it goes at once, so a press or a key is never held back.
    fn motion_due(&self, interval: Duration) -> Option<Instant> {
        let lone_motion = self.reports.len() == 1
            && matches!(
                self.reports.front(),
                Some(Queued::Report { motion: true, .. })
            );
        self.pointer_sent
            .filter(|_| lone_motion)
            .map(|sent| sent + interval)
    }
}

/// Combines adjacent scrolls of the same kind if both axes fit in one report.
fn add_scrolls(last: &ClientMessage, next: &ClientMessage) -> Option<ClientMessage> {
    use ClientMessage::{Scroll, Wheel};

    match (last, next) {
        (
            Wheel {
                vertical,
                horizontal,
            },
            Wheel {
                vertical: up,
                horizontal: right,
            },
        ) => Some(Wheel {
            vertical: vertical.checked_add(*up)?,
            horizontal: horizontal.checked_add(*right)?,
        }),
        (
            Scroll {
                vertical,
                horizontal,
            },
            Scroll {
                vertical: up,
                horizontal: right,
            },
        ) => Some(Scroll {
            vertical: vertical.checked_add(*up)?,
            horizontal: horizontal.checked_add(*right)?,
        }),
        _ => None,
    }
}

/// The queue overflowed: the device has stopped taking input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("input stalled with {QUEUE_LIMIT} reports waiting")]
pub(super) struct Backlog;

/// What the target holds after the reports SCTP has taken.
#[derive(Debug, Default, PartialEq, Eq)]
struct InputState {
    /// The ordinary keys, and when SCTP took the last press of each.
    keys: HashMap<KeyUsage, Instant>,
    modifiers: Modifiers,
    pointer: Option<(AbsoluteCoordinate, AbsoluteCoordinate, MouseButtons)>,
    move_buttons: MouseButtons,
}

/// The usages of the eight modifier keys, from left control to right GUI, in the order of
/// the bits of a keyboard report's modifier byte.
const MODIFIER_USAGES: std::ops::RangeInclusive<u8> = 0xE0..=0xE7;

impl HidQueue {
    pub(super) fn new(kind: Kind) -> Self {
        Self {
            motion_interval: match kind {
                Kind::JetKvm => JETKVM_MOTION_INTERVAL,
                Kind::Computer => COMPUTER_MOTION_INTERVAL,
            },
            waiting: Mutex::default(),
            admitted: Notify::new(),
        }
    }

    /// Queues `message` after the reports already waiting, once the HID handshake opened
    /// the queue; earlier reports are dropped, as the device would ignore them.
    ///
    /// A repeated position leaves waiting scrolls adjacent.
    /// Adjacent moves with unchanged buttons keep only the latest position.
    /// Adjacent scrolls of the same kind add up, and all other reports keep their place.
    /// A report that finds the queue full is dropped and ends the session.
    pub(super) fn admit(&self, message: ClientMessage) {
        if self.waiting.lock().admit(message, Instant::now()) {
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
        let mut waiting = self.waiting.lock();
        waiting.reports.push_front(Queued::report(message));
    }

    /// Admits the key with its wait so that even an immediate refusal removes the press.
    pub(super) fn paste(self: &Arc<Self>, key: KeyUsage) -> Paste {
        let mut waiting = self.waiting.lock();
        waiting.pastes += 1;
        let number = waiting.pastes;
        if waiting.open && waiting.has_room() {
            waiting.reports.push_back(Queued::Paste(Some(number)));
            waiting.admit(
                ClientMessage::Keypress { key, pressed: true },
                Instant::now(),
            );
        }
        self.admitted.notify_one();
        Paste {
            queue: Arc::clone(self),
            number,
        }
    }

    fn settle(&self, paste: u64, goes: bool) {
        self.waiting.lock().settle(paste, goes);
        self.admitted.notify_one();
    }

    /// Whether the app holds ordinary keys, which the target lets go of unless they are kept alive.
    pub(super) fn keys_held(&self) -> bool {
        !self.waiting.lock().keys.is_empty()
    }

    /// Takes the app's word that it sent every key release up to `seen`, and returns when to say so
    /// again, if it holds an ordinary key.
    pub(super) fn confirm_keys(&self, seen: Instant) -> Option<Instant> {
        let mut waiting = self.waiting.lock();
        waiting.confirmed = waiting.confirmed.max(Some(seen));
        (!waiting.keys.is_empty()).then(|| seen + KEEP_ALIVE_INTERVAL)
    }

    /// Takes the device's report of the ordinary keys it holds.
    pub(super) fn set_reported(&self, keys: Vec<KeyUsage>) {
        self.waiting.lock().reported = keys;
    }

    /// Keeps the keys that the app holds down on the target, and presses those again that the device
    /// let go of, as it does when the network holds the keep-alives back.
    ///
    /// The target lets go of an ordinary key that the app has neither pressed nor confirmed for
    /// [`HOLD_LIMIT`], and it is pressed again too once the app confirms it.
    /// A modifier stays down until its release, as it repeats nothing.
    pub(super) fn keep_alive(&self, now: Instant) {
        let mut waiting = self.waiting.lock();
        // Another key that the app pressed since says nothing of this one, whose release can come next.
        let counts_as_held = |pressed: Instant| {
            let said = waiting.confirmed.map_or(pressed, |at| at.max(pressed));
            now.saturating_duration_since(said) < HOLD_LIMIT
        };
        // A key that waits with a paste was never down there.
        let is_paste_waiting = waiting.first_paste().is_some();
        let mut reports = Vec::new();
        for (&key, &pressed_here) in &waiting.keys {
            let pressed_there = waiting.delivered.keys.get(&key);
            if counts_as_held(pressed_here) {
                let is_down = pressed_there.is_some() && waiting.reported.contains(&key);
                let last_press = *pressed_there.unwrap_or(&pressed_here);
                if !is_down && !is_paste_waiting && now.duration_since(last_press) >= REPEAT_DELAY {
                    tracing::debug!(?key, "the computer let go of a held key; pressing it again");
                    reports.push(ClientMessage::Keypress { key, pressed: true });
                }
            } else if pressed_there.is_some() {
                tracing::debug!(?key, "the viewer stands still; letting go of a key");
                reports.push(ClientMessage::Keypress {
                    key,
                    pressed: false,
                });
            }
        }
        if waiting.keys.values().copied().any(counts_as_held) {
            reports.push(ClientMessage::KeypressKeepAlive);
        }
        for report in reports {
            waiting.queue_ahead(report);
        }
        self.admitted.notify_one();
    }

    /// Starts admitting the app's reports, once the HID handshake completed.
    pub(super) fn open(&self) {
        self.waiting.lock().open = true;
    }

    /// Stops admitting reports, as the session ends.
    pub(super) fn close(&self) {
        self.waiting.lock().open = false;
    }

    /// Hands reports to `write` in order and returns whether it took any.
    ///
    /// Stops at the first refusal or when a lone pointer move is not due yet.
    ///
    /// # Errors
    ///
    /// Returns the error of `write`, leaving the refused report first in the queue.
    pub(super) fn flush<E>(
        &self,
        now: Instant,
        mut write: impl FnMut(&[u8]) -> Result<bool, E>,
    ) -> Result<bool, E> {
        let mut waiting = self.waiting.lock();
        let mut any_taken = false;
        // Only a move held for its interval wakes the session; one SCTP refused waits for SCTP.
        waiting.held_until = None;
        while let Some(queued) = waiting.reports.front() {
            let message = match queued {
                Queued::Paste(Some(_)) => break,
                Queued::Paste(None) => {
                    waiting.reports.pop_front();
                    continue;
                }
                Queued::Report { message, .. } => message,
            };
            if let Some(due) = waiting
                .motion_due(self.motion_interval)
                .filter(|&due| now < due)
            {
                waiting.held_until = Some(due);
                break;
            }
            if !write(&message.encode())? {
                break;
            }
            if let Some(Queued::Report { message, .. }) = waiting.reports.pop_front() {
                if matches!(
                    message,
                    ClientMessage::Pointer { .. } | ClientMessage::Move { .. }
                ) {
                    waiting.pointer_sent = Some(now);
                }
                waiting.delivered.apply(&message, now);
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

    /// Replaces waiting reports with releases for every key and button the target holds.
    ///
    /// Waiting reports have not reached the target, so dropping them leaves nothing held.
    pub(super) fn release_all(&self) {
        let mut waiting = self.waiting.lock();
        let held = &waiting.delivered;
        let keyboard =
            (!held.keys.is_empty() || held.modifiers != Modifiers::default()).then(|| {
                ClientMessage::KeyboardReport {
                    modifiers: Modifiers::default(),
                    keys: Vec::new(),
                }
            });
        let pointer = held.pointer.and_then(|(x, y, buttons)| {
            (buttons != MouseButtons::default()).then_some(ClientMessage::Pointer {
                x,
                y,
                buttons: MouseButtons::default(),
            })
        });
        let up = MouseButtons::default();
        let pointer = pointer.or_else(|| {
            (held.move_buttons != up).then_some(ClientMessage::Move {
                x: 0,
                y: 0,
                buttons: up,
            })
        });
        waiting.reports = keyboard
            .into_iter()
            .chain(pointer)
            .map(Queued::report)
            .collect();
        waiting.keys.clear();
    }
}

/// The paste key and all later input wait until the target has the text.
///
/// Dropping it leaves the paste out, so that nothing waits for ever and no older text is pasted.
#[derive(Debug)]
pub struct Paste {
    queue: Arc<HidQueue>,
    number: u64,
}

impl Paste {
    /// Lets the paste go, as the target has its text.
    pub fn go(self) {
        self.queue.settle(self.number, true);
    }
}

impl Drop for Paste {
    fn drop(&mut self) {
        // One that went no longer waits.
        self.queue.settle(self.number, false);
    }
}

/// Updates `keys`, the ordinary keys held and when each was pressed, with a `message` from `now`.
fn track_keys(keys: &mut HashMap<KeyUsage, Instant>, message: &ClientMessage, now: Instant) {
    match message {
        ClientMessage::Keypress { key, .. } if MODIFIER_USAGES.contains(&key.0) => {}
        ClientMessage::Keypress { key, pressed: true } => {
            keys.insert(*key, now);
        }
        ClientMessage::Keypress {
            key,
            pressed: false,
        } => {
            keys.remove(key);
        }
        ClientMessage::KeyboardReport { keys: held, .. } => {
            *keys = held.iter().map(|key| (*key, now)).collect();
        }
        _ => {}
    }
}

impl InputState {
    fn apply(&mut self, message: &ClientMessage, now: Instant) {
        track_keys(&mut self.keys, message, now);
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
                }
            }
            ClientMessage::KeyboardReport { modifiers, .. } => self.modifiers = *modifiers,
            ClientMessage::Pointer { x, y, buttons } => {
                self.pointer = Some((*x, *y, *buttons));
                self.move_buttons = MouseButtons::default();
            }
            ClientMessage::Move { buttons, .. } => {
                self.pointer = None;
                self.move_buttons = *buttons;
            }
            ClientMessage::Handshake
            | ClientMessage::TapMediaKey(_)
            | ClientMessage::KeypressKeepAlive
            | ClientMessage::Wheel { .. }
            | ClientMessage::Scroll { .. }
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
    fn open_queue(kind: Kind) -> HidQueue {
        let queue = HidQueue::new(kind);
        queue.push_front(ClientMessage::Handshake);
        queue.open();
        let result: Result<bool, std::convert::Infallible> =
            queue.flush(Instant::now(), |_| Ok(true));
        assert_that!(result, ok(eq(true)));
        queue
    }

    /// Returns the reports sent at `now` when SCTP accepts every write.
    fn take_all(queue: &HidQueue, now: Instant) -> Vec<Vec<u8>> {
        let mut sent = Vec::new();
        let result: Result<bool, std::convert::Infallible> = queue.flush(now, |bytes| {
            sent.push(bytes.to_vec());
            Ok(true)
        });
        assert_that!(result, ok(anything()));
        sent
    }

    #[gtest]
    fn a_burst_of_pointer_moves_and_scrolls_goes_out_in_one_flush() {
        let queue = open_queue(Kind::Computer);
        for step in 0..16 {
            queue.admit(pointer(
                f64::from(step) / 16.0,
                0.2,
                MouseButtons::default(),
            ));
            queue.admit(ClientMessage::Scroll {
                vertical: 3,
                horizontal: 0,
            });
        }
        expect_that!(take_all(&queue, Instant::now()), len(eq(32)));
    }

    /// Repeated positions between scrolls on a Mac must leave those scrolls adjacent.
    #[gtest]
    fn waiting_scrolls_add_up() {
        let queue = open_queue(Kind::Computer);
        let scroll = |vertical, horizontal| ClientMessage::Scroll {
            vertical,
            horizontal,
        };
        let up = MouseButtons::default();
        let down = up.with(MouseButtons::PRIMARY, true);
        let start = pointer(0.1, 0.2, up);
        let now = Instant::now();
        queue.admit(start.clone());
        queue.admit(scroll(3, 0));
        // SCTP takes the position but refuses the scroll.
        let result: Result<bool, std::convert::Infallible> =
            queue.flush(now, |bytes| Ok(bytes == start.encode()));
        assert_that!(result, ok(eq(true)));
        for _ in 1..QUEUE_LIMIT * 2 {
            queue.admit(start.clone());
            queue.admit(scroll(3, 0));
        }
        queue.admit(scroll(-1000, 7));
        expect_that!(take_all(&queue, now), eq(&[scroll(536, 7).encode()]));

        // After a display wakes, even the same position must go out again.
        queue.admit(start.clone());
        queue.admit(scroll(3, 0));
        queue.admit(start.clone());
        queue.admit(scroll(3, 0));
        queue.admit(pointer(0.3, 0.2, up));
        queue.admit(scroll(5, 0));
        queue.admit(pointer(0.3, 0.2, down));
        queue.admit(scroll(6, 0));
        queue.admit(pointer(0.3, 0.2, up));
        queue.admit(scroll(7, 0));
        queue.admit(keypress(KeyUsage(0x04), true));
        queue.admit(scroll(5, 0));
        queue.admit(scroll(i16::MAX, 0));
        assert_that!(queue.check(), ok(eq(())));
        expect_that!(
            take_all(&queue, now),
            eq(&[
                start.encode(),
                scroll(6, 0).encode(),
                pointer(0.3, 0.2, up).encode(),
                scroll(5, 0).encode(),
                pointer(0.3, 0.2, down).encode(),
                scroll(6, 0).encode(),
                pointer(0.3, 0.2, up).encode(),
                scroll(7, 0).encode(),
                keypress(KeyUsage(0x04), true).encode(),
                scroll(5, 0).encode(),
                scroll(i16::MAX, 0).encode(),
            ])
        );
    }

    /// As soon as SCTP takes a report it goes out, and only the rest add up.
    #[gtest]
    fn wheel_turns_add_up_while_sctp_is_full() {
        let queue = open_queue(Kind::Computer);
        let wheel = |vertical, horizontal| ClientMessage::Wheel {
            vertical,
            horizontal,
        };
        let here = pointer(0.0, 0.0, MouseButtons::default());
        let now = Instant::now();
        queue.admit(here.clone());
        queue.admit(wheel(1, -1));
        expect_that!(
            take_all(&queue, now),
            eq(&[here.encode(), wheel(1, -1).encode()])
        );

        queue.admit(here.clone());
        queue.admit(wheel(1, -1));
        let result: Result<bool, std::convert::Infallible> = queue.flush(now, |_| Ok(false));
        assert_that!(result, ok(eq(false)));
        for _ in 1..300 {
            queue.admit(wheel(1, -1));
        }
        queue.admit(wheel(-1, 0));
        let fine = ClientMessage::Scroll {
            vertical: 1,
            horizontal: 0,
        };
        queue.admit(fine.clone());
        queue.admit(wheel(1, 0));
        assert_that!(queue.check(), ok(eq(())));
        expect_that!(
            take_all(&queue, now),
            eq(&[
                here.encode(),
                wheel(127, -127).encode(),
                wheel(127, -127).encode(),
                wheel(45, -46).encode(),
                fine.encode(),
                wheel(1, 0).encode(),
            ])
        );
    }

    /// A press, a drag, a release and a hover reach the target where they happened: the
    /// press at A, the drag's end at C, the release at C, and the hover's end at E.
    #[test]
    fn button_changes_keep_their_place_and_position() {
        let up = MouseButtons::default();
        let down = up.with(MouseButtons::PRIMARY, true);
        let queue = open_queue(Kind::JetKvm);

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
            take_all(&queue, now),
            eq(&vec![
                pointer(0.1, 0.1, down).encode(),
                pointer(0.3, 0.3, down).encode(),
                pointer(0.3, 0.3, up).encode(),
            ])
        );
        // The hover waits one interval behind the release, and then nothing is left to send.
        assert_that!(
            take_all(&queue, now + JETKVM_MOTION_INTERVAL),
            eq(&vec![pointer(0.5, 0.5, up).encode()])
        );
        assert_that!(take_all(&queue, now + JETKVM_MOTION_INTERVAL), is_empty());
    }

    #[gtest]
    fn relative_moves_add_up_and_release_buttons() {
        let (up, down) = (MouseButtons::default(), MouseButtons::PRIMARY);
        let rel = |x, y, buttons| ClientMessage::Move { x, y, buttons };
        let (queue, now) = (open_queue(Kind::Computer), Instant::now());
        for m in [rel(5, -3, up), rel(7, 1, up)] {
            queue.admit(m);
        }
        expect_that!(take_all(&queue, now), eq(&[rel(12, -2, up).encode()]));
        for m in [rel(4, 2, up), rel(-1, 8, up)] {
            queue.admit(m);
        }
        expect_that!(take_all(&queue, now), is_empty());
        let later = now + COMPUTER_MOTION_INTERVAL;
        expect_that!(take_all(&queue, later), eq(&[rel(3, 10, up).encode()]));
        queue.admit(rel(1, 1, down));
        expect_that!(take_all(&queue, later), eq(&[rel(1, 1, down).encode()]));
        queue.release_all();
        expect_that!(take_all(&queue, later), eq(&[rel(0, 0, up).encode()]));
    }

    /// Moves go out at most once per interval, each the newest position, while a button
    /// change sends the waiting move and itself at once, so a click lands where it was made.
    #[test]
    fn moves_are_paced_and_clicks_are_not() {
        for (kind, interval) in [
            (Kind::JetKvm, JETKVM_MOTION_INTERVAL),
            (Kind::Computer, COMPUTER_MOTION_INTERVAL),
        ] {
            let up = MouseButtons::default();
            let down = up.with(MouseButtons::PRIMARY, true);
            let queue = open_queue(kind);
            let start = Instant::now();

            // The first move goes at once.
            queue.admit(pointer(0.1, 0.1, up));
            assert_that!(
                take_all(&queue, start),
                eq(&vec![pointer(0.1, 0.1, up).encode()])
            );

            // Moves inside the interval merge and wait for its end.
            queue.admit(pointer(0.2, 0.2, up));
            queue.admit(pointer(0.3, 0.3, up));
            let soon = start + interval / 2;
            assert_that!(take_all(&queue, soon), is_empty());
            assert_that!(queue.held_until(), some(eq(start + interval)));

            // Refused by SCTP when it is due, the held move waits for SCTP, without a wake-up of its
            // own that would spin the session; once SCTP takes it, it goes out.
            let next = start + interval;
            let result: Result<bool, std::convert::Infallible> = queue.flush(next, |_| Ok(false));
            assert_that!(result, ok(eq(false)));
            assert_that!(queue.held_until(), none());
            assert_that!(
                take_all(&queue, next),
                eq(&vec![pointer(0.3, 0.3, up).encode()])
            );

            // A press right after a move sends both at once, in order.
            queue.admit(pointer(0.4, 0.4, up));
            queue.admit(pointer(0.4, 0.4, down));
            assert_that!(
                take_all(&queue, next + Duration::from_millis(1)),
                eq(&vec![
                    pointer(0.4, 0.4, up).encode(),
                    pointer(0.4, 0.4, down).encode(),
                ])
            );
            assert_that!(queue.held_until(), none());
        }
    }

    /// Reports from before the HID handshake are dropped, as the device would ignore them.
    #[test]
    fn reports_before_the_handshake_are_dropped() {
        let queue = HidQueue::new(Kind::JetKvm);
        queue.admit(ClientMessage::KeypressKeepAlive);
        assert_that!(take_all(&queue, Instant::now()), is_empty());
    }

    /// A button the target holds is released at the last delivered position when the
    /// session closes, and reports that never left are dropped instead of sent.
    #[test]
    fn release_all_releases_what_the_target_holds() {
        let up = MouseButtons::default();
        let down = up.with(MouseButtons::PRIMARY, true);
        let queue = open_queue(Kind::JetKvm);
        queue.admit(pointer(0.25, 0.75, down));
        queue.admit(ClientMessage::Keypress {
            key: KeyUsage(0xE1),
            pressed: true,
        });

        // SCTP takes only the press; the shift press stays queued.
        let mut room = 1;
        let now = Instant::now();
        let result: Result<bool, std::convert::Infallible> = queue.flush(now, |_| {
            let accepted = room > 0;
            room -= 1;
            Ok(accepted)
        });
        assert_that!(result, ok(eq(true)));

        queue.close();
        queue.release_all();
        // The undelivered shift press is gone, so only the button needs releasing.
        assert_that!(
            take_all(&queue, now),
            eq(&vec![pointer(0.25, 0.75, up).encode()])
        );
    }

    /// Only the paste and the reports after it wait, and they keep their order.
    #[test]
    fn a_paste_waits_for_its_text() {
        let up = MouseButtons::default();
        let queue = Arc::new(open_queue(Kind::Computer));
        let (control, v, enter) = (KeyUsage(0xE0), KeyUsage(0x19), KeyUsage(0x28));
        queue.admit(keypress(control, true));
        let scroll = |vertical| ClientMessage::Scroll {
            vertical,
            horizontal: 0,
        };
        queue.admit(scroll(1));
        let first = queue.paste(v);
        queue.admit(keypress(v, false));
        queue.admit(scroll(2));
        queue.admit(scroll(3));
        let second = queue.paste(v);
        queue.admit(keypress(enter, true));
        queue.admit(pointer(0.5, 0.5, up));

        let now = Instant::now();
        let sent = take_all(&queue, now);
        assert_that!(
            sent,
            eq(&vec![keypress(control, true).encode(), scroll(1).encode()])
        );
        // The text of the second one is there first.
        second.go();
        assert_that!(take_all(&queue, now), is_empty());
        first.go();
        let rest = [
            keypress(v, true),
            keypress(v, false),
            scroll(5),
            keypress(v, true),
            keypress(enter, true),
            pointer(0.5, 0.5, up),
        ];
        let rest: Vec<_> = rest.iter().map(ClientMessage::encode).collect();
        assert_that!(take_all(&queue, now), eq(&rest));
    }

    /// Refusing the first paste cannot cancel a later one whose answer came first.
    #[test]
    fn a_paste_survives_an_earlier_refusal() {
        let queue = Arc::new(open_queue(Kind::Computer));
        let v = KeyUsage(0x19);
        let first = queue.paste(v);
        queue.admit(keypress(v, false));
        queue.paste(v).go();
        drop(first);
        let sent = take_all(&queue, Instant::now());
        assert_that!(
            sent,
            eq(&vec![
                keypress(v, false).encode(),
                keypress(v, true).encode()
            ])
        );
        assert_that!(queue.keys_held(), eq(true));
    }

    /// A refused paste drops subsequent presses and leaves no key held or repeating.
    #[test]
    fn a_paste_that_is_left_out_leaves_nothing_behind() {
        let queue = Arc::new(open_queue(Kind::Computer));
        let (control, v, enter) = (KeyUsage(0xE0), KeyUsage(0x19), KeyUsage(0x28));
        let start = Instant::now();
        queue.admit(keypress(control, true));
        let paste = queue.paste(v);
        queue.admit(keypress(control, false));
        queue.admit(keypress(enter, true));
        assert_that!(take_all(&queue, start), len(eq(1)));

        // The V is held while it waits, for long enough to be pressed again.
        let later = REPEAT_DELAY * 2;
        queue.confirm_keys(start + later);
        let kept = kept_alive(&queue, start, later);
        assert_that!(kept, eq(&vec![ClientMessage::KeypressKeepAlive.encode()]));

        drop(paste);
        let left = take_all(&queue, start + later);
        assert_that!(left, eq(&vec![keypress(control, false).encode()]));
        assert_that!(
            queue.waiting.lock().delivered.modifiers,
            eq(Modifiers::default())
        );
        assert_that!(queue.keys_held(), eq(false));
        // Its release comes later.
        queue.admit(keypress(v, false));
        assert_that!(take_all(&queue, start + later), len(eq(1)));
    }

    /// A session that ends lets go of what the target holds, whatever waits.
    #[test]
    fn a_waiting_paste_does_not_hold_the_release_up() {
        let queue = Arc::new(open_queue(Kind::Computer));
        queue.admit(keypress(KeyUsage(0xE0), true));
        let paste = queue.paste(KeyUsage(0x19));
        let now = Instant::now();
        assert_that!(take_all(&queue, now), len(eq(1)));
        queue.close();
        queue.release_all();
        assert_that!(take_all(&queue, now), len(eq(1)));
        assert_that!(queue.waiting.lock().delivered, eq(&InputState::default()));
        paste.go();
        assert_that!(queue.is_empty(), eq(true));
    }

    /// A write error leaves the refused report queued, and the target's state reflects
    /// only what was taken.
    #[test]
    fn refused_reports_stay_queued() {
        let queue = open_queue(Kind::JetKvm);
        queue.admit(ClientMessage::Keypress {
            key: KeyUsage(0x04),
            pressed: true,
        });
        let now = Instant::now();
        let result: Result<bool, &str> = queue.flush(now, |_| Err("broken"));
        assert_that!(result, err(eq("broken")));
        assert_that!(queue.waiting.lock().delivered.keys, is_empty());

        // The next flush sends the refused press, and only then does the target hold it.
        let result: Result<bool, &str> = queue.flush(now, |_| Ok(true));
        assert_that!(result, ok(eq(true)));
        assert_that!(queue.waiting.lock().delivered.keys, len(eq(1)));
    }

    /// A report that finds the queue full is dropped and ends the session, instead of the
    /// queue growing.
    #[test]
    fn a_full_queue_ends_the_session() {
        let queue = open_queue(Kind::JetKvm);
        for _ in 0..QUEUE_LIMIT {
            queue.admit(ClientMessage::KeypressKeepAlive);
        }
        assert_that!(queue.check(), ok(()));

        queue.admit(ClientMessage::KeypressKeepAlive);
        assert_that!(queue.check(), err(eq(Backlog)));
        assert_that!(take_all(&queue, Instant::now()), len(eq(QUEUE_LIMIT)));
    }

    /// Returns the press or release of the `key`.
    fn keypress(key: KeyUsage, pressed: bool) -> ClientMessage {
        ClientMessage::Keypress { key, pressed }
    }

    /// Returns what goes out at the interval at which held keys are kept down, `after` the `start`.
    fn kept_alive(queue: &HidQueue, start: Instant, after: Duration) -> Vec<Vec<u8>> {
        let now = start + after;
        queue.keep_alive(now);
        take_all(queue, now)
    }

    /// A held key the device let go of is pressed again once the target would repeat it, while a key
    /// the device still holds is only kept alive.
    #[test]
    fn a_key_the_device_let_go_of_is_pressed_again() {
        let [lost, held] = [0x04, 0x05].map(KeyUsage);
        let keep_alive = ClientMessage::KeypressKeepAlive.encode();
        let queue = open_queue(Kind::JetKvm);
        queue.admit(keypress(lost, true));
        queue.admit(keypress(held, true));
        let start = Instant::now();
        take_all(&queue, start);
        queue.set_reported(vec![held]);

        // A tap may still end, which must not type twice.
        let tap = Duration::from_millis(200);
        queue.confirm_keys(start + tap);
        assert_that!(
            kept_alive(&queue, start, tap),
            eq(&vec![keep_alive.clone()])
        );

        queue.confirm_keys(start + REPEAT_DELAY);
        assert_that!(
            kept_alive(&queue, start, REPEAT_DELAY),
            eq(&vec![keypress(lost, true).encode(), keep_alive])
        );
    }

    /// While the app stands still, the target lets go of an ordinary key before it would repeat it,
    /// and keeps a modifier, which repeats nothing.
    ///
    /// Back after a short time and with the key still down, the app has it pressed again; a tap whose
    /// release it only hears of then is over.
    #[test]
    fn an_app_that_stands_still_holds_no_key() {
        let [key, shift] = [0x04, 0xE1].map(KeyUsage);
        let millis = Duration::from_millis;
        for still_held in [true, false] {
            let queue = open_queue(Kind::JetKvm);
            queue.admit(keypress(shift, true));
            queue.admit(keypress(key, true));
            let start = Instant::now();
            // A busy computer may have pressed them long before.
            queue.confirm_keys(start);
            take_all(&queue, start);
            queue.set_reported(vec![key]);

            // A short stop, as when the window changes its size, lets go of nothing.
            for after in [50, 100, 150].map(millis) {
                assert_that!(
                    kept_alive(&queue, start, after),
                    eq(&vec![ClientMessage::KeypressKeepAlive.encode()])
                );
            }
            // Longer, and nothing says that the key is held.
            assert_that!(
                kept_alive(&queue, start, millis(200)),
                eq(&vec![keypress(key, false).encode()])
            );
            queue.set_reported(Vec::new());
            assert_that!(kept_alive(&queue, start, millis(600)), is_empty());

            // What the app did just before it stood still was not the last that happened.
            queue.confirm_keys(start + millis(10));
            assert_that!(kept_alive(&queue, start, millis(650)), is_empty());
            if still_held {
                queue.confirm_keys(start + millis(660));
                assert_that!(
                    kept_alive(&queue, start, millis(700)),
                    eq(&vec![
                        keypress(key, true).encode(),
                        ClientMessage::KeypressKeepAlive.encode()
                    ])
                );
            } else {
                queue.admit(keypress(key, false));
                assert_that!(
                    take_all(&queue, start + millis(660)),
                    eq(&vec![keypress(key, false).encode()])
                );
                assert_that!(queue.keys_held(), eq(false));
            }
        }
    }

    /// A key whose release waits in an app that stood still is not pressed again when another key event
    /// comes before that release, as in fast typing.
    #[test]
    fn another_key_does_not_confirm_the_first() {
        let [first, second, shift] = [0x04, 0x05, 0xE1].map(KeyUsage);
        let millis = Duration::from_millis;
        for (other, kept) in [
            (
                keypress(second, true),
                vec![ClientMessage::KeypressKeepAlive.encode()],
            ),
            (keypress(shift, false), Vec::new()),
        ] {
            let queue = open_queue(Kind::JetKvm);
            let start = Instant::now();
            let admit = |message, after| {
                queue.waiting.lock().admit(message, start + millis(after));
            };
            admit(keypress(shift, true), 0);
            admit(keypress(first, true), 0);
            take_all(&queue, start);
            assert_that!(
                kept_alive(&queue, start, millis(200)),
                eq(&vec![keypress(first, false).encode()])
            );

            // The app is back, and the connection has its turn between the two events.
            admit(other.clone(), 900);
            let mut expected = vec![other.encode()];
            expected.extend(kept.clone());
            assert_that!(kept_alive(&queue, start, millis(910)), eq(&expected));
            admit(keypress(first, false), 920);
            queue.confirm_keys(start + millis(900));
            let mut expected = vec![keypress(first, false).encode()];
            expected.extend(kept);
            assert_that!(kept_alive(&queue, start, millis(930)), eq(&expected));
        }
    }
}
