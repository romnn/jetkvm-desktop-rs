//! What the parts of the host share: the identity, the pairing and launch underway, and the
//! stream.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};

use crate::identity::{Certificate, Identity, IdentityError};
use crate::pairing::{Pairing, PairingError};
use crate::stream::{Order, Stream};
use crate::{Codec, Event, Status};

/// How long a TV may take to set up what it launched.
const SETUP: Duration = Duration::from_secs(30);

/// A pairing underway, and the wait for the PIN that belongs to it.
struct Underway {
    tv: IpAddr,
    pairing: Pairing,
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

/// The state the servers and the stream share.
pub(crate) struct Host {
    pub(crate) name: String,
    identity: Mutex<Identity>,
    underway: Mutex<Option<Underway>>,
    pending: Mutex<Option<Pending>>,
    /// The address of the TV that plays.
    playing: Mutex<Option<IpAddr>>,
    /// The codec of the newest picture.
    codec: Mutex<Option<Codec>>,
    /// What the task that plays the streams is told.
    orders: mpsc::UnboundedSender<Order>,
    events: Arc<dyn Fn(Event) + Send + Sync>,
}

impl Host {
    pub(crate) fn new(
        name: String,
        identity: Identity,
        orders: mpsc::UnboundedSender<Order>,
        events: Arc<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        Self {
            name,
            identity: Mutex::new(identity),
            underway: Mutex::new(None),
            pending: Mutex::new(None),
            playing: Mutex::new(None),
            codec: Mutex::new(None),
            orders,
            events,
        }
    }

    pub(crate) fn id(&self) -> String {
        self.identity.lock().id()
    }

    pub(crate) fn certificate(&self) -> Certificate {
        self.identity.lock().certificate().clone()
    }

    pub(crate) fn key_der(&self) -> Vec<u8> {
        self.identity.lock().key_der().to_vec()
    }

    pub(crate) fn is_paired(&self, certificate: &[u8]) -> bool {
        self.identity.lock().is_paired(certificate)
    }

    pub(crate) fn want_keyframe(&self) {
        (self.events)(Event::KeyframeWanted);
    }

    pub(crate) fn report_status(&self) {
        let status = Status {
            pairing: self
                .underway
                .lock()
                .as_ref()
                .filter(|underway| underway.entered.is_some())
                .map(|underway| underway.tv),
            paired: self.identity.lock().paired().len(),
            streaming: *self.playing.lock(),
        };
        (self.events)(Event::Status(status));
    }

    /// Starts pairing a TV, and waits until the user has entered the PIN it shows; returns
    /// whether they did, and `false` at once while another pairing waits.
    pub(crate) async fn wait_for_pin(&self, tv: IpAddr, pairing: Pairing) -> bool {
        // A TV that gives up closes its connection, which drops this future and with it the
        // receiver, declared last, and then the guard that cleans up.
        let _waiting = PinWait(self);
        let (entered, pin) = oneshot::channel();
        {
            let mut underway = self.underway.lock();
            let waits = |underway: &Underway| underway.entered.is_some();
            if underway.as_ref().is_some_and(waits) {
                return false;
            }
            *underway = Some(Underway {
                tv,
                pairing,
                entered: Some(entered),
            });
        }
        self.report_status();
        pin.await.is_ok()
    }

    /// Takes the PIN the user entered for the TV at `tv`, if that still waits for it.
    pub(crate) fn enter_pin(&self, tv: IpAddr, pin: &str) {
        if let Some(underway) = self.underway.lock().as_mut()
            && underway.tv == tv
            && let Some(entered) = underway.entered.take()
        {
            underway.pairing.enter_pin(pin);
            // A TV that gave up just now has no use for the PIN any more.
            if entered.send(()).is_err() {
                tracing::debug!("the TV gave up pairing");
            }
        }
    }

    /// Runs one step of the pairing the TV at `tv` has underway.
    pub(crate) fn pairing_step(
        &self,
        tv: IpAddr,
        step: impl FnOnce(&mut Pairing, &Identity) -> Result<Vec<u8>, PairingError>,
    ) -> Result<Vec<u8>, PairingError> {
        let mut underway = self.underway.lock();
        let underway = underway
            .as_mut()
            .filter(|underway| underway.tv == tv)
            .ok_or(PairingError::Unexpected)?;
        step(&mut underway.pairing, &self.identity.lock())
    }

    /// Ends the pairing of the TV at `tv`, which `secret` must prove, and remembers the TV.
    pub(crate) fn finish_pairing(&self, tv: IpAddr, secret: &[u8]) -> Result<(), PairingError> {
        let underway = self.underway.lock().take_if(|underway| underway.tv == tv);
        let pairing = underway.ok_or(PairingError::Unexpected)?.pairing;
        let certificate = pairing.finish(secret)?;
        if let Err(err) = self.identity.lock().pair(certificate) {
            tracing::warn!(%err, "the paired TV is forgotten when the app closes");
        }
        tracing::info!(%tv, "paired a TV");
        self.report_status();
        Ok(())
    }

    /// Forgets every paired TV, and ends what one may be pairing, launching or playing.
    ///
    /// When that cannot be saved, the TVs would be back the next time.
    pub(crate) fn forget_tvs(&self) -> Result<(), IdentityError> {
        *self.underway.lock() = None;
        self.stop(None);
        let forgotten = self.identity.lock().forget_all();
        self.report_status();
        forgotten
    }

    pub(crate) fn launch(&self, launch: Launch) {
        *self.pending.lock() = Some(Pending {
            launch,
            format: None,
            since: Instant::now(),
        });
    }

    /// Runs `with` on the launch the TV at `tv` still sets up.
    pub(crate) fn with_pending<R>(
        &self,
        tv: IpAddr,
        with: impl FnOnce(&mut Pending) -> R,
    ) -> Option<R> {
        self.pending
            .lock()
            .as_mut()
            .filter(|pending| pending.is_of(tv))
            .map(with)
    }

    pub(crate) fn codec(&self) -> Option<Codec> {
        *self.codec.lock()
    }

    /// Notes the codec of the newest picture, and returns whether it is another one.
    pub(crate) fn set_codec(&self, codec: Codec) -> bool {
        self.codec.lock().replace(codec) != Some(codec)
    }

    /// Plays the stream the TV at `tv` launched and set up, in place of any other; returns
    /// whether there is one and it is there for the TV.
    pub(crate) async fn play(&self, tv: IpAddr) -> bool {
        // Taken, as its key is good for one stream.
        let pending = self.pending.lock().take_if(|pending| pending.is_of(tv));
        let Some(Pending {
            launch,
            format: Some(format),
            ..
        }) = pending
        else {
            return false;
        };
        let (playing, played) = oneshot::channel();
        let stream = Stream { launch, format };
        self.order(Order::Play(Box::new(stream), playing));
        played.await.is_ok()
    }

    /// Ends what the TV at `tv`, or any, launched or plays.
    pub(crate) fn stop(&self, tv: Option<IpAddr>) {
        self.pending
            .lock()
            .take_if(|pending| tv.is_none_or(|tv| pending.launch.tv == tv));
        self.order(Order::Stop(tv));
    }

    pub(crate) fn order(&self, order: Order) {
        if self.orders.send(order).is_err() {
            tracing::error!("the task that plays the streams is gone");
        }
    }

    pub(crate) fn report_playing(&self, tv: Option<IpAddr>) {
        *self.playing.lock() = tv;
        self.report_status();
    }
}

/// Ends the wait for a PIN when it is dropped, whatever ended it.
struct PinWait<'a>(&'a Host);

impl Drop for PinWait<'_> {
    fn drop(&mut self) {
        // Without a PIN the pairing cannot go on; another TV's wait is none of its business.
        self.0.underway.lock().take_if(|underway| {
            let entered = underway.entered.as_ref();
            entered.is_some_and(oneshot::Sender::is_closed)
        });
        self.0.report_status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::future::Future as _;
    use std::task::{Context, Waker};

    /// The wait of a TV that is done, or gave up, never ends the next TV's, and a PIN goes only
    /// to the TV the user saw it for.
    #[test]
    fn a_pin_belongs_to_one_tv() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let identity = Identity::open(&directory.path().join("computer.pem"))?;
        let certificate = identity.certificate().clone();
        let (orders, _received) = mpsc::unbounded_channel();
        let host = Host::new("JetKVM".into(), identity, orders, Arc::new(drop));
        let pairing = || Pairing::new(certificate.clone(), [7; 16]);
        let (first, second) = ([192, 168, 1, 20].into(), [192, 168, 1, 21].into());
        let waiting = |host: &Host| {
            let underway = host.underway.lock();
            let underway = underway.as_ref().filter(|tv| tv.entered.is_some());
            underway.map(|underway| underway.tv)
        };
        let mut context = Context::from_waker(Waker::noop());

        let mut one = Box::pin(host.wait_for_pin(first, pairing()));
        assert_that!(one.as_mut().poll(&mut context).is_pending(), eq(true));
        assert_that!(waiting(&host), some(eq(first)));
        // Only one TV can ask at a time.
        let mut two = Box::pin(host.wait_for_pin(second, pairing()));
        let refused = two.as_mut().poll(&mut context);
        assert_that!(refused.map(|entered| !entered).is_ready(), eq(true));
        assert_that!(waiting(&host), some(eq(first)));

        host.enter_pin(second, "1234");
        assert_that!(waiting(&host), some(eq(first)));
        host.enter_pin(first, "1234");
        // The next one asks before the first one's connection goes on.
        let mut two = Box::pin(host.wait_for_pin(second, pairing()));
        assert_that!(two.as_mut().poll(&mut context).is_pending(), eq(true));
        assert_that!(one.as_mut().poll(&mut context).is_ready(), eq(true));
        assert_that!(waiting(&host), some(eq(second)));
        // It gives up.
        std::mem::drop(two);
        assert_that!(waiting(&host), none());
        Ok(())
    }
}
