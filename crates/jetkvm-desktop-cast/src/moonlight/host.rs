//! What the thread knows of Moonlight's TVs while it is switched on: the identity and the paired
//! ones, and the pairing and the launch underway.
//!
//! A new one begins each time the TVs are to be served, so nothing of them is left when that
//! ends.

use std::cell::RefCell;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::Codec;
use crate::moonlight::identity::{Certificate, Identity};
use crate::moonlight::pairing::{Pairing, PairingError};
use crate::moonlight::stream::Stream;
use crate::report::Report;

/// How long a TV may take to set up what it launched.
const SETUP: Duration = Duration::from_secs(30);

/// A pairing underway, whose PIN the user has entered.
struct Underway {
    tv: IpAddr,
    pairing: Pairing,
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
    pairing: Option<Underway>,
    launch: Option<Pending>,
}

/// The state the servers and the stream share, which all run in one task.
pub(crate) struct Host<'a> {
    pub(crate) name: &'a str,
    pub(crate) report: &'a Report<'a>,
    /// The codec of the newest picture.
    codec: watch::Receiver<Option<Codec>>,
    state: RefCell<State>,
}

impl<'a> Host<'a> {
    pub(crate) fn new(
        name: &'a str,
        identity: Identity,
        codec: watch::Receiver<Option<Codec>>,
        report: &'a Report<'a>,
    ) -> Self {
        report.change(|status| status.paired = identity.paired().len());
        let state = State {
            identity,
            pairing: None,
            launch: None,
        };
        Self {
            name,
            report,
            codec,
            state: RefCell::new(state),
        }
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

    /// Starts `pairing` the TV at `tv` once the user has entered the PIN it shows; returns
    /// whether they did, and `false` at once while another TV waits for its own.
    pub(crate) async fn start_pairing(&self, tv: IpAddr, mut pairing: Pairing) -> bool {
        // A TV that gives up closes its connection, which drops this future.
        let Some(pin) = self.report.ask_pin().await else {
            return false;
        };
        pairing.enter_pin(&pin);
        self.state.borrow_mut().pairing = Some(Underway { tv, pairing });
        true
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
        let underway = pairing.as_mut();
        let underway = underway
            .filter(|underway| underway.tv == tv)
            .ok_or(PairingError::Unexpected)?;
        step(&mut underway.pairing, identity)
    }

    /// Ends the pairing of the TV at `tv`, which `secret` must prove, and remembers the TV.
    pub(crate) fn finish_pairing(&self, tv: IpAddr, secret: &[u8]) -> Result<(), PairingError> {
        let mut state = self.state.borrow_mut();
        let underway = state.pairing.take_if(|underway| underway.tv == tv);
        let pairing = underway.ok_or(PairingError::Unexpected)?.pairing;
        let certificate = pairing.finish(secret)?;
        let saved = state.identity.pair(certificate);
        saved
            .inspect_err(|err| tracing::error!(?err, "a TV cannot be paired"))
            .map_err(|_| PairingError::Unsaved)?;
        tracing::info!(%tv, "paired a TV");
        let paired = state.identity.paired().len();
        self.report.change(|status| status.paired = paired);
        Ok(())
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
        let codec = self.codec();
        let mut state = self.state.borrow_mut();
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
        *self.codec.borrow()
    }
}
