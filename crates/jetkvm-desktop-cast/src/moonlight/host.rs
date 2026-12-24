//! What the thread knows of the TVs while it is switched on: the identity and the paired ones,
//! and the pairing, the launch and the stream underway.
//!
//! A new one begins each time the TVs are to be served, so nothing of them is left when that
//! ends.
//! Every change that shows goes through [`Host::change`], which reports the status whenever a
//! change gave it another value.

use std::cell::RefCell;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use crate::moonlight::identity::{Certificate, Identity};
use crate::moonlight::pairing::{Pairing, PairingError};
use crate::moonlight::stream::Stream;
use crate::{Codec, Event, PinRequest, Status};

/// How long a TV may take to set up what it launched.
const SETUP: Duration = Duration::from_secs(30);

/// The number of the next request for a PIN, which no other one gets.
static REQUESTS: AtomicU64 = AtomicU64::new(1);

/// A pairing underway.
struct Asking {
    request: PinRequest,
    pairing: Pairing,
    /// The wait for the PIN, until the user has entered it.
    entered: Option<oneshot::Sender<()>>,
}

/// What a paired TV launched.
#[derive(Debug)]
pub(crate) struct Launch {
    /// Where the TV launched it from, and the only address its streams may be set up from.
    pub(crate) tv: IpAddr,
    /// The address of this computer the TV reached, and the only one it takes the streams from.
    pub(crate) local: IpAddr,
    /// The key of all its streams, which came over HTTPS.
    pub(crate) key: [u8; 16],
    pub(crate) key_id: u32,
    /// What the TV sends to the video and audio ports, to show where its streams go.
    pub(crate) video_ping: [u8; 16],
    pub(crate) audio_ping: [u8; 16],
    /// What the TV connects to the control port with.
    pub(crate) connect: u32,
}

/// The form in which the TV wants the streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Format {
    pub(crate) codec: Codec,
    pub(crate) packet_size: usize,
    pub(crate) minimum_parity: usize,
    /// How many milliseconds of sound go into a packet.
    pub(crate) sound_ms: u32,
}

/// A launch whose stream the TV still sets up.
pub(crate) struct Pending {
    pub(crate) launch: Launch,
    /// What the TV announced, once it has.
    pub(crate) format: Option<Format>,
    since: Instant,
}

impl Pending {
    /// Whether the TV at `tv` launched it, and not too long ago.
    fn is_of(&self, tv: IpAddr) -> bool {
        self.launch.tv == tv && self.since.elapsed() < SETUP
    }
}

struct State {
    identity: Identity,
    /// The codec of the newest picture.
    codec: Option<Codec>,
    pairing: Option<Asking>,
    launch: Option<Pending>,
    /// The address of the TV that plays.
    playing: Option<IpAddr>,
    /// The status as it was reported last, once it was.
    reported: Option<Status>,
}

impl State {
    fn status(&self) -> Status {
        let waiting = self.pairing.as_ref();
        let waiting = waiting.filter(|asking| asking.entered.is_some());
        Status {
            pairing: waiting.map(|asking| asking.request),
            paired: self.identity.paired().len(),
            streaming: self.playing,
        }
    }
}

/// The state the servers and the stream share, which all run in one task.
pub(crate) struct Host<'a> {
    pub(crate) name: &'a str,
    state: RefCell<State>,
    events: &'a dyn Fn(Event),
}

impl<'a> Host<'a> {
    pub(crate) fn new(
        name: &'a str,
        identity: Identity,
        codec: Option<Codec>,
        events: &'a dyn Fn(Event),
    ) -> Self {
        let state = State {
            identity,
            codec,
            pairing: None,
            launch: None,
            playing: None,
            reported: None,
        };
        Self {
            name,
            state: RefCell::new(state),
            events,
        }
    }

    /// Changes the state, and reports the status if that is another one now.
    fn change<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        let mut state = self.state.borrow_mut();
        let result = change(&mut state);
        let status = state.status();
        if state.reported.as_ref() != Some(&status) {
            state.reported = Some(status.clone());
            (self.events)(Event::On(status));
        }
        result
    }

    /// Reports that the TVs are served, with none of them doing anything yet.
    pub(crate) fn report(&self) {
        self.change(|_| ());
    }

    pub(crate) fn id(&self) -> String {
        self.state.borrow().identity.id()
    }

    pub(crate) fn certificate(&self) -> Certificate {
        self.state.borrow().identity.certificate().clone()
    }

    pub(crate) fn is_paired(&self, certificate: &[u8]) -> bool {
        self.state.borrow().identity.is_paired(certificate)
    }

    pub(crate) fn want_keyframe(&self) {
        (self.events)(Event::KeyframeWanted);
    }

    /// Starts pairing a TV, and waits until the user has entered the PIN it shows; returns
    /// whether they did, and `false` at once while another pairing waits.
    pub(crate) async fn wait_for_pin(&self, tv: IpAddr, pairing: Pairing) -> bool {
        let (entered, pin) = oneshot::channel();
        let request = self.change(|state| {
            let waits = |asking: &Asking| asking.entered.is_some();
            if state.pairing.as_ref().is_some_and(waits) {
                return None;
            }
            let request = PinRequest {
                tv,
                number: REQUESTS.fetch_add(1, Ordering::Relaxed),
            };
            state.pairing = Some(Asking {
                request,
                pairing,
                entered: Some(entered),
            });
            Some(request)
        });
        let Some(request) = request else {
            return false;
        };
        // A TV that gives up closes its connection, which drops this future.
        let _waiting = PinWait {
            host: self,
            request,
        };
        pin.await.is_ok()
    }

    /// Takes the PIN the user entered for `request`, if that still waits for it.
    pub(crate) fn enter_pin(&self, request: PinRequest, pin: &str) {
        self.change(|state| {
            if let Some(asking) = &mut state.pairing
                && asking.request == request
                && let Some(entered) = asking.entered.take()
            {
                asking.pairing.enter_pin(pin);
                // A TV that gave up just now has no use for the PIN any more.
                if entered.send(()).is_err() {
                    tracing::debug!("the TV gave up pairing");
                }
            }
        });
    }

    /// Runs one step of the pairing the TV at `tv` has underway.
    pub(crate) fn pairing_step(
        &self,
        tv: IpAddr,
        step: impl FnOnce(&mut Pairing, &Identity) -> Result<Vec<u8>, PairingError>,
    ) -> Result<Vec<u8>, PairingError> {
        let mut state = self.state.borrow_mut();
        let State {
            identity, pairing, ..
        } = &mut *state;
        let asking = pairing.as_mut();
        let asking = asking
            .filter(|asking| asking.request.tv == tv)
            .ok_or(PairingError::Unexpected)?;
        step(&mut asking.pairing, identity)
    }

    /// Ends the pairing of the TV at `tv`, which `secret` must prove, and remembers the TV.
    pub(crate) fn finish_pairing(&self, tv: IpAddr, secret: &[u8]) -> Result<(), PairingError> {
        self.change(|state| {
            let asking = state.pairing.take_if(|asking| asking.request.tv == tv);
            let pairing = asking.ok_or(PairingError::Unexpected)?.pairing;
            let certificate = pairing.finish(secret)?;
            let saved = state.identity.pair(certificate);
            saved
                .inspect_err(|err| tracing::error!(?err, "a TV cannot be paired"))
                .map_err(|_| PairingError::Unsaved)?;
            tracing::info!(%tv, "paired a TV");
            Ok(())
        })
    }

    pub(crate) fn launch(&self, launch: Launch) {
        self.state.borrow_mut().launch = Some(Pending {
            launch,
            format: None,
            since: Instant::now(),
        });
    }

    /// Runs `with` on the launch the TV at `tv` still sets up, and the codec of the pictures.
    pub(crate) fn with_pending<R>(
        &self,
        tv: IpAddr,
        with: impl FnOnce(&mut Pending, Option<Codec>) -> R,
    ) -> Option<R> {
        let mut state = self.state.borrow_mut();
        let codec = state.codec;
        let pending = state.launch.as_mut();
        let pending = pending.filter(|pending| pending.is_of(tv))?;
        Some(with(pending, codec))
    }

    /// Takes the stream the TV at `tv` launched and set up, as its key is good for one stream.
    pub(crate) fn take_set_up(&self, tv: IpAddr) -> Option<Stream> {
        let mut state = self.state.borrow_mut();
        let set_up = |pending: &mut Pending| pending.is_of(tv) && pending.format.is_some();
        let pending = state.launch.take_if(set_up)?;
        Some(Stream {
            format: pending.format?,
            launch: pending.launch,
        })
    }

    pub(crate) fn codec(&self) -> Option<Codec> {
        self.state.borrow().codec
    }

    /// Notes the codec of the newest picture.
    pub(crate) fn set_codec(&self, codec: Codec) {
        self.state.borrow_mut().codec = Some(codec);
    }

    /// Notes the TV that plays the stream, if one does.
    pub(crate) fn set_playing(&self, tv: Option<IpAddr>) {
        self.change(|state| state.playing = tv);
    }
}

/// Ends the wait for a PIN when it is dropped, whatever ended it.
struct PinWait<'a> {
    host: &'a Host<'a>,
    request: PinRequest,
}

impl Drop for PinWait<'_> {
    fn drop(&mut self) {
        // Without a PIN the pairing cannot go on, and with one it is no longer this wait's.
        self.host.change(|state| {
            state
                .pairing
                .take_if(|asking| asking.request == self.request && asking.entered.is_some());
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

    /// The wait of a TV that is done, or gave up, never ends the next TV's, and a PIN goes only
    /// to the request the user saw it for.
    #[test]
    fn a_pin_belongs_to_one_request() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let identity = Identity::open(&directory.path().join("computer.pem"))?;
        let reports = Cell::new(0);
        let count = |_| reports.set(reports.get() + 1);
        let host = Host::new("JetKVM", identity, None, &count);
        host.report();
        assert_that!(reports.get(), eq(1));
        let certificate = host.certificate();
        let pairing = || Pairing::new(certificate.clone(), [7; 16]);
        let (first, second) = ([192, 168, 1, 20].into(), [192, 168, 1, 21].into());
        let waiting = || host.state.borrow().status().pairing;
        let mut context = Context::from_waker(Waker::noop());

        let mut one = Box::pin(host.wait_for_pin(first, pairing()));
        assert_that!(one.as_mut().poll(&mut context).is_pending(), eq(true));
        let asked = waiting().or_fail()?;
        assert_that!(asked.tv, eq(first));
        assert_that!(reports.get(), eq(2));
        {
            // Only one TV can ask at a time, and the one that is refused changes nothing.
            let mut two = Box::pin(host.wait_for_pin(second, pairing()));
            assert_that!(two.as_mut().poll(&mut context), eq(Poll::Ready(false)));
        }
        assert_that!(waiting(), some(eq(asked)));
        assert_that!(reports.get(), eq(2));

        // A PIN for a request that is over is not the next one's, also not from the same TV.
        let earlier = PinRequest { number: 0, ..asked };
        host.enter_pin(earlier, "1234");
        assert_that!(waiting(), some(eq(asked)));
        host.enter_pin(asked, "1234");
        assert_that!(waiting(), none());
        {
            // The next one asks before the first one's connection goes on.
            let mut two = Box::pin(host.wait_for_pin(second, pairing()));
            assert_that!(two.as_mut().poll(&mut context).is_pending(), eq(true));
            assert_that!(one.as_mut().poll(&mut context).is_ready(), eq(true));
            assert_that!(waiting().or_fail()?.tv, eq(second));
            // It gives up, which drops its wait.
        }
        assert_that!(waiting(), none());
        // Each change since the first request was reported once: entered, asked, given up.
        assert_that!(reports.get(), eq(5));
        Ok(())
    }
}
