//! What the thread knows of the TVs: the identity and the paired ones, and while it is switched
//! on the pairing, the launch and the stream underway.
//!
//! All of it lies behind one lock, and every change to it goes through [`Host::change`], which
//! reports the status whenever a change gave it another value.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::identity::{Certificate, Identity, IdentityError};
use crate::pairing::{Pairing, PairingError};
use crate::stream::Stream;
use crate::{Codec, Event, PinRequest, Status};

/// How long a TV may take to set up what it launched.
const SETUP: Duration = Duration::from_secs(30);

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
    /// The identity as the thread knows it, which goes before what its file says.
    identity: Identity,
    /// The codec of the newest picture.
    codec: Option<Codec>,
    /// How many TVs have asked for a PIN.
    requests: u64,
    pairing: Option<Asking>,
    launch: Option<Pending>,
    /// The address of the TV that plays.
    playing: Option<IpAddr>,
    /// The status as it was reported last.
    reported: Status,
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

/// The state the servers and the stream share.
pub(crate) struct Host {
    pub(crate) name: String,
    state: Mutex<State>,
    events: Arc<dyn Fn(Event) + Send + Sync>,
}

impl Host {
    pub(crate) fn new(
        name: String,
        identity: Identity,
        events: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        let state = State {
            identity,
            codec: None,
            requests: 0,
            pairing: None,
            launch: None,
            playing: None,
            reported: Status::default(),
        };
        Self {
            name,
            state: Mutex::new(state),
            events,
        }
    }

    /// Changes the state, and reports the status if that is another one now.
    fn change<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        let mut state = self.state.lock();
        let result = change(&mut state);
        let status = state.status();
        if status != state.reported {
            state.reported = status.clone();
            (self.events)(Event::On(status));
        }
        result
    }

    /// Begins a time of being switched on, with no TV doing anything yet, and reports it.
    pub(crate) fn switch_on(&self) {
        let mut state = self.state.lock();
        (state.pairing, state.launch) = (None, None);
        state.reported = state.status();
        (self.events)(Event::On(state.reported.clone()));
    }

    /// Writes the identity and the paired TVs to their file.
    pub(crate) fn save(&self) -> Result<(), IdentityError> {
        self.state.lock().identity.save()
    }

    pub(crate) fn id(&self) -> String {
        self.state.lock().identity.id()
    }

    pub(crate) fn certificate(&self) -> Certificate {
        self.state.lock().identity.certificate().clone()
    }

    pub(crate) fn key_der(&self) -> Vec<u8> {
        self.state.lock().identity.key_der().to_vec()
    }

    pub(crate) fn is_paired(&self, certificate: &[u8]) -> bool {
        self.state.lock().identity.is_paired(certificate)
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
            state.requests += 1;
            let request = PinRequest {
                tv,
                number: state.requests,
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
        let mut state = self.state.lock();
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
            if let Err(err) = state.identity.pair(certificate) {
                tracing::warn!(%err, "the paired TV is not saved yet");
            }
            tracing::info!(%tv, "paired a TV");
            Ok(())
        })
    }

    /// Forgets every paired TV, and ends what one may be pairing or launching.
    ///
    /// The TVs are forgotten for as long as the thread runs even when that cannot be saved.
    pub(crate) fn forget_tvs(&self) -> Result<(), IdentityError> {
        self.change(|state| {
            state.pairing = None;
            state.launch = None;
            state.identity.forget_all()
        })
    }

    pub(crate) fn launch(&self, launch: Launch) {
        self.state.lock().launch = Some(Pending {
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
        let mut state = self.state.lock();
        let codec = state.codec;
        let pending = state.launch.as_mut();
        let pending = pending.filter(|pending| pending.is_of(tv))?;
        Some(with(pending, codec))
    }

    /// Takes the stream the TV at `tv` launched and set up, as its key is good for one stream.
    pub(crate) fn take_set_up(&self, tv: IpAddr) -> Option<Stream> {
        let mut state = self.state.lock();
        let pending = state.launch.take_if(|pending| pending.is_of(tv))?;
        Some(Stream {
            format: pending.format?,
            launch: pending.launch,
        })
    }

    pub(crate) fn codec(&self) -> Option<Codec> {
        self.state.lock().codec
    }

    /// Notes the codec of the newest picture, and returns whether it is another one.
    pub(crate) fn set_codec(&self, codec: Codec) -> bool {
        self.state.lock().codec.replace(codec) != Some(codec)
    }

    /// Notes the TV that plays the stream, if one does.
    pub(crate) fn set_playing(&self, tv: Option<IpAddr>) {
        self.change(|state| state.playing = tv);
    }
}

/// Ends the wait for a PIN when it is dropped, whatever ended it.
struct PinWait<'a> {
    host: &'a Host,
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
    use std::future::Future as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Waker};

    /// A host, and how many statuses it has reported.
    fn host(directory: &std::path::Path) -> googletest::Result<(Host, Arc<AtomicUsize>)> {
        let identity = Identity::open(&directory.join("computer.pem"))?;
        let reports = Arc::new(AtomicUsize::new(0));
        let events = {
            let reports = Arc::clone(&reports);
            move |event| {
                if let Event::On(_) = event {
                    reports.fetch_add(1, Ordering::Relaxed);
                }
            }
        };
        let host = Host::new("JetKVM".into(), identity, Arc::new(events));
        Ok((host, reports))
    }

    /// The wait of a TV that is done, or gave up, never ends the next TV's, and a PIN goes only
    /// to the request the user saw it for.
    #[test]
    fn a_pin_belongs_to_one_request() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let (host, reports) = host(directory.path())?;
        let certificate = host.certificate();
        let pairing = || Pairing::new(certificate.clone(), [7; 16]);
        let (first, second) = ([192, 168, 1, 20].into(), [192, 168, 1, 21].into());
        let waiting = || host.state.lock().status().pairing;
        let mut context = Context::from_waker(Waker::noop());

        let mut one = Box::pin(host.wait_for_pin(first, pairing()));
        assert_that!(one.as_mut().poll(&mut context).is_pending(), eq(true));
        let asked = waiting().or_fail()?;
        assert_that!(asked.tv, eq(first));
        assert_that!(reports.load(Ordering::Relaxed), eq(1));
        {
            // Only one TV can ask at a time, and the one that is refused changes nothing.
            let mut two = Box::pin(host.wait_for_pin(second, pairing()));
            let refused = two.as_mut().poll(&mut context);
            assert_that!(refused.map(|entered| !entered).is_ready(), eq(true));
        }
        assert_that!(waiting(), some(eq(asked)));
        assert_that!(reports.load(Ordering::Relaxed), eq(1));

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
        assert_that!(reports.load(Ordering::Relaxed), eq(4));
        Ok(())
    }

    /// Forgetting the TVs holds even when it cannot be saved: the thread's own knowledge goes
    /// before the file, which is written again the next time it is switched on.
    #[test]
    fn forgotten_tvs_stay_forgotten() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let (host, _) = host(directory.path())?;
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        let certificate = tv.certificate().clone();
        host.state.lock().identity.pair(certificate.clone())?;
        assert_that!(host.is_paired(certificate.der()), eq(true));

        // A directory in the file's place cannot be replaced by a file.
        let path = directory.path().join("computer.pem");
        let kept = directory.path().join("kept.pem");
        std::fs::rename(&path, &kept)?;
        std::fs::create_dir(&path)?;
        std::fs::write(path.join("in the way"), "")?;
        assert_that!(host.forget_tvs(), err(anything()));
        assert_that!(host.is_paired(certificate.der()), eq(false));
        assert_that!(host.save(), err(anything()));

        // The old file is back, as after a failed write, and gives way the next time.
        std::fs::remove_dir_all(&path)?;
        std::fs::rename(&kept, &path)?;
        assert_that!(Identity::open(&path)?.paired(), len(eq(1)));
        host.save()?;
        assert_that!(Identity::open(&path)?.paired(), is_empty());
        Ok(())
    }
}
