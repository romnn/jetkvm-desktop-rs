//! What is told of the TVs, which every way to one shares: the status, and the one PIN the user
//! is asked for at a time.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::{Notify, oneshot};

use crate::{Event, Failure, PinRequest, Playing, Stage, Status, Tv};

/// The number of the next request for a PIN, which no other one gets.
static REQUESTS: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct State {
    status: Status,
    /// The status as it was reported last, once it was.
    reported: Option<Status>,
    /// Where the PIN goes that [`Status::pairing`] asks for.
    entered: Option<oneshot::Sender<String>>,
}

/// The status of one time of being there for the TVs, which begins with nothing in it.
pub(crate) struct Report<'a> {
    state: RefCell<State>,
    /// Told of each change.
    changed: Notify,
    events: &'a dyn Fn(Event),
}

impl<'a> Report<'a> {
    pub(crate) fn new(events: &'a dyn Fn(Event)) -> Self {
        Self {
            state: RefCell::default(),
            changed: Notify::new(),
            events,
        }
    }

    /// Changes the status, and reports it if that is another one now, or the first.
    pub(crate) fn change(&self, change: impl FnOnce(&mut Status)) {
        let mut state = self.state.borrow_mut();
        change(&mut state.status);
        if state.reported.as_ref() != Some(&state.status) {
            let status = state.status.clone();
            state.reported = Some(status.clone());
            (self.events)(Event::On(status));
            self.changed.notify_waiters();
        }
    }

    /// Tells that `tv` is about to play the stream, or the test in its place.
    pub(crate) fn connect(&self, tv: &Tv, is_test: bool) {
        let playing = Playing {
            tv: tv.clone(),
            stage: Stage::Connecting,
            needs_h264: false,
            has_sound: false,
            is_test,
        };
        self.change(|status| status.playing = Some(playing));
    }

    pub(crate) fn fail(&self, failure: Failure) {
        (self.events)(Event::Failed(failure));
    }

    /// Waits until no TV plays the stream, is about to, or waits for its PIN.
    pub(crate) async fn idle(&self) {
        loop {
            let changed = self.changed.notified();
            let is_idle = {
                let status = &self.state.borrow().status;
                status.playing.is_none() && status.pairing.is_none()
            };
            if is_idle {
                return;
            }
            changed.await;
        }
    }

    pub(crate) fn want_keyframe(&self) {
        (self.events)(Event::KeyframeWanted);
    }

    /// Asks the user for the PIN a TV shows, and waits for it; returns `None` at once while
    /// another TV waits for its own.
    ///
    /// Dropping the future takes the question back.
    pub(crate) async fn ask_pin(&self) -> Option<String> {
        if self.state.borrow().status.pairing.is_some() {
            return None;
        }
        let request = PinRequest(REQUESTS.fetch_add(1, Ordering::Relaxed));
        let (entered, pin) = oneshot::channel();
        self.state.borrow_mut().entered = Some(entered);
        self.change(|status| status.pairing = Some(request));
        let _question = Question {
            report: self,
            request,
        };
        pin.await.ok()
    }

    /// Takes back the question for a PIN if it is all that is going on, as the user does not answer it.
    pub(crate) fn dismiss_pin(&self) {
        let mut state = self.state.borrow_mut();
        if state.status.playing.is_none() {
            state.entered = None;
        }
    }

    /// Hands over the PIN the user entered for `request`, if that still waits for it.
    pub(crate) fn enter_pin(&self, request: PinRequest, pin: String) {
        if self.state.borrow().status.pairing != Some(request) {
            return;
        }
        let entered = self.state.borrow_mut().entered.take();
        // A TV that gave up just now has no use for the PIN any more.
        if entered.is_some_and(|entered| entered.send(pin).is_err()) {
            tracing::debug!("the TV gave up pairing");
        }
        self.change(|status| status.pairing = None);
    }
}

/// Takes the question for a PIN back when it is dropped, whatever ended it.
struct Question<'a> {
    report: &'a Report<'a>,
    request: PinRequest,
}

impl Drop for Question<'_> {
    fn drop(&mut self) {
        // Once it was answered, the question may already be another TV's.
        self.report.change(|status| {
            status.pairing.take_if(|asked| *asked == self.request);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::cell::Cell;
    use std::future::Future as _;
    use std::task::{Context, Poll, Waker};

    /// The question of a TV that is done, or gave up, never ends the next TV's, and a PIN goes
    /// only to the request the user saw it for.
    #[test]
    fn a_pin_belongs_to_one_request() -> googletest::Result<()> {
        let reports = Cell::new(0);
        let count = |_| reports.set(reports.get() + 1);
        let report = Report::new(&count);
        report.change(|_| ());
        assert_that!(reports.get(), eq(1));
        let asked = || report.state.borrow().status.pairing;
        let mut context = Context::from_waker(Waker::noop());

        let mut one = Box::pin(report.ask_pin());
        assert_that!(one.as_mut().poll(&mut context).is_pending(), eq(true));
        let first = asked().or_fail()?;
        assert_that!(reports.get(), eq(2));
        {
            // Only one TV can ask at a time, and the one that is refused changes nothing.
            let mut two = std::pin::pin!(report.ask_pin());
            assert_that!(two.as_mut().poll(&mut context), eq(&Poll::Ready(None)));
        }
        assert_that!(asked(), some(eq(first)));
        assert_that!(reports.get(), eq(2));

        // A PIN for a request that is over is not the next one's.
        report.enter_pin(PinRequest(0), "1234".into());
        assert_that!(asked(), some(eq(first)));
        report.enter_pin(first, "1234".into());
        assert_that!(asked(), none());
        {
            // The next one asks before the first one goes on.
            let mut two = std::pin::pin!(report.ask_pin());
            assert_that!(two.as_mut().poll(&mut context).is_pending(), eq(true));
            let entered = one.as_mut().poll(&mut context);
            assert_that!(entered, eq(&Poll::Ready(Some("1234".into()))));
            drop(one);
            assert_that!(asked(), some(not(eq(first))));
            // It gives up, which drops its question.
        }
        assert_that!(asked(), none());
        // Each change since the first request was reported once: entered, asked, given up.
        assert_that!(reports.get(), eq(5));
        Ok(())
    }
}
