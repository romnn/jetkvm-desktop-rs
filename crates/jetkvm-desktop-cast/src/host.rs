//! What the parts of the host share: the identity, the pairing and launch underway, and the
//! stream.

use std::net::IpAddr;

use parking_lot::Mutex;
use std::sync::Arc;
use tokio::net::UdpSocket;
use tokio::sync::{Notify, oneshot, watch};

use crate::identity::{Certificate, Identity, IdentityError};
use crate::pairing::{Pairing, PairingError};
use crate::{Codec, Event, Status};

/// A pairing underway, and the wait for the PIN that belongs to it.
struct Underway {
    tv: IpAddr,
    pairing: Pairing,
    entered: Option<oneshot::Sender<()>>,
}

/// What a paired TV launched, before its stream starts.
#[derive(Debug, Clone)]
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
    /// What the TV announced, once it has.
    pub(crate) format: Option<Format>,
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

/// A stream a TV plays.
#[derive(Debug)]
pub(crate) struct Stream {
    pub(crate) launch: Launch,
    pub(crate) format: Format,
}

impl Stream {
    /// Opens one of the stream's ports, or returns `None` when another program has it.
    pub(crate) async fn bind(&self, port: u16) -> Option<UdpSocket> {
        UdpSocket::bind((self.launch.local, port))
            .await
            .inspect_err(|err| tracing::warn!(%err, port, "a port for the TV is not available"))
            .ok()
    }
}

/// The state the servers and streams share.
pub(crate) struct Host {
    pub(crate) name: String,
    identity: Mutex<Identity>,
    underway: Mutex<Option<Underway>>,
    launch: Mutex<Option<Launch>>,
    stream: watch::Sender<Option<Arc<Stream>>>,
    /// The codec of the newest picture.
    codec: Mutex<Option<Codec>>,
    /// Tells the video that the TV needs a picture it can start at.
    pub(crate) refresh: Notify,
    events: Box<dyn Fn(Event) + Send + Sync>,
}

impl Host {
    pub(crate) fn new(
        name: String,
        identity: Identity,
        events: Box<dyn Fn(Event) + Send + Sync>,
    ) -> Self {
        Self {
            name,
            identity: Mutex::new(identity),
            underway: Mutex::new(None),
            launch: Mutex::new(None),
            stream: watch::channel(None).0,
            codec: Mutex::new(None),
            refresh: Notify::new(),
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
            streaming: self.stream.borrow().as_ref().map(|stream| stream.launch.tv),
        };
        (self.events)(Event::Status(status));
    }

    /// Starts pairing a TV, and waits until the user has entered the PIN it shows; returns
    /// whether they did, and `false` at once while another pairing waits.
    pub(crate) async fn wait_for_pin(&self, tv: IpAddr, pairing: Pairing) -> bool {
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
        // A TV that gives up closes its connection, which drops this future.
        let _waiting = PinWait(self);
        self.report_status();
        pin.await.is_ok()
    }

    /// Takes the PIN the user entered for the TV that waits for it.
    pub(crate) fn enter_pin(&self, pin: &str) {
        if let Some(underway) = self.underway.lock().as_mut()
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

    /// Forgets every paired TV, and ends the stream one may be playing.
    pub(crate) fn forget_tvs(&self) -> Result<(), IdentityError> {
        let forgotten = self.identity.lock().forget_all();
        *self.launch.lock() = None;
        self.end_stream();
        self.report_status();
        forgotten
    }

    pub(crate) fn launch(&self, launch: Launch) {
        *self.launch.lock() = Some(launch);
    }

    /// Runs `with` on the launch of the TV at `tv`.
    pub(crate) fn with_launch<R>(
        &self,
        tv: IpAddr,
        with: impl FnOnce(&mut Launch) -> R,
    ) -> Option<R> {
        self.launch
            .lock()
            .as_mut()
            .filter(|launch| launch.tv == tv)
            .map(with)
    }

    pub(crate) fn codec(&self) -> Option<Codec> {
        *self.codec.lock()
    }

    /// Notes the codec of the newest picture, and returns whether it is another one.
    pub(crate) fn set_codec(&self, codec: Codec) -> bool {
        self.codec.lock().replace(codec) != Some(codec)
    }

    /// Starts the stream the TV at `tv` launched, in place of any other; returns whether the
    /// TV had launched and announced one.
    pub(crate) fn start_stream(&self, tv: IpAddr) -> bool {
        let launch = self.launch.lock().take_if(|launch| launch.tv == tv);
        let Some(launch) = launch else {
            return false;
        };
        let Some(format) = launch.format else {
            return false;
        };
        tracing::info!(%tv, ?format, "a TV plays the stream");
        self.stream
            .send_replace(Some(Arc::new(Stream { launch, format })));
        self.report_status();
        true
    }

    /// Ends the stream, and returns whether there was one.
    pub(crate) fn end_stream(&self) -> bool {
        let ended = self
            .stream
            .send_if_modified(|stream| stream.take().is_some());
        if ended {
            tracing::info!("the TV's stream ended");
            self.report_status();
        }
        ended
    }

    pub(crate) fn stream(&self) -> watch::Receiver<Option<Arc<Stream>>> {
        self.stream.subscribe()
    }
}

/// Ends the wait for a PIN when it is dropped, whatever ended it.
struct PinWait<'a>(&'a Host);

impl Drop for PinWait<'_> {
    fn drop(&mut self) {
        // Without a PIN the pairing cannot go on.
        self.0
            .underway
            .lock()
            .take_if(|underway| underway.entered.is_some());
        self.0.report_status();
    }
}
