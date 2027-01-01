//! One WebRTC session with a device, which is one connection attempt.
//!
//! [`Session::connect`] opens the signaling WebSocket, exchanges the offer and answer, and
//! spawns one task that owns the UDP socket, the str0m peer connection, the data channels,
//! the HID queue and the pending calls.
//! Video and audio leave the task encoded, each through a bounded queue of its own, and the user's
//! voice enters it through another.
//! Everything of the session ends with that task: a reconnect is a new [`Session`].

mod calls;
pub mod channel;
mod cipher;
mod computer;
mod dtls;
mod input;
mod intake;
mod statistics;
mod way;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt as _, SinkExt as _, StreamExt as _};
use jetkvm_desktop_pairing::viewer::Occupied;
use jetkvm_desktop_pairing::{MessageError, Name, PublicKey};
use semver::Version;
use serde_json::Value;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelData, ChannelId, Reliability};
use str0m::format::{Codec, FormatParams};
use str0m::media::{
    Direction, Frequency, KeyframeRequestKind, MediaData, MediaKind, MediaTime, Mid, Pt,
};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::header::COOKIE;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};

use crate::address::{DeviceAddress, Endpoint};
use crate::audio::{AudioCodec, EncodedAudio};
use crate::auth::{self, Login, LoginError};
use crate::discovery::{Kind, NotFound, locate};
use crate::guest::VideoRate;
use crate::hid::{ClientMessage, DeviceMessage, KeyUsage};
use crate::http;
pub use crate::http::ResolveError;
use crate::microphone::{Carried, Voice, VoiceCodec, VoiceEncoder, VoicePacket, VoiceTime};
use crate::numbers::Load;
use crate::pointer;
use crate::rpc::{Incoming, RpcError};
use crate::signaling::{self, DeviceSignal};
use crate::state::DeviceState;

use self::calls::{Calls, Reply};
pub(crate) use self::channel::InboxShare;
use self::channel::{
    CHANNEL_WINDOW_BYTES, CONTROL_RESERVE_BYTES, INBOX_BYTES, OUTBOX_BYTES, Outgoing,
    SCTP_BUFFER_BYTES, SESSION_INBOX_BYTES,
};
pub use self::channel::{
    ChannelClosed, ChannelEnd, ChannelMessage, ChannelReceiver, ChannelSender, DataChannel,
    Delivery,
};
pub use self::cipher::Cipher;
use self::computer::Known;
pub use self::computer::{
    Acquaintance, Destination, Expected, PairError, PairOptions, PairedAt, pair,
};
pub use self::input::Paste;
use self::input::{HidQueue, KEEP_ALIVE_INTERVAL};
use self::intake::Arrivals;
pub use self::intake::{Intake, LATENCY_LOG};
use self::statistics::Collector;
pub use self::statistics::{ReceiverReport, Statistics, VideoStatistics};

type WebSocket = tokio_tungstenite::WebSocketStream<TcpStream>;

/// How long each step of setting a session up may take: finding the device, resolving its address,
/// opening signaling, each signaling exchange, ICE and DTLS, opening the HID channel and its
/// handshake.
///
/// [`Session::connect`] states this value in its documentation.
const SETUP_STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// How much later each address of a device is tried than the one before, as RFC 8305 recommends.
const HEAD_START: Duration = Duration::from_millis(250);

/// How long a decoder waits for the keyframe it asked for before it asks again.
///
/// Firmware 0.5.12 answers a request by dropping every picture until its next keyframe, and the
/// OS Services encoder holds a keyframe back for up to 700 ms after the last one, so a second
/// request while the first is answered only restarts that wait.
/// Two seconds cover the holdoff and a 4K keyframe's transfer over a slow link.
pub const KEYFRAME_RETRY: Duration = Duration::from_secs(2);

/// The close code the device's signaling socket ends with when it no longer accepts the
/// login: it expired, or another login replaced it.
const LOGIN_EXPIRED: u16 = 4003;

/// The close code of OS Services for a viewer that it does not know, or no longer.
const NOT_KNOWN: u16 = 4401;

/// The close code of OS Services for a viewer that wants to pair without a valid code.
const NO_CODE: u16 = 4403;

/// The close code with which OS Services turns a viewer away for the offer of another one.
const TAKEN_OVER: u16 = 4409;

/// The H.264 that a computer is offered, as `profile-level-id` spells it: High, which OS Services
/// sends, of level 5.2, which has room for 4K at 60 frames a second.
const H264_HIGH_5_2: u32 = 0x64_0034;

/// How long a JSON-RPC call may wait for an answer from the device.
pub(crate) const RPC_TIMEOUT: Duration = Duration::from_secs(15);

/// The calls waiting for an answer and the channels open at once, at most.
///
/// The app makes a handful at a time, so more means the device has stopped answering.
const MAX_REQUESTS: usize = 32;

/// The largest data channel message str0m sends when the answer advertises no limit,
/// which the device's does not.
pub(crate) const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// How long OS Services may be silent before the session ends.
///
/// It always has something to say, as it reports on its video four times a second even when there is
/// none.
const SILENCE_LIMIT: Duration = Duration::from_secs(2);

/// How long the last look for a word of a silent computer takes, which is enough for one that is there.
const LAST_LOOK: Duration = Duration::from_millis(10);

/// How long a graceful close waits for the releasing HID reports to flush through SCTP.
const CLOSE_DRAIN_TIMEOUT: Duration = Duration::from_millis(50);

/// How long closing waits for the signaling WebSocket's close frame to flush.
const WS_CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

/// The receive buffer the media socket asks for, so the system keeps a keyframe's burst of
/// datagrams, around 1 MB, while the session task is busy; the system may grant less.
const MEDIA_RECEIVE_BUFFER_BYTES: usize = 2 << 20;

/// Ceiling for sleeping on str0m's next timeout, guarding against far-future sentinels.
const MAX_POLL_WAIT: Duration = Duration::from_secs(60);

/// Largest UDP datagram accepted from the peer without truncation.
const UDP_BUFFER_BYTES: usize = 65_536;

/// How often a session that collects [`Statistics`] reports them.
const STATISTICS_INTERVAL: Duration = Duration::from_secs(1);

/// How many later audio packets str0m waits for before it gives a missing one up.
///
/// str0m's default of 15 packets, and up to a second, would hold 20 ms packets back for up
/// to 300 ms; the playback buffer conceals a packet lost this way instead.
const AUDIO_REORDER_PACKETS: usize = 2;

/// How long str0m waits for a missing audio packet at most.
const AUDIO_REORDER_TIMEOUT: Duration = Duration::from_millis(10);

/// The payload type the offer gives G.722, its static one (RFC 3551).
const G722_PAYLOAD_TYPE: u8 = 9;

/// The payload type the offer gives PCMU, its static one (RFC 3551).
const PCMU_PAYLOAD_TYPE: u8 = 0;

/// The payload type the offer gives Opus, the one str0m gives it.
const OPUS_PAYLOAD_TYPE: u8 = 111;

/// The payload type the offer gives RED, which repeats in each Opus packet the one before
/// (RFC 2198), the one str0m gives it.
const OPUS_RED_PAYLOAD_TYPE: u8 = 63;

/// Every payload type the offer gives audio.
const AUDIO_PAYLOAD_TYPES: [u8; 4] = [
    G722_PAYLOAD_TYPE,
    PCMU_PAYLOAD_TYPE,
    OPUS_PAYLOAD_TYPE,
    OPUS_RED_PAYLOAD_TYPE,
];

/// How often the session reports the audio packets dropped at the full queue, at most.
const AUDIO_DROP_REPORT_INTERVAL: Duration = Duration::from_secs(10);

/// The video codecs the client's decoder can take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoCodecs {
    /// Whether H.265 can be decoded; the device prefers it whenever it is offered.
    pub h265: bool,
    /// Whether H.264 can be decoded.
    pub h264: bool,
}

/// What the viewer offers on the session's single audio line.
#[derive(Debug, Clone)]
pub enum Audio {
    /// Receive sound for the player and any TV.
    Sound(SyncSender<EncodedAudio>),
    /// Send only the user's voice.
    Microphone,
    /// Receive sound and offer the microphone.
    Both(SyncSender<EncodedAudio>),
}

/// What [`Session::connect`] needs to reach a device.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    /// Where the device is, and what it has to be.
    pub destination: Destination,
    /// What makes this viewer and a computer known to each other.
    pub acquaintance: Acquaintance,
    /// The codecs to offer.
    pub codecs: VideoCodecs,
    /// Whether to take video from a computer that OS Services itself serves, which captures its
    /// screen for that; without it, the offer to one has no video at all.
    ///
    /// The offer to a JetKVM always has it.
    pub video_from_computer: bool,
    /// The weakest encryption to take.
    pub cipher: Cipher,
    /// The login for a device with a password, from [`login`](crate::auth::login).
    pub login: Option<Login>,
    /// Whether the session collects [`Statistics`], which
    /// [`Session::statistics`] publishes about once a second.
    pub statistics: bool,
    /// What takes the session's media too, beside its decoder and player.
    pub tap: Option<Arc<dyn Tap>>,
}

/// A second taker of a session's media, such as a TV.
///
/// The session calls it on the task that reads the network, after it queued the media for the
/// decoder or the player, so it must return at once.
/// What those two queues drop still arrives here.
pub trait Tap: std::fmt::Debug + Send + Sync {
    /// Takes an access unit; `contiguous` tells whether it follows on the last one, without a
    /// loss on the network or a new session in between.
    fn video(&self, unit: &EncodedFrame, contiguous: bool);

    /// Takes an audio packet, which is contiguous in the same sense.
    fn audio(&self, packet: &EncodedAudio);
}

/// A video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    /// H.264 (AVC).
    H264,
    /// H.265 (HEVC).
    H265,
}

/// One encoded access unit, ready for a decoder.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    /// The codec of the payload the device sent.
    pub codec: VideoCodec,
    /// The access unit in Annex-B format: NAL units behind start codes.
    pub data: Arc<[u8]>,
    /// Whether the access unit is a random-access point a decoder can start at.
    pub keyframe: bool,
    /// Whether access units were lost before this one, on the network or because the
    /// decoder's queue was full, so pictures it depends on may be missing.
    pub after_loss: bool,
    /// When the session read its first packet.
    pub received: Instant,
    /// When str0m handed it over complete and the session queued it for the decoder.
    pub handed_over: Instant,
    /// How much longer it took through the network than [`Statistics::free_way`], by an estimate of a
    /// session that collects these.
    pub delay: Option<Duration>,
    /// When its last packet left OS Services on a direct connection, in microseconds on the clock there.
    pub left_at: Option<u64>,
    /// How the rest of its packets arrived, while the [`LATENCY_LOG`] is on.
    pub intake: Option<Intake>,
}

impl EncodedFrame {
    /// Ends the frame's line of the latency log when the decoder's full queue turned it
    /// away.
    fn log_dropped(&self) {
        let Some(Intake {
            rtp_time,
            last_read,
            packets,
            contiguous,
        }) = self.intake
        else {
            return;
        };
        let after =
            |time: Instant| time.saturating_duration_since(self.received).as_secs_f64() * 1000.0;
        tracing::debug!(
            target: LATENCY_LOG,
            rtp_time,
            keyframe = self.keyframe,
            contiguous,
            packets,
            bytes = self.data.len(),
            last_read_ms = format_args!("{:.1}", after(last_read)),
            handed_over_ms = format_args!("{:.1}", after(self.handed_over)),
            fate = "dropped",
            "access unit"
        );
    }
}

/// A step of a session's life, each of which happens at most once.
///
/// What the device reports meanwhile is state, whose newest value
/// [`Session::device_state`] holds.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// The peer connection is up; video and channels follow.
    Connected,
    /// The HID handshake completed, so input reaches the target from now on.
    InputReady,
    /// The session ended; nothing more follows.
    Closed(CloseReason),
}

/// Why a session ended, in words for the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CloseReason {
    /// The client closed it.
    #[error("this side closed the connection")]
    Closed,
    /// Another client connected to the device, which serves one session at a time.
    #[error("{} took over", .by.as_ref().map_or("another viewer", Name::as_str))]
    TakenOver {
        /// Its name, which only a computer says.
        by: Option<Name>,
    },
    /// The computer does not know this viewer, or no longer.
    #[error("the computer does not know this viewer")]
    NotKnown,
    /// The computer has no code that is valid, which only pairing needs.
    #[error("the computer shows no code now")]
    NoCode,
    /// The device ended it for this reason, or the network path failed; a new session may succeed.
    #[error("{0}")]
    Disconnected(String),
    /// The client could not go on with it for this reason; a new session may succeed.
    #[error("{0}")]
    Failed(String),
    /// The device ended the login, for the time that passed or for another one.
    /// It says which of the two to the next connection with that login.
    #[error("the JetKVM ended the login")]
    SessionExpired,
}

impl CloseReason {
    /// The connection broke, and the device gave no reason.
    ///
    /// The `cause` goes to the log alone, as it means nothing to the user.
    fn lost(cause: impl std::fmt::Display) -> Self {
        tracing::info!(%cause, "the connection broke");
        Self::Disconnected("the connection was lost".into())
    }

    /// The device closed signaling with this `frame`.
    fn of_signaling(frame: Option<&CloseFrame>) -> Self {
        if let Some(CloseFrame { code, reason }) = frame {
            match u16::from(*code) {
                LOGIN_EXPIRED => return Self::SessionExpired,
                TAKEN_OVER => return Self::TakenOver { by: None },
                NOT_KNOWN => return Self::NotKnown,
                NO_CODE => return Self::NoCode,
                _ => {}
            }
            // OS Services ends with this code and a sentence for the user, but passes on an error of str0m.
            let reason = one_line(reason);
            let is_sentence = !reason.is_empty() && !reason.starts_with("DTLS error");
            if *code == CloseCode::Error && is_sentence {
                return Self::Disconnected(reason);
            }
        }
        Self::lost(format_args!("signaling closed: {frame:?}"))
    }
}

/// Returns the words of `text` on one line, without any control characters.
fn one_line(text: &str) -> String {
    let words = text.split(|character: char| character.is_whitespace() || character.is_control());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

/// A session that could not be established.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// The address names no port, and no device answers there.
    #[error(transparent)]
    NotFound(#[from] NotFound),
    /// There is no address to connect to.
    #[error("nobody knows where it is now, and the list of computers finds it once it answers")]
    NoAddress,
    /// The device's name leads nowhere.
    #[error(transparent)]
    Resolve(#[from] ResolveError),
    /// The device requires a password, as there is no login to it or that one has timed out.
    ///
    /// Where another login has replaced it, [`ConnectError::Ended`] says so.
    #[error("the JetKVM requires a password")]
    PasswordRequired {
        /// The device that asked, for which [`login`](crate::auth::login) is.
        device: Endpoint,
    },
    /// Nothing answers at the device's address.
    #[error("failed to connect")]
    Connect(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The device refused a login, and did not say why.
    #[error("the JetKVM refused the login and did not say why")]
    Login(#[from] LoginError),
    /// What answers there did not open the signaling WebSocket.
    #[error("the connection was refused")]
    Signaling(#[from] tungstenite::Error),
    /// A signaling message was malformed.
    #[error("malformed signaling message")]
    Signal(#[from] signaling::SignalError),
    /// OS Services has another major version than this viewer, and so another direct protocol.
    #[error(
        "OS Services on the computer is version {service} and this viewer is {viewer}. \
         Update {outdated}"
    )]
    OtherProtocol {
        /// The version of OS Services.
        service: Version,
        /// The version of this viewer.
        viewer: Version,
        /// The one of the two with the lower version, and what follows its update, in words.
        outdated: &'static str,
    },
    /// OS Services there names no version that can be read.
    #[error("OS Services there names no version that this viewer can read")]
    NoVersion,
    /// Something else answers where a computer that runs OS Services has to be.
    #[error("no OS Services answers there")]
    NoComputer,
    /// A computer answers where a JetKVM has to be.
    #[error(
        "a computer with OS Services answers there, not a JetKVM; \
         in the settings, its address belongs under `direct`"
    )]
    NoJetKvm,
    /// This viewer does not know the computer that answers.
    #[error("this viewer does not know the computer")]
    NotPaired,
    /// This viewer has no key pair for the computer to know it by.
    #[error("this viewer has no key")]
    NoKey,
    /// What answers does not have the key of the computer that this viewer knows.
    #[error("somebody else may answer in its place, or OS Services was installed anew there")]
    AnotherKey,
    /// This other viewer is connected to the computer, and nothing changes for them.
    ///
    /// [`Acquaintance::take_over`] takes it.
    #[error("{} is connected", .0.name())]
    Occupied(Occupied),
    /// The computer has a password, and the viewer named none in [`Acquaintance::password`].
    #[error("the computer asks for a password")]
    ComputerPasswordRequired,
    /// The computer has another password than [`Acquaintance::password`], which is gone by then.
    #[error("the password of the computer did not work")]
    WrongComputerPassword,
    /// The computer does not look at the password before this `wait` is over, as this viewer has sent too many
    /// wrong ones.
    #[error("this viewer tried the password too often, and can try again in {} s", .wait.as_secs())]
    PasswordTooEarly {
        /// How long it is from now on.
        wait: Duration,
    },
    /// OS Services 1.0.0 cannot be asked for a free place only, so it is left alone.
    #[error("OS Services 1.0.0 cannot be asked for a free place only")]
    CannotAskIfFree,
    /// A message of the computer does not follow the protocol, or it did not sign its answer.
    #[error("the computer did not answer as OS Services does")]
    Pairing(#[from] MessageError),
    /// A step of the setup did not finish in time.
    #[error("the connection setup stalled for {SETUP_STEP_TIMEOUT:?}")]
    Timeout,
    /// Signaling ended before the answer.
    #[error(transparent)]
    Ended(CloseReason),
    /// The local UDP socket could not be set up.
    #[error("failed to set up the udp socket")]
    Socket(#[source] std::io::Error),
    /// The peer connection rejected the negotiation.
    #[error("webrtc negotiation failed")]
    Rtc(#[from] str0m::RtcError),
    /// The device's answer is not valid SDP.
    #[error("the answer is not valid sdp")]
    Sdp(#[from] str0m::error::SdpError),
    /// The local ICE candidate could not be created.
    #[error("invalid local ice candidate")]
    Ice(#[from] str0m::error::IceError),
}

/// A request that did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The device answered with an error.
    #[error("the call was rejected")]
    Rpc(#[from] RpcError),
    /// The session ended before the answer.
    #[error("the session ended before the answer arrived")]
    SessionClosed,
    /// The device did not answer in time; a request not yet sent by then never is.
    #[error("no answer arrived within {RPC_TIMEOUT:?}")]
    Timeout,
    /// The session's calls and channels are all in use, because the device is not keeping up;
    /// the request was not sent.
    #[error("{MAX_REQUESTS} calls and channels are already waiting for an answer")]
    Busy,
    /// The request does not fit one data channel message.
    #[error("the request of {bytes} bytes exceeds the {MAX_MESSAGE_BYTES} bytes of one message")]
    TooLarge {
        /// The size of the encoded request.
        bytes: usize,
    },
    /// The device's result does not have the expected shape.
    #[error("the answer was not understood")]
    Answer(#[source] serde_json::Error),
}

/// What the session's handles ask of its task, in order.
///
/// The queue needs no bound of its own, as whatever enters it was admitted elsewhere: calls and
/// channels by a permit of the [`MAX_REQUESTS`], which a channel keeps until its close was
/// taken, and a channel's messages by its [`OUTBOX_BYTES`].
/// The session itself is closed only a few times, as it ends.
enum Command {
    Call {
        method: String,
        params: Value,
        reply: Reply,
        permit: OwnedSemaphorePermit,
    },
    OpenChannel {
        label: String,
        reply: oneshot::Sender<DataChannel>,
        permit: OwnedSemaphorePermit,
    },
    ChannelSend {
        id: ChannelId,
        message: Outgoing,
    },
    CloseChannel {
        id: ChannelId,
        #[expect(
            dead_code,
            reason = "held, never read: the closed channel makes room for another request"
        )]
        permit: Option<OwnedSemaphorePermit>,
    },
    Close(CloseReason),
    Voice(Carried),
}

/// A handle to a running session.
///
/// Cloning the handle does not clone the session; every clone talks to the same task.
#[derive(Debug, Clone)]
pub struct Session {
    computer: Option<ConnectedComputer>,
    is_this_computer: bool,
    pub(crate) local_ip: IpAddr,
    passed_over: Vec<DeviceAddress>,
    commands: mpsc::UnboundedSender<Command>,
    /// Asks for a keyframe, once however often it is asked before the task sends the request.
    keyframe: Arc<Notify>,
    /// The codec the device takes the user's voice in, if it takes any.
    voice_codec: Option<VoiceCodec>,
    /// The calls and channels that may still be started, of [`MAX_REQUESTS`].
    requests: Arc<Semaphore>,
    hid: Arc<HidQueue>,
    /// The newest statistics, while the session collects them.
    statistics: watch::Receiver<Option<Statistics>>,
    device_state: watch::Sender<DeviceState>,
    pointer: watch::Sender<pointer::Look>,
    load: watch::Sender<Option<Load>>,
}

/// The computer of a direct session.
#[derive(Debug, Clone)]
struct ConnectedComputer {
    key: PublicKey,
    /// The version of OS Services there.
    version: Version,
}

/// Two handles are equal when they are of the same session.
impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        self.commands.same_channel(&other.commands)
    }
}

impl std::fmt::Debug for Command {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call { method, .. } => write!(formatter, "Call({method})"),
            Self::OpenChannel { label, .. } => write!(formatter, "OpenChannel({label})"),
            Self::ChannelSend { id, .. } => write!(formatter, "ChannelSend({id:?})"),
            Self::CloseChannel { id, .. } => write!(formatter, "CloseChannel({id:?})"),
            Self::Close(reason) => write!(formatter, "Close({reason:?})"),
            Self::Voice(_) => write!(formatter, "Voice"),
        }
    }
}

/// The deadline of the setup.
///
/// A JetKVM has the whole time for each step, and a computer once for all of them up to its answer.
#[derive(Clone, Copy)]
struct Setup {
    deadline: Instant,
}

impl Setup {
    fn since(start: Instant) -> Self {
        Self {
            deadline: start + SETUP_STEP_TIMEOUT,
        }
    }

    /// Gives the next step the whole time.
    fn advance(&mut self) {
        *self = Self::since(Instant::now());
    }

    /// Runs one step of the setup within the deadline, which stays as it is.
    async fn step<T>(
        &self,
        step: impl Future<Output = Result<T, ConnectError>>,
    ) -> Result<T, ConnectError> {
        tokio::time::timeout_at(self.deadline.into(), step)
            .await
            .map_err(|_| ConnectError::Timeout)?
    }
}

impl Session {
    /// Connects to a device and starts the session's task on the current tokio runtime.
    ///
    /// Each step of the setup, from finding the device to the HID handshake, must finish within 10 seconds of
    /// the previous one, and a computer has to answer the offer within 10 seconds of the connection.
    /// The steps after the answer run in the session's task, which ends with
    /// [`CloseReason::Disconnected`] when one stalls.
    ///
    /// Encoded video goes to `video` without ever blocking: when the queue is full, the
    /// session drops the frame and marks the next one it delivers as following a loss.
    ///
    /// The offer includes only the directions in `audio`, or no audio line at all for `None`.
    /// When the player's queue is full, the session drops the newest packet without blocking.
    ///
    /// What the attempt learns and uses up stays in the `options`, also after a failure: where any known
    /// computer would do, they expect the one that it was about from then on, they say where that has proved
    /// its key, and the consent to replace somebody is gone, as is a password that did not work.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectError`] when the device is unreachable, needs a password, or does not complete the
    /// offer and answer exchange in time.
    pub async fn connect(
        options: &mut SessionOptions,
        video: SyncSender<EncodedFrame>,
        audio: Option<Audio>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SessionEvent>), ConnectError> {
        let consent = options.acquaintance.take_over.take();
        let (joined, expected, proved_at, passed_over) = {
            let mut candidates = Candidates::new(&options.destination, options.login.as_ref());
            let joined = candidates.join(options, consent, audio.as_ref()).await;
            (
                joined,
                candidates.expected,
                candidates.proved_at,
                candidates.passed_over,
            )
        };
        options.destination.expected = expected;
        options.acquaintance.proved_at = proved_at;
        if matches!(joined, Err(ConnectError::WrongComputerPassword)) {
            options.acquaintance.password = None;
        }
        let Joined {
            socket,
            setup,
            kind,
            computer,
            is_this_computer,
            rtc,
            udp,
            local_address,
            video_mid,
            audio,
            channels,
        } = joined?;

        let voice_codec = audio.microphone.and_then(|mid| voice_codec(&rtc, mid));
        let (commands, command_receiver) = mpsc::unbounded_channel();
        let (events, event_receiver) = mpsc::unbounded_channel();
        let keyframe = Arc::new(Notify::new());
        let hid = Arc::new(HidQueue::new(kind));
        let (published, statistics_cell) = watch::channel(None);
        let device_state = watch::Sender::new(DeviceState::default());
        let pointer = watch::Sender::default();
        let peer = Peer {
            commands: commands.downgrade(),
            keyframe: Arc::clone(&keyframe),
            opened: HashMap::new(),
            inbox: Arc::new(Semaphore::new(SESSION_INBOX_BYTES)),
            rtc,
            phase: Phase::Establishing(setup),
            kind,
            cipher: options.cipher,
            is_securing: false,
            local_address,
            video_mid,
            channels,
            open_channels: HashSet::new(),
            hid: Arc::clone(&hid),
            latency_log: tracing::enabled!(target: LATENCY_LOG, tracing::Level::DEBUG),
            arrivals: Arrivals::default(),
            calls: Calls::default(),
            video,
            lost: false,
            audio,
            voice: None,
            voice_time: VoiceTime::new(),
            voice_encoder: None,
            statistics: options.statistics.then(|| Collector::new(published)),
            device_state: device_state.clone(),
            pointer: pointer.clone(),
            events,
            tap: options.tap.clone(),
            // Without video, as for a shell alone, OS Services has nothing to report on.
            silence_limit: (kind == Kind::Computer && options.video_from_computer)
                .then_some(SILENCE_LIMIT),
            heard: Instant::now(),
            tapped: false,
        };
        tokio::spawn(peer.run(socket, udp, command_receiver));
        Ok((
            Self {
                local_ip: local_address.ip(),
                computer,
                is_this_computer,
                passed_over,
                commands,
                keyframe,
                voice_codec,
                requests: Arc::new(Semaphore::new(MAX_REQUESTS)),
                hid,
                statistics: statistics_cell,
                device_state,
                pointer,
                load: watch::Sender::default(),
            },
            event_receiver,
        ))
    }

    /// Returns what the session is with.
    #[must_use]
    pub fn kind(&self) -> Kind {
        if self.computer.is_some() {
            Kind::Computer
        } else {
            Kind::JetKvm
        }
    }

    /// Whether the session is with the computer that it runs on.
    #[must_use]
    pub fn is_this_computer(&self) -> bool {
        self.is_this_computer
    }

    /// Returns the key that a computer proved to have.
    #[must_use]
    pub fn computer(&self) -> Option<PublicKey> {
        self.computer.as_ref().map(|computer| computer.key)
    }

    /// Returns the version of OS Services that the session is with, directly or through a JetKVM.
    ///
    /// Through a JetKVM it is `None` until OS Services is connected there, and it can change in a session.
    #[must_use]
    pub fn os_services_version(&self) -> Option<String> {
        if let Some(computer) = &self.computer {
            return Some(computer.version.to_string());
        }
        let state = self.device_state.borrow();
        let services = state.video.os_services.as_ref()?;
        let sender = services.sender.as_ref().filter(|_| services.connected)?;
        (!sender.version.is_empty()).then(|| sender.version.clone())
    }

    /// Returns the addresses of the [`Destination`] where something else answered before this device did.
    #[must_use]
    pub fn passed_over(&self) -> &[DeviceAddress] {
        &self.passed_over
    }

    /// Sends a HID report to the target.
    ///
    /// Reports sent before [`SessionEvent::InputReady`] are dropped, as the device would
    /// ignore them.
    /// A session whose device stops taking input ends with
    /// [`CloseReason::Disconnected`] rather than queue reports without bound.
    pub fn send_hid(&self, message: ClientMessage) {
        self.hid.admit(message);
    }

    /// Queues the press of the paste key, which waits for [`Paste::go`] with all that follows it.
    ///
    /// The target must acknowledge the text first because input travels on a separate channel.
    #[must_use]
    pub fn paste(&self, key: KeyUsage) -> Paste {
        self.hid.paste(key)
    }

    /// Says that every key release up to `seen` was sent, and returns when to say so again, if a key
    /// is held.
    ///
    /// The target lets go of the keys after a fifth of a second without this: a caller that stands
    /// still does not hear of a release, and the target would begin to repeat the key.
    #[must_use]
    pub fn confirm_keys(&self, seen: Instant) -> Option<Instant> {
        self.hid.confirm_keys(seen)
    }

    /// Returns the codec the device agreed to take the user's voice in, `None` when it takes none.
    #[must_use]
    pub fn voice_codec(&self) -> Option<VoiceCodec> {
        self.voice_codec
    }

    /// Opens a way for the user's voice to the device, and ends the one before; `None` when the
    /// device takes none.
    ///
    /// It has ended already when the session has.
    #[must_use]
    pub fn open_voice(&self) -> Option<Voice> {
        let voice = Voice::new(self.voice_codec?);
        self.send(Command::Voice(Carried(voice.clone())));
        Some(voice)
    }

    /// Calls a JSON-RPC method on the device.
    ///
    /// # Errors
    ///
    /// Returns [`CallError::Rpc`] when the device rejects the call,
    /// [`CallError::Timeout`] when the device does not answer in time,
    /// [`CallError::Busy`] when too many calls and channels wait for it already,
    /// [`CallError::TooLarge`] when the request does not fit one message, and
    /// [`CallError::SessionClosed`] when the session ends first.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CallError> {
        let permit = self.admit()?;
        let (reply, answer) = oneshot::channel();
        self.send(Command::Call {
            method: method.into(),
            params,
            reply,
            permit,
        });
        answer.await.map_err(|_| CallError::SessionClosed)?
    }

    /// Opens a reliable, ordered data channel with `label` on the running session.
    ///
    /// The device decides by the label what the channel is for, such as
    /// `guest-terminal`.
    ///
    /// # Errors
    ///
    /// Returns [`CallError::SessionClosed`] when the session has ended, and
    /// [`CallError::Busy`] when too many calls and channels wait for the device already.
    pub async fn open_channel(&self, label: &str) -> Result<DataChannel, CallError> {
        let permit = self.admit()?;
        let (reply, channel) = oneshot::channel();
        self.send(Command::OpenChannel {
            label: label.into(),
            reply,
            permit,
        });
        channel.await.map_err(|_| CallError::SessionClosed)
    }

    /// Admits a call until it is answered or expires, whether or not its caller still waits, or
    /// a channel until its handle is dropped.
    fn admit(&self) -> Result<OwnedSemaphorePermit, CallError> {
        Arc::clone(&self.requests)
            .try_acquire_owned()
            .map_err(|_| CallError::Busy)
    }

    /// Returns the cell of the session's newest statistics, which changes about once a second
    /// while [`SessionOptions::statistics`] is set and never does otherwise.
    #[must_use]
    pub fn statistics(&self) -> watch::Receiver<Option<Statistics>> {
        self.statistics.clone()
    }

    /// Returns the cell of what the device last reported, which marks only changes, and starts
    /// with what it reported before as one.
    ///
    /// The device cannot be made to wait, so a reader that falls behind finds the newest state
    /// rather than every one in between.
    #[must_use]
    pub fn device_state(&self) -> watch::Receiver<DeviceState> {
        let mut state = self.device_state.subscribe();
        state.mark_changed();
        state
    }

    /// Returns the cell of what the target's pointer looks like, once
    /// [`pointer::draw`](crate::pointer::draw) has asked for that; it starts with a change, like
    /// [`Session::device_state`].
    #[must_use]
    pub fn pointer(&self) -> watch::Receiver<pointer::Look> {
        let mut pointer = self.pointer.subscribe();
        pointer.mark_changed();
        pointer
    }

    pub(crate) fn record_load(&self, load: Load) {
        self.load.send_replace(Some(load));
    }

    /// Returns the last reading from [`numbers::follow`](crate::numbers::follow).
    #[must_use]
    pub fn load(&self) -> watch::Receiver<Option<Load>> {
        self.load.subscribe()
    }

    /// Takes the rate of the target's video as the session starts, unless the device reported a
    /// newer one first.
    pub(crate) fn set_first_video_rate(&self, rate: VideoRate) {
        self.device_state.send_if_modified(|state| {
            let unknown = state.video_rate.is_none();
            state.video_rate.get_or_insert(rate);
            unknown
        });
    }

    /// Asks the device for a keyframe at once.
    ///
    /// The device answers by dropping every picture until its next keyframe, so a caller asks
    /// again only once [`KEYFRAME_RETRY`] has passed without one.
    pub fn request_keyframe(&self) {
        self.keyframe.notify_one();
    }

    /// Ends the session, first releasing every key and button the target holds.
    ///
    /// [`Session::closed`] completes once the session has ended.
    pub fn close(&self) {
        self.send(Command::Close(CloseReason::Closed));
    }

    /// Ends the session like [`Session::close`], for a `reason` that a new session may not have.
    pub fn fail(&self, reason: &str) {
        self.send(Command::Close(CloseReason::Failed(reason.into())));
    }

    /// Completes once the session's task has ended, after a graceful close has sent its
    /// releasing reports and closed the peer connection.
    pub async fn closed(&self) {
        self.commands.closed().await;
    }

    fn send(&self, command: Command) {
        // A closed session has already reported why; commands to it have no effect.
        if self.commands.send(command).is_err() {
            tracing::debug!("command to a closed session ignored");
        }
    }

    #[cfg(test)]
    pub(crate) fn closed_for_test() -> Self {
        let (commands, _) = mpsc::unbounded_channel();
        let (_, statistics) = watch::channel(None);
        Self {
            local_ip: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            computer: None,
            is_this_computer: false,
            passed_over: Vec::new(),
            commands,
            keyframe: Arc::default(),
            voice_codec: None,
            requests: Arc::new(Semaphore::new(MAX_REQUESTS)),
            hid: Arc::new(HidQueue::new(Kind::JetKvm)),
            statistics,
            device_state: watch::Sender::default(),
            pointer: watch::Sender::default(),
            load: watch::Sender::default(),
        }
    }
}

struct Channels {
    rpc: ChannelId,
    hid: ChannelId,
}

/// Only the directions the viewer offered can carry packets, whatever the device answers.
#[derive(Default)]
struct AudioTracks {
    sound: Option<AudioStream>,
    microphone: Option<Mid>,
}

struct AudioStream {
    mid: Mid,
    packets: SyncSender<EncodedAudio>,
    /// Whether packets were dropped at the full queue since the last one it took.
    lost: bool,
    /// The packets dropped at the full queue so far, and how many of them were reported.
    dropped: u64,
    reported: u64,
    /// When the drops were last reported.
    reported_at: Instant,
    /// Whether the tap has taken a packet of this session.
    tapped: bool,
}

/// What the offer asks for, and what the answer completes.
struct Offer {
    video_mid: Option<Mid>,
    audio: AudioTracks,
    channels: Channels,
    sdp: SdpOffer,
    pending: SdpPendingOffer,
}

/// Waits for a packet of the user's voice, for ever while there is no way for one.
async fn packet_arrived(voice: Option<Voice>) {
    match voice {
        Some(voice) => voice.arrived().await,
        None => std::future::pending().await,
    }
}

/// Returns the codec for the user's voice, if the answer took one of ours and listens on the audio
/// line.
fn voice_codec(rtc: &Rtc, mid: Mid) -> Option<VoiceCodec> {
    let line = rtc.media(mid)?;
    let listens = line.direction().is_sending() && !line.disabled();
    let codecs = [VoiceCodec::Opus, VoiceCodec::G722].into_iter();
    codecs
        .filter(|_| listens)
        .find(|&codec| line.remote_pts().contains(&voice_payload_type(codec)))
}

fn voice_payload_type(codec: VoiceCodec) -> Pt {
    Pt::from(match codec {
        VoiceCodec::G722 => G722_PAYLOAD_TYPE,
        VoiceCodec::Opus => OPUS_PAYLOAD_TYPE,
    })
}

/// Adds the media lines and the control channels to `rtc`, the video line only when it
/// `takes_video` and the audio line only with `audio`, and creates the offer.
fn create_offer(rtc: &mut Rtc, takes_video: bool, audio: Option<Audio>) -> Option<Offer> {
    let mut change = rtc.sdp_api();
    let video_mid = takes_video
        .then(|| change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None));
    let mut tracks = AudioTracks::default();
    if let Some(audio) = audio {
        let (direction, packets) = match audio {
            Audio::Sound(packets) => (Direction::RecvOnly, Some(packets)),
            Audio::Microphone => (Direction::SendOnly, None),
            Audio::Both(packets) => (Direction::SendRecv, Some(packets)),
        };
        let mid = change.add_media(MediaKind::Audio, direction, None, None, None);
        tracks.microphone = direction.is_sending().then_some(mid);
        tracks.sound = packets.map(|packets| AudioStream {
            mid,
            packets,
            lost: false,
            dropped: 0,
            reported: 0,
            reported_at: Instant::now(),
            tapped: false,
        });
    }
    let channels = Channels {
        rpc: change.add_channel("rpc".into()),
        hid: change.add_channel_with_config(ChannelConfig {
            label: "hidrpc".into(),
            ordered: true,
            reliability: Reliability::Reliable,
            ..ChannelConfig::default()
        }),
    };
    let (sdp, pending) = change.apply()?;
    Some(Offer {
        video_mid,
        audio: tracks,
        channels,
        sdp,
        pending,
    })
}

/// How far the session is set up.
enum Phase {
    /// Steps remain before input is ready, the current one bounded by its deadline.
    Establishing(Setup),
    /// The HID handshake completed: input is admitted.
    Ready,
}

struct Peer {
    /// A sender for the handles of opened channels; weak, so the session still ends when
    /// every [`Session`] handle is gone.
    commands: mpsc::WeakUnboundedSender<Command>,
    /// Shared with the session's handles.
    keyframe: Arc<Notify>,
    /// The channels opened with [`Session::open_channel`].
    opened: HashMap<ChannelId, OpenedChannel>,
    /// The received bytes the readers of all of them hold, bounded by
    /// [`SESSION_INBOX_BYTES`].
    inbox: Arc<Semaphore>,
    rtc: Rtc,
    phase: Phase,
    kind: Kind,
    cipher: Cipher,
    /// Whether the device was reached and the DTLS handshake with it is underway.
    is_securing: bool,
    local_address: SocketAddr,
    video_mid: Option<Mid>,
    channels: Channels,
    open_channels: HashSet<ChannelId>,
    /// The HID reports the session's handles admitted, shared with them.
    hid: Arc<HidQueue>,
    /// Whether the [`LATENCY_LOG`] is on, for which the session times every access unit.
    latency_log: bool,
    /// When the packets of access units str0m has not handed over yet arrived, while the
    /// latency log is on.
    arrivals: Arrivals,
    calls: Calls,
    video: SyncSender<EncodedFrame>,
    /// Whether frames were lost since the last one the decoder took.
    lost: bool,
    audio: AudioTracks,
    voice: Option<Carried>,
    voice_time: VoiceTime,
    /// In step with the decoder that the device has now, missing before the first packet for it.
    voice_encoder: Option<VoiceEncoder>,
    /// What the session collects for its [`Statistics`], while it does.
    statistics: Option<Collector>,
    /// What the device last reported.
    device_state: watch::Sender<DeviceState>,
    pointer: watch::Sender<pointer::Look>,
    events: mpsc::UnboundedSender<SessionEvent>,
    tap: Option<Arc<dyn Tap>>,
    /// Whether the tap has taken an access unit of this session.
    tapped: bool,
    /// How long nothing may arrive before the device counts as gone; without a limit, that takes about
    /// half a minute.
    silence_limit: Option<Duration>,
    /// When something last arrived from the device.
    heard: Instant,
}

struct OpenedChannel {
    incoming: mpsc::UnboundedSender<Delivery>,
    /// The received bytes the handle's reader holds, bounded by [`INBOX_BYTES`].
    inbox: Arc<Semaphore>,
    outbox: VecDeque<Outgoing>,
    budget: Arc<Semaphore>,
    open: bool,
}

impl OpenedChannel {
    /// Tells the handle the channel is gone, behind the messages it already holds, and
    /// wakes any sender waiting for budget.
    fn end(&self, end: ChannelEnd) {
        self.budget.close();
        // A handle that is gone needs no notice.
        if self
            .incoming
            .send(Delivery::state(ChannelMessage::Closed(end)))
            .is_err()
        {
            tracing::debug!("channel closed after its handle");
        }
    }
}

impl Peer {
    /// Runs the session to its end; returning drops `commands`, which completes
    /// [`Session::closed`].
    async fn run(
        mut self,
        mut socket: WebSocket,
        udp: UdpSocket,
        mut commands: mpsc::UnboundedReceiver<Command>,
    ) {
        let audio = self
            .audio
            .microphone
            .or_else(|| self.audio.sound.as_ref().map(|sound| sound.mid));
        if let Some(media) = audio.and_then(|mid| self.rtc.media(mid)) {
            tracing::info!(
                payload_types = ?media.remote_pts(),
                disabled = media.disabled(),
                "audio line negotiated"
            );
        }
        let mut buffer = vec![0; UDP_BUFFER_BYTES];
        let reason = self
            .drive(&mut socket, &udp, &mut commands, &mut buffer)
            .await;
        let reason = self.with_advice(reason);
        // Nothing the session has not sent yet goes out on its way out, such as a queued
        // power action that the flushes releasing held keys would otherwise write.
        self.calls.fail_unsent();
        // The device may close these channels itself while the held keys are released.
        for (_, opened) in self.opened.drain() {
            opened.end(ChannelEnd::SessionEnded(reason.clone()));
        }
        self.hid.close();
        self.voice = None;
        // A session this side or another client ended can still release what it holds.
        if matches!(
            reason,
            CloseReason::Closed | CloseReason::Failed(_) | CloseReason::TakenOver { .. }
        ) {
            self.graceful_close(&udp, &mut buffer).await;
        }
        tracing::info!(?reason, "session closed");
        // Fail outstanding calls and notify listeners before closing the WebSocket, so a
        // stalled TCP teardown cannot hang callers or reconnection.
        drop(std::mem::take(&mut self.calls));
        self.emit(SessionEvent::Closed(reason));
        // The decoder and the player wait for more media until its senders go.
        // ast-grep-ignore: no-explicit-drop
        drop(self);
        match tokio::time::timeout(WS_CLOSE_TIMEOUT, socket.close(None)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::debug!(%err, "closing signaling failed"),
            Err(_) => tracing::debug!("closing signaling timed out"),
        }
    }

    /// Runs the session until it ends, following str0m's rule that every mutation of the
    /// peer connection is followed by draining its output.
    async fn drive(
        &mut self,
        socket: &mut WebSocket,
        udp: &UdpSocket,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        buffer: &mut [u8],
    ) -> CloseReason {
        let mut keep_alive = tokio::time::interval(KEEP_ALIVE_INTERVAL);
        keep_alive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let hid = Arc::clone(&self.hid);
        let keyframe = Arc::clone(&self.keyframe);
        loop {
            let deadline = match self.drain(udp) {
                Ok(deadline) => deadline,
                Err(reason) => return reason,
            };
            let sleep_deadline = deadline.min(Instant::now() + MAX_POLL_WAIT);
            // A waiting pointer move goes out with the drain after its interval ends.
            let sleep_deadline = self
                .hid
                .held_until()
                .map_or(sleep_deadline, |due| sleep_deadline.min(due));
            let (setup_deadline, silence_deadline) = match &self.phase {
                Phase::Establishing(setup) => (Some(setup.deadline), None),
                Phase::Ready => (None, self.silence_limit.map(|limit| self.heard + limit)),
            };
            // One timer for every deadline.
            let wake = [setup_deadline, silence_deadline, self.calls.next_deadline()]
                .into_iter()
                .flatten()
                .fold(sleep_deadline, Instant::min);
            let keys_held = self.hid.keys_held();
            let voice = self.voice.as_ref().map(|Carried(voice)| voice.clone());
            let result = tokio::select! {
                received = udp.recv_from(buffer) => match received {
                    Ok((length, source)) => {
                        self.handle_udp(buffer, length, source);
                        Ok(())
                    }
                    Err(err) => Err(CloseReason::lost(err)),
                },
                () = tokio::time::sleep_until(wake.into()) => {
                    let now = Instant::now();
                    if setup_deadline.is_some_and(|deadline| deadline <= now) {
                        Err(CloseReason::Disconnected(format!(
                            "the connection setup stalled for {SETUP_STEP_TIMEOUT:?}"
                        )))
                    } else if silence_deadline.is_some_and(|deadline| deadline <= now) {
                        // After a time in which this task did not run, what arrived meanwhile
                        // still waits in the socket, or is about to come from a computer that
                        // stood still as well.
                        match tokio::time::timeout(LAST_LOOK, udp.recv_from(buffer)).await {
                            Ok(Ok((length, source))) => {
                                self.handle_udp(buffer, length, source);
                                Ok(())
                            }
                            _ => Err(CloseReason::Disconnected(
                                "nothing arrives from it any more".into(),
                            )),
                        }
                    } else if sleep_deadline <= now {
                        self.rtc
                            .handle_input(Input::Timeout(now))
                            .map_err(CloseReason::lost)
                    } else {
                        // A call's deadline, which the drain that follows answers.
                        Ok(())
                    }
                }
                message = socket.next() => self.on_signaling(message),
                command = commands.recv() => match command {
                    Some(command) => self.on_command(command),
                    // Every handle is gone.
                    None => Err(CloseReason::Closed),
                },
                () = packet_arrived(voice) => {
                    self.send_voice();
                    Ok(())
                }
                // The request goes to the device with the loop's next drain.
                () = keyframe.notified() => {
                    self.send_keyframe_request();
                    Ok(())
                }
                // Admitted reports go out with the next flush, which follows this.
                () = hid.admitted() => hid
                    .check()
                    .map_err(|backlog| CloseReason::Disconnected(backlog.to_string())),
                _ = keep_alive.tick(), if keys_held => {
                    self.hid.keep_alive(Instant::now());
                    Ok(())
                }
            };
            if let Err(reason) = result {
                return reason;
            }
        }
    }

    fn handle_udp(&mut self, buffer: &[u8], length: usize, source: SocketAddr) {
        let Some(contents) = buffer.get(..length) else {
            return;
        };
        let now = Instant::now();
        if self.latency_log
            && let Some(rtp_time) = intake::video_rtp_timestamp(contents)
        {
            self.arrivals.record(rtp_time, now);
        }
        let Ok(contents) = contents.try_into() else {
            return;
        };
        let input = Input::Receive(
            now,
            Receive {
                proto: Protocol::Udp,
                source,
                destination: self.local_address,
                contents,
            },
        );
        match self.rtc.handle_input(input) {
            Ok(()) => self.heard = now,
            Err(err) => tracing::warn!(%err, "dropped a datagram"),
        }
    }

    /// Releases every key and button the target holds, waits briefly for SCTP to send the
    /// releases, and closes the peer connection.
    async fn graceful_close(&mut self, udp: &UdpSocket, buffer: &mut [u8]) {
        if self.open_channels.contains(&self.channels.hid) {
            self.hid.release_all();
            let deadline = Instant::now() + CLOSE_DRAIN_TIMEOUT;
            while let Ok(poll_deadline) = self.drain(udp) {
                let hid_buffered = self
                    .rtc
                    .channel(self.channels.hid)
                    .map_or(0, |mut channel| channel.buffered_amount());
                if (self.hid.is_empty() && hid_buffered == 0) || Instant::now() >= deadline {
                    break;
                }
                tokio::select! {
                    received = udp.recv_from(buffer) => {
                        let Ok((length, source)) = received else { break };
                        self.handle_udp(buffer, length, source);
                    }
                    () = tokio::time::sleep_until(poll_deadline.min(deadline).into()) => {
                        if self.rtc.handle_input(Input::Timeout(Instant::now())).is_err() {
                            break;
                        }
                    }
                }
            }
        }
        if let Err(err) = self.rtc.close() {
            tracing::debug!(%err, "closing the peer connection failed");
        } else if let Err(reason) = self.drain(udp) {
            tracing::debug!(?reason, "close drain ended");
        }
    }

    fn drain(&mut self, udp: &UdpSocket) -> Result<Instant, CloseReason> {
        loop {
            if !self.rtc.is_alive() {
                return Err(CloseReason::lost("the peer connection closed"));
            }
            match self.rtc.poll_output() {
                // Queued channel messages go out once nothing else is pending.
                // Writing one changes the peer, whose output is then drained again.
                Ok(Output::Timeout(deadline)) => {
                    if !self.flush()? {
                        // str0m has emitted every event of the moment, its reports included.
                        if let Some(statistics) = &mut self.statistics {
                            statistics.publish();
                        }
                        return Ok(deadline);
                    }
                }
                Ok(Output::Transmit(transmit)) => {
                    if let Err(err) = udp.try_send_to(&transmit.contents, transmit.destination) {
                        tracing::debug!(%err, "dropped an outgoing datagram");
                        // Only macOS asks the user before an app reaches the local network.
                        if cfg!(target_os = "macos")
                            && let Some(statistics) = &mut self.statistics
                        {
                            statistics.on_send_failed(transmit.destination, &err);
                        }
                    }
                }
                Ok(Output::Event(event)) => self.on_event(event)?,
                Err(err) => return Err(CloseReason::lost(err)),
            }
        }
    }

    fn on_event(&mut self, event: Event) -> Result<(), CloseReason> {
        match event {
            Event::IceConnectionStateChange(
                IceConnectionState::Connected | IceConnectionState::Completed,
            ) => {
                self.is_securing = !self.rtc.is_connected();
            }
            Event::Connected => {
                self.is_securing = false;
                self.advance_setup();
                self.emit(SessionEvent::Connected);
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                return Err(CloseReason::lost("ice disconnected"));
            }
            Event::MediaData(media) if Some(media.mid) == self.video_mid => self.on_video(media),
            Event::MediaData(media) => self.on_audio(media),
            Event::ChannelOpen(id, label) => {
                tracing::debug!(%label, "data channel open");
                self.open_channels.insert(id);
                if let Some(opened) = self.opened.get_mut(&id) {
                    opened.open = true;
                    if opened
                        .incoming
                        .send(Delivery::state(ChannelMessage::Open))
                        .is_err()
                    {
                        tracing::debug!(%label, "channel opened after its handle was dropped");
                    }
                }
                if id == self.channels.hid {
                    self.advance_setup();
                    self.hid.push_front(ClientMessage::Handshake);
                }
            }
            Event::ChannelData(data) => self.on_channel_data(data)?,
            Event::PeerStats(peer) => {
                if let Some(statistics) = &mut self.statistics {
                    statistics.on_peer(&peer);
                }
            }
            Event::MediaIngressStats(media) if Some(media.mid) == self.video_mid => {
                if let Some(statistics) = &mut self.statistics {
                    statistics.on_video(&media);
                }
            }
            Event::ChannelClose(id) => {
                self.open_channels.remove(&id);
                if let Some(opened) = self.opened.remove(&id) {
                    opened.end(ChannelEnd::Closed);
                } else if id == self.channels.rpc || id == self.channels.hid {
                    return Err(CloseReason::lost("a control channel closed"));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Adds to the `reason` what AES-256 needs, if the encryption was being set up then.
    ///
    /// Nobody can tell whether that is why: OS Services 1.0.0 ends with an error of its DTLS library, and a
    /// network can break off in the same moment.
    fn with_advice(&self, reason: CloseReason) -> CloseReason {
        match reason {
            CloseReason::Disconnected(reason)
                if self.is_securing
                    && self.kind == Kind::Computer
                    && self.cipher == Cipher::Aes256Gcm =>
            {
                CloseReason::Disconnected(format!(
                    "{reason}. The encryption was being set up, and {} needs OS Services newer than \
                     1.0.0 there",
                    self.cipher
                ))
            }
            reason => reason,
        }
    }

    /// Gives the next setup step a fresh deadline, if setup is still underway.
    fn advance_setup(&mut self) {
        if let Phase::Establishing(setup) = &mut self.phase {
            setup.advance();
        }
    }

    fn on_video(&mut self, media: MediaData) {
        let codec = match media.params.spec().codec {
            Codec::H265 => VideoCodec::H265,
            Codec::H264 => VideoCodec::H264,
            other => {
                tracing::warn!(?other, "ignored video in an unexpected codec");
                return;
            }
        };
        self.lost |= !media.contiguous;
        // str0m's network time is when the session read the unit's first packet.
        let received = media.network_time;
        let handed_over = Instant::now();
        let intake = self.latency_log.then(|| {
            // The low 32 bits of str0m's extended media time are the packets' RTP timestamp.
            // spellcheck:ignore-next-line
            let rtp_time = u32::try_from(media.time.numer() & u64::from(u32::MAX)).unwrap_or(0);
            let arrival = self.arrivals.take(rtp_time);
            Intake {
                rtp_time,
                last_read: arrival.map_or(received, |arrival| arrival.last),
                packets: arrival.map_or(0, |arrival| arrival.packets),
                contiguous: media.contiguous,
            }
        });
        let left_at = way::left_at(&media.ext_vals);
        let delay = self
            .statistics
            .as_mut()
            .map(|statistics| statistics.on_picture(received, handed_over, left_at));
        let frame = EncodedFrame {
            codec,
            keyframe: media.is_keyframe(),
            data: media.data,
            after_loss: self.lost,
            received,
            handed_over,
            delay,
            left_at,
            intake,
        };
        let for_tap = self.tap.is_some().then(|| frame.clone());
        match self.video.try_send(frame) {
            Ok(()) => self.lost = false,
            Err(TrySendError::Full(frame)) => {
                tracing::debug!("decoder behind; dropped a frame");
                frame.log_dropped();
                self.lost = true;
                if let Some(statistics) = &mut self.statistics {
                    statistics.dropped += 1;
                }
            }
            // A decoder that went away takes no more video, which the session does not
            // need to act on: its owner is closing it.
            Err(TrySendError::Disconnected(_)) => {}
        }
        if let (Some(tap), Some(frame)) = (&self.tap, for_tap) {
            tap.video(&frame, media.contiguous && self.tapped);
            self.tapped = true;
        }
    }

    fn on_audio(&mut self, media: MediaData) {
        let Some(audio) = self
            .audio
            .sound
            .as_mut()
            .filter(|audio| audio.mid == media.mid)
        else {
            return;
        };
        // The position counts the codec's samples, which for G.722 are 16 kHz while its RTP
        // clock runs at 8 kHz.
        let (codec, rate) = match media.params.spec().codec {
            Codec::G722 => (AudioCodec::G722, Frequency::SIXTEEN_KHZ),
            Codec::PCMU => (AudioCodec::Pcmu, Frequency::EIGHT_KHZ),
            Codec::Opus => (AudioCodec::Opus, Frequency::FORTY_EIGHT_KHZ),
            other => {
                tracing::warn!(?other, "ignored audio in an unexpected codec");
                return;
            }
        };
        // spellcheck:ignore-next-line
        let position = media.time.rebase(rate).numer();
        let packet = EncodedAudio {
            codec,
            data: media.data,
            position,
            // A packet dropped here leaves a gap the player must not take for silence.
            contiguous: media.contiguous && !audio.lost,
            received: media.network_time,
        };
        // What the player's queue dropped is not missing here.
        let for_tap = self.tap.is_some().then(|| EncodedAudio {
            contiguous: media.contiguous && audio.tapped,
            ..packet.clone()
        });
        // A stalled player catches up from the packets it already has, which keep its
        // decoder's input contiguous; dropping those instead would not play the newest
        // sooner, as the player discards what came too late anyway.
        // A player that went away takes no more audio, which needs no action: its owner is
        // closing it.
        match audio.packets.try_send(packet) {
            Ok(()) => audio.lost = false,
            Err(TrySendError::Full(_)) => {
                audio.lost = true;
                audio.dropped += 1;
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
        if let (Some(tap), Some(packet)) = (&self.tap, for_tap) {
            tap.audio(&packet);
            audio.tapped = true;
        }
        // Drops are counted and reported now and then, so a stalled player cannot flood
        // the log from the network thread.
        let now = Instant::now();
        if audio.dropped > audio.reported
            && now.duration_since(audio.reported_at) >= AUDIO_DROP_REPORT_INTERVAL
        {
            tracing::debug!(
                dropped = audio.dropped - audio.reported,
                "audio player behind; dropped packets"
            );
            audio.reported = audio.dropped;
            audio.reported_at = now;
        }
    }

    /// Hands the next packet of the user's voice to str0m, which sends it with the loop's next drain.
    ///
    /// Once one cannot be sent, the voice has ended.
    fn send_voice(&mut self) {
        let Some(Carried(voice)) = &self.voice else {
            return;
        };
        let voice = voice.clone();
        let mut sent = Ok(());
        voice.hand_over(|packet| sent = self.write_voice(voice.codec(), &packet));
        if let Err(reason) = sent {
            tracing::warn!(%reason, "the voice cannot be sent any more");
            self.voice = None;
        }
    }

    fn write_voice(&mut self, codec: VoiceCodec, packet: &VoicePacket) -> Result<(), String> {
        let encoder = match self.voice_encoder.take() {
            Some(encoder) => encoder,
            None => VoiceEncoder::new(codec)?,
        };
        let data = self.voice_encoder.insert(encoder).encode(&packet.samples)?;
        let rate = match codec {
            VoiceCodec::G722 => Frequency::SIXTEEN_KHZ,
            VoiceCodec::Opus => Frequency::FORTY_EIGHT_KHZ,
        };
        let time = MediaTime::new(self.voice_time.place(packet.recorded, codec), rate);
        let writer = self.audio.microphone.and_then(|mid| self.rtc.writer(mid));
        writer
            .ok_or("the session has no line for it")?
            .write(voice_payload_type(codec), Instant::now(), time, data)
            .map_err(|err| err.to_string())
    }

    /// Asks the device for a keyframe with PLI.
    ///
    /// A request str0m refuses, before the video has a source or from a peer that never
    /// negotiated PLI, is dropped; the decoder asks again after [`KEYFRAME_RETRY`].
    fn send_keyframe_request(&mut self) {
        let written = self
            .video_mid
            .and_then(|mid| self.rtc.writer(mid))
            .map(|mut writer| writer.request_keyframe(None, KeyframeRequestKind::Pli));
        match written {
            Some(Ok(())) => tracing::debug!("keyframe requested"),
            Some(Err(err)) => tracing::debug!(%err, "keyframe request failed"),
            None => tracing::debug!("keyframe request before the video has a source"),
        }
    }

    fn on_channel_data(&mut self, data: ChannelData) -> Result<(), CloseReason> {
        if let Some(opened) = self.opened.get(&data.id) {
            let message = if data.binary {
                ChannelMessage::Binary(data.data)
            } else {
                ChannelMessage::Text(String::from_utf8_lossy(&data.data).into_owned())
            };
            // Charged on what the reader holds, which lossy text can make longer than the
            // datagram.
            if let Some(delivery) = Delivery::charge(message, &opened.inbox, &self.inbox) {
                if opened.incoming.send(delivery).is_err() {
                    tracing::debug!("message for a dropped channel handle");
                }
            } else if let Some(opened) = self.opened.remove(&data.id) {
                // The device cannot be made to wait, so a reader that fell this far behind
                // loses the channel, after what it already holds.
                tracing::warn!("closed a data channel whose reader fell behind");
                opened.end(ChannelEnd::Overflowed);
                self.rtc.direct_api().close_data_channel(data.id);
            }
        } else if data.id == self.channels.rpc {
            let Ok(text) = std::str::from_utf8(&data.data) else {
                tracing::warn!("rpc message is not utf-8");
                return Ok(());
            };
            match Incoming::decode(text) {
                Ok(Incoming::Response { id, outcome }) => self.calls.answer(id, outcome),
                Ok(Incoming::Event { method, params }) => {
                    // The device serves one session and has handed this one's to another.
                    if method == "otherSessionConnected" {
                        let by = params.get("by").and_then(Value::as_str);
                        let by = by.and_then(|by| Name::new(by).ok());
                        return Err(CloseReason::TakenOver { by });
                    }
                    self.on_notification(&method, params);
                }
                Err(err) => tracing::warn!(%err, "ignored rpc message"),
            }
        } else if data.id == self.channels.hid {
            match DeviceMessage::decode(&data.data) {
                Ok(DeviceMessage::Handshake { version }) => {
                    tracing::debug!(version, "hid handshake complete");
                    if matches!(self.phase, Phase::Establishing(_)) {
                        self.phase = Phase::Ready;
                        self.hid.open();
                        self.emit(SessionEvent::InputReady);
                    }
                }
                Ok(DeviceMessage::KeysDown { keys, .. }) => {
                    self.hid.set_reported(keys);
                }
                // The window does not show the target's LEDs, and the client starts no macros.
                Ok(DeviceMessage::KeyboardLeds(_) | DeviceMessage::MacroState { .. }) => {}
                Err(err) => tracing::warn!(%err, "ignored hid message"),
            }
        }
        Ok(())
    }

    /// Publishes the device's state if the notification `method` changes it.
    fn on_notification(&self, method: &str, params: Value) {
        if method == "guestPointer" {
            let look = pointer::Look::parse(params)
                .inspect_err(|err| tracing::warn!(%err, "unexpected look of the pointer"));
            self.pointer.send_replace(look.unwrap_or_default());
            return;
        }
        if method == "guestMicrophoneEnded" {
            if let Some(Carried(voice)) = &self.voice {
                let reason = params.get("reason").and_then(Value::as_str);
                voice.lose(reason.unwrap_or("the computer ended it").into());
            }
            return;
        }
        let mut applied = Ok(false);
        self.device_state.send_if_modified(|state| {
            applied = state.apply(method, params);
            matches!(applied, Ok(true))
        });
        if let Err(err) = applied {
            tracing::warn!(%err, %method, "unexpected notification");
        }
    }

    /// Processes a signaling frame.
    ///
    /// tungstenite answers a Ping with a Pong it sends on the next read.
    fn on_signaling(
        &mut self,
        message: Option<Result<Message, tungstenite::Error>>,
    ) -> Result<(), CloseReason> {
        let message = match message {
            None => return Err(CloseReason::of_signaling(None)),
            Some(Err(err)) => return Err(CloseReason::lost(err)),
            Some(Ok(message)) => message,
        };
        match message {
            // A computer never names more candidates.
            Message::Text(text) if self.kind == Kind::JetKvm => match DeviceSignal::decode(&text) {
                Ok(DeviceSignal::Candidate(candidate)) => {
                    add_remote_candidate(&mut self.rtc, &candidate.candidate);
                }
                Ok(_) => {}
                Err(err) => tracing::warn!(%err, "ignored signaling message"),
            },
            Message::Close(frame) => return Err(CloseReason::of_signaling(frame.as_ref())),
            _ => {}
        }
        Ok(())
    }

    fn on_command(&mut self, command: Command) -> Result<(), CloseReason> {
        match command {
            Command::Call {
                method,
                params,
                reply,
                permit,
            } => self
                .calls
                .admit(&method, &params, reply, permit, Instant::now()),
            Command::OpenChannel {
                label,
                reply,
                permit,
            } => {
                let Some(commands) = self.commands.upgrade() else {
                    return Err(CloseReason::Closed);
                };
                let id = self.rtc.direct_api().create_data_channel(ChannelConfig {
                    label,
                    ..ChannelConfig::default()
                });
                let (incoming_sender, incoming) = mpsc::unbounded_channel();
                let budget = Arc::new(Semaphore::new(OUTBOX_BYTES));
                self.opened.insert(
                    id,
                    OpenedChannel {
                        incoming: incoming_sender,
                        inbox: Arc::new(Semaphore::new(INBOX_BYTES)),
                        outbox: VecDeque::new(),
                        budget: Arc::clone(&budget),
                        open: false,
                    },
                );
                let channel = DataChannel {
                    sender: ChannelSender {
                        id,
                        commands,
                        budget,
                    },
                    receiver: ChannelReceiver { incoming },
                    permit: Some(permit),
                };
                // A caller that stopped waiting drops the handle, which closes the channel.
                if reply.send(channel).is_err() {
                    tracing::debug!("channel opened for a caller that left");
                }
            }
            Command::ChannelSend { id, message } => {
                if let Some(opened) = self.opened.get_mut(&id) {
                    opened.outbox.push_back(message);
                }
            }
            Command::CloseChannel { id, .. } => {
                if let Some(opened) = self.opened.remove(&id) {
                    opened.end(ChannelEnd::Closed);
                    self.rtc.direct_api().close_data_channel(id);
                }
            }
            Command::Close(reason) => return Err(reason),
            Command::Voice(voice) => {
                let Carried(next) = &voice;
                // A computer adds a microphone with a new decoder for each voice, and a JetKVM
                // decodes them all with the one that it has.
                if next.codec() == VoiceCodec::Opus {
                    self.voice_encoder = None;
                }
                self.voice = Some(voice);
            }
        }
        Ok(())
    }

    /// Hands queued messages to SCTP, HID and calls first; returns whether any was written.
    ///
    /// A message that does not fit waits for the next call, which follows every input.
    ///
    /// # Errors
    ///
    /// Returns [`CloseReason::Disconnected`] when the HID or RPC channel fails, which
    /// leaves the session no way to deliver input or answers.
    fn flush(&mut self) -> Result<bool, CloseReason> {
        self.calls.expire(Instant::now());
        let mut wrote = false;
        if self.open_channels.contains(&self.channels.hid)
            && let Some(mut channel) = self.rtc.channel(self.channels.hid)
        {
            wrote |= self
                .hid
                .flush(Instant::now(), |report| channel.write(true, report))
                .map_err(CloseReason::lost)?;
        }
        if self.open_channels.contains(&self.channels.rpc)
            && let Some(mut channel) = self.rtc.channel(self.channels.rpc)
        {
            wrote |= self
                .calls
                .flush(|request| channel.write(false, request))
                .map_err(CloseReason::lost)?;
        }

        // Bulk channels take only what leaves the control reserve free, which is worth
        // measuring only while one of them has a message waiting.
        let waiting = self
            .opened
            .values()
            .any(|opened| opened.open && !opened.outbox.is_empty());
        if !waiting {
            return Ok(wrote);
        }
        let mut buffered = self.buffered_bytes();
        for (&id, opened) in self.opened.iter_mut().filter(|(_, opened)| opened.open) {
            let Some(mut channel) = self.rtc.channel(id) else {
                continue;
            };
            while let Some(message) = opened.outbox.front() {
                let fits = channel.buffered_amount() < CHANNEL_WINDOW_BYTES
                    && buffered + message.data.len() + CONTROL_RESERVE_BYTES <= SCTP_BUFFER_BYTES;
                if !fits {
                    break;
                }
                match channel.write(message.binary, &message.data) {
                    // Dropping the message returns its bytes to the sender's budget.
                    Ok(true) => {
                        buffered += message.data.len();
                        opened.outbox.pop_front();
                        wrote = true;
                    }
                    Ok(false) => break,
                    Err(err) => {
                        // A broken channel closes soon; what it holds can never be sent.
                        tracing::warn!(%err, "data channel write failed");
                        opened.outbox.clear();
                        break;
                    }
                }
            }
        }
        Ok(wrote)
    }

    /// Returns the bytes SCTP holds across every channel, sent but not yet acknowledged.
    fn buffered_bytes(&mut self) -> usize {
        let rtc = &mut self.rtc;
        [self.channels.rpc, self.channels.hid]
            .into_iter()
            .chain(self.opened.keys().copied())
            .map(|id| {
                rtc.channel(id)
                    .map_or(0, |mut channel| channel.buffered_amount())
            })
            .sum()
    }

    fn emit(&self, event: SessionEvent) {
        // Without a listener the events have nowhere to go, which ends nothing.
        if self.events.send(event).is_err() {
            tracing::debug!("session event without a listener");
        }
    }
}

/// Builds the peer connection that `options` ask for, and for audio when `audio` is set, with its
/// one host candidate at `local_address`.
///
/// The device sends G.722 whenever the offer lists it, and PCMU otherwise.
fn peer_connection(
    options: &SessionOptions,
    kind: Kind,
    audio: bool,
    local_address: SocketAddr,
) -> Result<Rtc, ConnectError> {
    let mut config = options
        .cipher
        .apply(Rtc::builder())
        .set_sctp_max_buffered_amount(SCTP_BUFFER_BYTES)
        .set_stats_interval(options.statistics.then_some(STATISTICS_INTERVAL))
        .set_reordering_size_audio(AUDIO_REORDER_PACKETS)
        .set_reordering_timeout_audio(Some(AUDIO_REORDER_TIMEOUT))
        .clear_codecs()
        .enable_h265(options.codecs.h265)
        .enable_h264(options.codecs.h264 && kind == Kind::JetKvm);
    if options.codecs.h264 && kind == Kind::Computer {
        // The payload types are those that str0m gives this profile.
        let (video, resent) = (Pt::from(114), Pt::from(115));
        config
            .codec_config()
            .add_h264(video, Some(resent), true, H264_HIGH_5_2);
    }
    if kind == Kind::Computer {
        config.extension_map().set(way::SENT_AT_ID, way::sent_at());
    }
    if audio {
        // The payload types are set here rather than by str0m's defaults, which are the same,
        // because the latency log tells audio from video by them.
        let audio_codecs = [
            (G722_PAYLOAD_TYPE, Codec::G722, Frequency::SIXTEEN_KHZ),
            (PCMU_PAYLOAD_TYPE, Codec::PCMU, Frequency::EIGHT_KHZ),
        ];
        for (payload_type, codec, rate) in audio_codecs {
            config.codec_config().add_config(
                Pt::from(payload_type),
                None,
                codec,
                rate,
                None,
                FormatParams::default(),
            );
        }
        // Last, as only OS Services sends it, over a direct connection.
        // It gets str0m's default payload types.
        // Its packets repeat the one before, which costs little beside the video and makes good
        // a lost packet with the next.
        config.codec_config().enable_opus(true, true);
    }
    let mut rtc = config.build(Instant::now());
    rtc.add_local_candidate(Candidate::host(local_address, "udp")?);
    Ok(rtc)
}

/// Opens the signaling WebSocket over the connection to the `device`, with the login's cookie for one with a
/// password.
async fn open_signaling(
    stream: TcpStream,
    device: &Endpoint,
    login: Option<&Login>,
) -> Result<WebSocket, ConnectError> {
    let mut request = format!("ws://{device}/webrtc/signaling/client").into_client_request()?;
    if let Some(login) = login {
        request.headers_mut().insert(COOKIE, login.cookie.clone());
    }
    match tokio_tungstenite::client_async(request, stream).await {
        Ok((socket, _)) => Ok(socket),
        Err(tungstenite::Error::Http(response)) if response.status() == 401 => {
            let is_replaced = match login {
                Some(login) => !auth::has_timed_out(login).await?,
                None => false,
            };
            Err(if is_replaced {
                ConnectError::Ended(CloseReason::TakenOver { by: None })
            } else {
                ConnectError::PasswordRequired {
                    device: device.clone(),
                }
            })
        }
        Err(err) => Err(err.into()),
    }
}

/// The version of this viewer.
fn own_version() -> Version {
    #[expect(clippy::expect_used, reason = "Cargo refuses a version that is none")]
    Version::parse(env!("CARGO_PKG_VERSION")).expect("a version")
}

/// A device that has introduced itself.
struct Opened {
    /// The one of the [`Destination`] that leads there.
    address: DeviceAddress,
    /// Where it answered.
    device: Endpoint,
    socket: WebSocket,
    /// Its first message.
    first: String,
    kind: Kind,
    /// The step after that is underway.
    setup: Setup,
}

/// The devices that answer at the addresses of a [`Destination`], of which each has a head start on the
/// next.
///
/// An address where nothing answers, such as that of the home network elsewhere, holds up none of the
/// others.
struct Candidates<'a> {
    attempts: FuturesUnordered<BoxFuture<'a, (DeviceAddress, Result<Opened, ConnectError>)>>,
    expected: Expected,
    /// Where the computer signed an answer.
    proved_at: Option<DeviceAddress>,
    /// Where something else answered than what is expected.
    passed_over: Vec<DeviceAddress>,
    /// What went wrong with the first one that said it is the expected one.
    failure: Option<ConnectError>,
    unreachable: Option<ConnectError>,
}

impl<'a> Candidates<'a> {
    /// Begins to open signaling at each of the addresses.
    ///
    /// Where a computer has to be, nothing gets the `login`.
    fn new(destination: &'a Destination, login: Option<&'a Login>) -> Self {
        let Destination {
            addresses,
            expected,
        } = destination;
        let is_computer = matches!(expected, Expected::Computer(_));
        let login = login.filter(|_| !is_computer);
        let attempts = addresses.iter().zip(0..).map(|(address, turn)| {
            let attempt = async move {
                tokio::time::sleep(HEAD_START * turn).await;
                (address.clone(), open_at(address, *expected, login).await)
            };
            attempt.boxed()
        });
        Self {
            attempts: attempts.collect(),
            expected: *expected,
            proved_at: None,
            passed_over: Vec::new(),
            failure: None,
            unreachable: None,
        }
    }

    /// Returns the next device that says it is what is expected, or why there is none.
    async fn next(&mut self) -> Result<Opened, ConnectError> {
        let is_computer = matches!(self.expected, Expected::Computer(_));
        while let Some((address, opened)) = self.attempts.next().await {
            match opened {
                Err(
                    err @ (ConnectError::NotFound(_)
                    | ConnectError::Resolve(_)
                    | ConnectError::Connect(_)
                    | ConnectError::Timeout),
                ) => {
                    if let ConnectError::Resolve(ResolveError::Unknown { reason, .. })
                    | ConnectError::NotFound(NotFound::Name(ResolveError::Unknown {
                        reason,
                        ..
                    })) = &err
                    {
                        tracing::warn!(%address, %reason, "looking up the name failed");
                    }
                    tracing::debug!(%address, %err, "no connection at this address");
                    self.unreachable.get_or_insert(err);
                }
                Ok(Opened {
                    kind: Kind::JetKvm, ..
                })
                | Err(ConnectError::PasswordRequired { .. })
                    if is_computer =>
                {
                    self.pass_over(address, self.expected.missed());
                }
                Err(err @ ConnectError::PasswordRequired { .. }) => return Err(err),
                Err(err) => self.pass_over(address, err),
                Ok(opened) => return Ok(opened),
            }
        }
        let missed = (!self.passed_over.is_empty()).then(|| self.expected.missed());
        let failure = self.failure.take().or(missed).or(self.unreachable.take());
        Err(failure.unwrap_or(ConnectError::NoAddress))
    }

    /// Makes an offer to one device after the other, until one has proved that it is the expected one.
    ///
    /// The first computer that this viewer knows is the expected one for all other addresses, where any
    /// would do.
    /// The user's `consent` to replace somebody goes with one offer alone: when that gets no answer, it may
    /// have worked, and somebody else may be there by the next.
    async fn join(
        &mut self,
        options: &SessionOptions,
        mut consent: Option<Occupied>,
        audio: Option<&Audio>,
    ) -> Result<Joined, ConnectError> {
        loop {
            let opened = self.next().await?;
            let (address, device) = (opened.address.clone(), opened.device.clone());
            let known = match opened.kind {
                Kind::JetKvm => Ok(None),
                Kind::Computer => {
                    let known =
                        Known::recognize(&opened.first, self.expected, &options.acquaintance);
                    known.map(Some)
                }
            };
            let mut has_proved = false;
            let joined = match known {
                Ok(known) => {
                    if let Some(known) = &known
                        && !matches!(self.expected, Expected::Computer(Some(_)))
                    {
                        self.expected = Expected::Computer(Some(known.key));
                        // It was about somebody else.
                        self.failure = None;
                    }
                    let audio = audio.cloned();
                    join(opened, known, options, &mut consent, audio, &mut has_proved).await
                }
                Err(err) => Err(err),
            };
            // The right computer is found, and another address of it could cost another try of the password.
            if has_proved {
                self.proved_at = Some(device.into());
                return joined;
            }
            match joined {
                Ok(joined) => return Ok(joined),
                Err(err) => self.pass_over(address, err),
            }
        }
    }

    /// Leaves out the device at `address`, which did not prove that it is the expected one.
    fn pass_over(&mut self, address: DeviceAddress, err: ConnectError) {
        tracing::debug!(%address, %err, "passed over what answers there");
        if matches!(err, ConnectError::AnotherKey | ConnectError::NoComputer) {
            self.passed_over.push(address);
        } else {
            self.failure.get_or_insert(err);
        }
    }
}

/// A device that has answered the offer, and proved its key if it is a computer.
struct Joined {
    socket: WebSocket,
    setup: Setup,
    kind: Kind,
    computer: Option<ConnectedComputer>,
    is_this_computer: bool,
    rtc: Rtc,
    udp: UdpSocket,
    local_address: SocketAddr,
    video_mid: Option<Mid>,
    audio: AudioTracks,
    channels: Channels,
}

/// Makes an offer to a device that has introduced itself, a computer that is `known`, and applies the
/// answer.
///
/// `has_proved` is set once a computer has proved its key.
async fn join(
    opened: Opened,
    known: Option<Known<'_>>,
    options: &SessionOptions,
    consent: &mut Option<Occupied>,
    audio: Option<Audio>,
    has_proved: &mut bool,
) -> Result<Joined, ConnectError> {
    let Opened {
        mut socket,
        kind,
        mut setup,
        ..
    } = opened;
    let computer = known.as_ref().map(|known| ConnectedComputer {
        key: known.key,
        version: known.version.clone(),
    });

    // Offer, with the one host candidate inside it
    // Media goes the way signaling works, whichever address the name lists first.
    let signaling_address = socket.get_ref().local_addr();
    let local_ip = signaling_address.map_err(ConnectError::Socket)?.ip();
    let peer = socket.get_ref().peer_addr();
    let is_this_computer = peer.is_ok_and(|peer| peer.ip() == local_ip);
    let bound = bind_media_socket(local_ip).await;
    let (udp, local_address) = bound.map_err(ConnectError::Socket)?;
    let mut rtc = peer_connection(options, kind, audio.is_some(), local_address)?;
    let takes_video = kind == Kind::JetKvm || options.video_from_computer;
    let Some(Offer {
        video_mid,
        audio,
        channels,
        sdp,
        pending,
    }) = create_offer(&mut rtc, takes_video, audio)
    else {
        return Err(ConnectError::Ended(CloseReason::lost("nothing to offer")));
    };
    let sdp = sdp.to_sdp_string();
    if let Some(known) = known {
        // Its future is large and runs once, so it lives on the heap instead of in every caller's future.
        let answer = Box::pin(known.answer(&setup, &mut socket, &sdp, consent, has_proved));
        rtc.sdp_api().accept_answer(pending, answer.await?)?;
    } else {
        let offer = Message::text(signaling::encode_offer(&sdp));
        setup.step(async { Ok(socket.send(offer).await?) }).await?;
        setup.advance();
        setup
            .step(accept_answer(&mut socket, &mut rtc, pending))
            .await?;
    }
    setup.advance();
    Ok(Joined {
        socket,
        setup,
        kind,
        computer,
        is_this_computer,
        rtc,
        udp,
        local_address,
        video_mid,
        audio,
        channels,
    })
}

/// Opens signaling at a device, which introduces itself there.
async fn open_at(
    address: &DeviceAddress,
    expected: Expected,
    login: Option<&Login>,
) -> Result<Opened, ConnectError> {
    let device = locate(address, SETUP_STEP_TIMEOUT).await?;
    // A login is only for the device that gave it, and another one may answer now.
    let login = login.filter(|login| login.device == device);

    let mut setup = Setup::since(Instant::now());
    let resolved = async { Ok(http::resolve(&device).await?) };
    let addresses = setup.step(resolved).await?;
    setup.advance();

    // Signaling: the device speaks first.
    let stream = async {
        let stream = http::connect(addresses, SETUP_STEP_TIMEOUT).await;
        stream.map_err(ConnectError::Connect)
    };
    let stream = setup.step(stream).await?;
    // OS Services counts from here too.
    let for_computer = Setup::since(Instant::now());
    let is_computer = matches!(expected, Expected::Computer(_));
    if is_computer {
        setup = for_computer;
    }
    // The WebSocket handshake's future is large and runs once, so it lives on the heap
    // instead of in every caller's future.
    let mut socket = setup
        .step(Box::pin(open_signaling(stream, &device, login)))
        .await?;
    if !is_computer {
        setup.advance();
    }
    let (first, kind) = setup.step(introduction(&mut socket)).await?;
    match kind {
        Kind::JetKvm => setup.advance(),
        Kind::Computer => setup = for_computer,
    }
    Ok(Opened {
        address: address.clone(),
        device,
        socket,
        first,
        kind,
        setup,
    })
}

/// Waits until the device has told what it is, and returns that message.
async fn introduction(socket: &mut WebSocket) -> Result<(String, Kind), ConnectError> {
    loop {
        let text = next_text(socket).await?;
        if let DeviceSignal::Metadata {
            device_version,
            kind,
        } = DeviceSignal::decode(&text)?
        {
            tracing::info!(%device_version, "signaling connected");
            return Ok((text, kind));
        }
    }
}

async fn next_signal(socket: &mut WebSocket) -> Result<DeviceSignal, ConnectError> {
    let text = next_text(socket).await?;
    Ok(DeviceSignal::decode(&text)?)
}

async fn next_text(socket: &mut WebSocket) -> Result<String, ConnectError> {
    let ended = loop {
        match socket.next().await {
            Some(Ok(Message::Text(text))) => return Ok(text.to_string()),
            Some(Ok(Message::Close(frame))) => break CloseReason::of_signaling(frame.as_ref()),
            Some(Ok(_)) => {}
            Some(Err(err)) => break CloseReason::lost(err),
            None => break CloseReason::of_signaling(None),
        }
    };
    Err(ConnectError::Ended(ended))
}

fn add_remote_candidate(rtc: &mut Rtc, line: &str) {
    if line.is_empty() {
        return;
    }
    match Candidate::from_sdp_string(line) {
        Ok(candidate) => rtc.add_remote_candidate(candidate),
        Err(err) => tracing::debug!(%err, "ignored a remote candidate"),
    }
}

/// Waits for the device's answer and applies it, then the candidates that came before it.
async fn accept_answer(
    socket: &mut WebSocket,
    rtc: &mut Rtc,
    pending: SdpPendingOffer,
) -> Result<(), ConnectError> {
    let mut early_candidates = Vec::new();
    let answer = loop {
        match next_signal(socket).await? {
            DeviceSignal::Answer { sdp } => break SdpAnswer::from_sdp_string(&sdp)?,
            DeviceSignal::Candidate(candidate) => early_candidates.push(candidate),
            DeviceSignal::Metadata { .. } | DeviceSignal::Ignored => {}
        }
    };
    rtc.sdp_api().accept_answer(pending, answer)?;
    for candidate in early_candidates {
        add_remote_candidate(rtc, &candidate.candidate);
    }
    Ok(())
}

/// Binds the UDP socket the peer connection uses, and returns it with the address the
/// device reaches it at, on `local_ip`.
async fn bind_media_socket(local_ip: IpAddr) -> std::io::Result<(UdpSocket, SocketAddr)> {
    // Bound to every address, the socket also reaches the device on a better path that ICE finds.
    let unspecified = match local_ip {
        IpAddr::V4(_) => IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
    };
    let udp = UdpSocket::bind(SocketAddr::new(unspecified, 0)).await?;
    // A smaller buffer only drops more of a burst, which loss recovery covers.
    if let Err(err) = socket2::SockRef::from(&udp).set_recv_buffer_size(MEDIA_RECEIVE_BUFFER_BYTES)
    {
        tracing::debug!(%err, "kept the media socket's receive buffer");
    }
    let local_address = SocketAddr::new(local_ip, udp.local_addr()?.port());
    Ok((udp, local_address))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use dimpl::crypto::Dtls12CipherSuite;
    use futures_util::future::join_all;
    use googletest::prelude::*;
    use jetkvm_desktop_device::{Computer, Device, DeviceOptions};
    use jetkvm_desktop_pairing::service::{Checked, Connection, Message as First};
    use jetkvm_desktop_pairing::{KeyPair, Read};
    use serde_json::json;
    use std::convert::Infallible;
    use std::net::Ipv4Addr;
    use str0m::RtcConfig;
    use str0m::crypto::dtls::SrtpProfile;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;

    #[test]
    fn paste_needs_a_direct_connection_and_an_offer() {
        let mut session = Session::closed_for_test();
        session.device_state.send_modify(|state| {
            state.video.guest_file = Some(crate::state::GuestFile {
                receive: true,
                send: true,
            });
        });
        assert!(!crate::download::offered(&session));
        session.computer = Some(ConnectedComputer {
            key: KeyPair::generate().public(),
            version: own_version(),
        });
        assert!(crate::download::offered(&session));
        session.device_state.send_replace(DeviceState::default());
        assert!(!crate::download::offered(&session));
    }

    /// The last byte alone cannot commit the folder if the sender stops before confirming the selection.
    #[tokio::test]
    async fn paste_needs_the_last_message_and_returns_credit() -> googletest::Result<()> {
        let mut rtc = RtcConfig::new().build(Instant::now());
        let id = rtc.sdp_api().add_channel("guest-file-paste".into());
        for complete in [false, true] {
            let folder = tempfile::tempdir()?;
            let (commands, mut replies) = mpsc::unbounded_channel();
            let (input, incoming) = mpsc::unbounded_channel();
            let channel = DataChannel {
                sender: ChannelSender {
                    id,
                    commands,
                    budget: Arc::new(Semaphore::new(OUTBOX_BYTES)),
                },
                receiver: ChannelReceiver { incoming },
                permit: None,
            };
            let send = |message| input.send(Delivery::state(message)).unwrap();
            send(ChannelMessage::Open);
            let selection = json!({"entries":[
                {"parent":0,"name":"folder"},
                {"parent":1,"name":"empty","size":0},
                {"parent":1,"name":"first","size":32_768},
                {"parent":1,"name":"page","size":557_056}
            ]});
            send(ChannelMessage::Text(selection.to_string()));
            for byte in 0..18 {
                let file: u32 = if byte == 0 { 3 } else { 4 };
                let mut data = file.to_le_bytes().to_vec();
                data.resize(4 + 32 * 1024, byte);
                send(ChannelMessage::Binary(data));
            }
            if complete {
                send(ChannelMessage::Text(json!({"done":true}).to_string()));
            }
            drop(input);
            let mut last = crate::guest::Progress::default();
            let saved = crate::download::receive(
                channel,
                || Ok(folder.path().to_owned()),
                |progress| last = progress,
            )
            .await;
            if complete {
                let root = saved?.keep();
                assert_eq!(std::fs::metadata(root.join("folder/empty"))?.len(), 0);
                assert_eq!(std::fs::metadata(root.join("folder/first"))?.len(), 32_768);
                let bytes = std::fs::read(root.join("folder/page"))?;
                assert_eq!(bytes.len(), 557_056);
                assert_eq!(bytes.last(), Some(&17));
            } else {
                assert!(saved.is_err());
                assert_eq!(std::fs::read_dir(folder.path())?.count(), 0);
            }
            assert_eq!(last.sent, last.size);
            let mut messages = Vec::new();
            while let Ok(Command::ChannelSend { message, .. }) = replies.try_recv() {
                messages.push(serde_json::from_slice::<Value>(&message.data)?);
            }
            assert_eq!(
                json!(messages),
                json!([
                    {"bytes":524_288}, {"bytes":131_072}
                ])
            );
        }
        Ok(())
    }

    /// A reader that comes after the device's first report still finds it, and the rate read as
    /// the session starts never replaces one the device reported meanwhile.
    #[test]
    fn device_state_keeps_reports_from_before_its_readers() {
        let session = Session::closed_for_test();
        let reported = VideoRate::Other("reported".into());
        session.set_first_video_rate(reported.clone());
        session.set_first_video_rate(VideoRate::Automatic);

        let mut state = session.device_state();
        assert_that!(state.has_changed(), ok(eq(&true)));
        assert_that!(state.borrow_and_update().video_rate, some(eq(&reported)));
        assert_that!(state.has_changed(), ok(eq(&false)));
    }

    /// Every handle of a session is equal, and none to that of another one.
    #[test]
    fn a_handle_is_known_by_its_session() {
        let session = Session::closed_for_test();
        assert_that!(session == session.clone(), eq(true));
        assert_that!(session == Session::closed_for_test(), eq(false));
    }

    fn options(address: DeviceAddress, login: Option<Login>) -> SessionOptions {
        SessionOptions {
            destination: Destination::any(address),
            acquaintance: Acquaintance::default(),
            codecs: VideoCodecs {
                h265: true,
                h264: true,
            },
            video_from_computer: true,
            cipher: Cipher::default(),
            login,
            statistics: false,
            tap: None,
        }
    }

    /// By its name alone, a device is found once it is there, and only the one that asks for a password
    /// gets it, and later the login, whatever answers at the other port by then.
    #[gtest]
    #[tokio::test]
    async fn a_password_goes_to_the_device_that_asks() -> googletest::Result<()> {
        let start = async |port, password: &str| {
            let options = DeviceOptions {
                address: (Ipv4Addr::LOCALHOST, port).into(),
                password: Some(password.into()),
                ..DeviceOptions::default()
            };
            Device::start(options).await
        };
        // Two free ports take the place of those where every device is.
        let (one, other) = (start(0, "").await?, start(0, "").await?);
        let (port, other_port) = (one.address().port(), other.address().port());
        one.stop().await;
        other.stop().await;
        let address = DeviceAddress::for_test(Ipv4Addr::LOCALHOST, [other_port, port]);
        let connect = async |address: DeviceAddress, login: Option<Login>| {
            let (video, _) = std::sync::mpsc::sync_channel(1);
            Session::connect(&mut options(address, login), video, None).await
        };

        // Nothing is there yet
        let missing = connect(address.clone(), None).await.err();
        expect_that!(missing, some(matches_pattern!(ConnectError::NotFound(_))));

        // It starts, and asks for the password
        let mut device = start(port, "open sesame").await?;
        let asked = connect(address.clone(), None).await.err();
        let Some(ConnectError::PasswordRequired { device: asking }) = asked else {
            return fail!("expected to be asked for the password and got {asked:?}");
        };

        // Another one answers too before the user has typed it
        let other = start(other_port, "another").await?;
        let login = auth::login(&asking, "open sesame").await?;
        let (_session, _events) = connect(asking.into(), Some(login.clone())).await?;
        expect_that!(device.accept().await, some(anything()));

        // Only the other one is left, whose own first login has the same cookie
        device.stop().await;
        let asking = Endpoint::from(other.address());
        auth::login(&asking, "another").await?;
        let asked = connect(address, Some(login)).await.err();
        expect_that!(
            asked,
            some(matches_pattern!(ConnectError::PasswordRequired {
                device: eq(&asking)
            }))
        );
        Ok(())
    }

    /// A device is connected to as soon as it answers, although the other port, as behind a firewall,
    /// says nothing.
    #[gtest]
    #[tokio::test]
    async fn a_silent_port_holds_nobody_up() -> googletest::Result<()> {
        let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut device = Device::start(DeviceOptions::default()).await?;
        let ports = [silent.local_addr()?.port(), device.address().port()];
        let address = DeviceAddress::for_test(Ipv4Addr::LOCALHOST, ports);
        let (video, _) = std::sync::mpsc::sync_channel(1);
        let mut options = options(address, None);
        let connected = Session::connect(&mut options, video, None);
        let _connected = tokio::time::timeout(SETUP_STEP_TIMEOUT / 2, connected).await??;
        expect_that!(device.accept().await, some(anything()));
        Ok(())
    }

    /// Connects to a stand-in that takes only this `srtp` for the media and this `dtls` for the data channels, and
    /// returns why that failed, or `None` once it takes input.
    async fn refusal(
        computer: Option<Computer>,
        cipher: Cipher,
        srtp: SrtpProfile,
        dtls: &'static dtls::Only,
    ) -> googletest::Result<Option<String>> {
        let webrtc = RtcConfig::new().set_srtp_profiles(&[srtp]);
        let device = Device::start(DeviceOptions {
            computer,
            webrtc: webrtc.set_crypto_provider(dtls.provider()),
            ..DeviceOptions::default()
        })
        .await?;
        let mut options = options(device.address().to_string().parse()?, None);
        options.cipher = cipher;
        options.acquaintance.own = Some(Arc::new(KeyPair::generate()));
        options.acquaintance.known.extend(device.key());
        let (video, _) = std::sync::mpsc::sync_channel(1);
        let (_session, mut events) = Session::connect(&mut options, video, None).await?;
        loop {
            match events.recv().await.or_fail()? {
                SessionEvent::Connected => {}
                SessionEvent::InputReady => return Ok(None),
                SessionEvent::Closed(reason) => return Ok(Some(reason.to_string())),
            }
        }
    }

    /// The media and the data channels have a cipher each, and a device that has only a weaker one than the
    /// settings ask for, for either of them, is not connected to.
    #[gtest]
    #[tokio::test]
    async fn nothing_weaker_than_the_cipher_connects() -> googletest::Result<()> {
        use Cipher::{Aes128Cm, Aes128Gcm, Aes256Gcm};
        use SrtpProfile::{AEAD_AES_128_GCM, AEAD_AES_256_GCM, AES128_CM_SHA1_80};
        static DTLS_128: dtls::Only = dtls::Only(Dtls12CipherSuite::ECDHE_ECDSA_AES128_GCM_SHA256);
        let cases = [
            (Aes256Gcm, AEAD_AES_256_GCM, &dtls::AES_256, true),
            (Aes256Gcm, AEAD_AES_128_GCM, &dtls::AES_256, false),
            (Aes256Gcm, AEAD_AES_256_GCM, &DTLS_128, false),
            (Aes128Gcm, AES128_CM_SHA1_80, &DTLS_128, false),
            (Aes128Cm, AES128_CM_SHA1_80, &DTLS_128, true),
            (Aes128Cm, AEAD_AES_128_GCM, &DTLS_128, true),
        ];
        // A viewer waits 10 seconds for a JetKVM that has no cipher suite for it, so they all wait at once.
        let check = async |(cipher, srtp, dtls, connects)| -> googletest::Result<()> {
            for computer in [None, Some(Computer::default())] {
                let is_computer = computer.is_some();
                let refusal = refusal(computer, cipher, srtp, dtls).await?;
                let case = format!("{cipher}, {srtp:?}, {dtls:?}, {is_computer}");
                expect_that!(refusal.is_none(), eq(connects), "{case}");
                // Only for a computer is it known what has to be newer.
                let needs = "aes256-gcm needs OS Services newer than 1.0.0 there";
                let says_so = refusal.is_some_and(|reason| reason.ends_with(needs));
                let is_known = is_computer && !connects && cipher == Aes256Gcm;
                expect_that!(says_so, eq(is_known), "{case}");
            }
            Ok(())
        };
        let outcomes = join_all(cases.map(check)).await;
        outcomes.into_iter().collect()
    }

    /// A step that is done leaves the next one only the time that is left.
    #[gtest]
    #[tokio::test]
    async fn the_steps_up_to_the_answer_share_their_time() -> googletest::Result<()> {
        let setup = Setup {
            deadline: Instant::now() + Duration::from_millis(50),
        };
        setup.step(async { Ok(()) }).await?;
        let stalls = setup.step(std::future::pending::<Result<(), _>>());
        let late = tokio::time::timeout(SETUP_STEP_TIMEOUT / 2, stalls).await?;
        expect_that!(late, err(matches_pattern!(ConnectError::Timeout)));
        Ok(())
    }

    /// Opens signaling at a device that takes its connection and sends this `introduction` only after a while.
    ///
    /// Returns the deadline of the step that follows, and when the device was ready to take the connection, was
    /// asked for signaling, and was about to introduce itself.
    #[cfg(target_os = "linux")]
    async fn slow_steps(introduction: String) -> googletest::Result<(Instant, [Instant; 3])> {
        const WHILE: Duration = Duration::from_millis(100);

        let socket = tokio::net::TcpSocket::new_v4()?;
        socket.bind((Ipv4Addr::LOCALHOST, 0).into())?;
        // Linux lets one connection wait, and no other gets through until that is accepted.
        let listener = socket.listen(0)?;
        let address = listener.local_addr()?;
        let _first = TcpStream::connect(address).await?;
        let device = async {
            tokio::time::sleep(WHILE).await;
            let ready = Instant::now();
            listener.accept().await?;
            let (stream, _) = listener.accept().await?;
            let mut socket = tokio_tungstenite::accept_async(stream).await?;
            let asked = Instant::now();
            tokio::time::sleep(WHILE).await;
            let introduces = Instant::now();
            socket.send(Message::text(introduction)).await?;
            Ok(([ready, asked, introduces], socket))
        };
        let address = DeviceAddress::from(Endpoint::from(address));
        let (opened, device): (_, googletest::Result<_>) =
            tokio::join!(open_at(&address, Expected::Any, None), device);
        let (times, _socket) = device?;
        Ok((opened?.setup.deadline, times))
    }

    /// The time for a computer begins with the connection, as on its side, and a JetKVM has all of it for each
    /// step.
    #[cfg(target_os = "linux")]
    #[gtest]
    #[tokio::test]
    async fn the_time_for_the_answer_begins_with_the_connection() -> googletest::Result<()> {
        let key = Arc::new(KeyPair::generate());
        let version = env!("CARGO_PKG_VERSION");
        let computer = Connection::new(key, Name::new("office")?, version, None);
        let (deadline, [ready, asked, _]) = slow_steps(computer.message().to_owned()).await?;
        expect_that!(deadline, ge(ready + SETUP_STEP_TIMEOUT));
        expect_that!(deadline, le(asked + SETUP_STEP_TIMEOUT));

        let jetkvm = json!({"type": "device-metadata", "data": {"deviceVersion": "0.5.12"}});
        let (deadline, [_, _, introduces]) = slow_steps(jetkvm.to_string()).await?;
        expect_that!(deadline, ge(introduces + SETUP_STEP_TIMEOUT));
        Ok(())
    }

    /// Where a computer has to be, its time covers the introduction too, however long the handshake took.
    /// Anything else has all of the time for its introduction.
    ///
    /// So of two that connect one after the other, and get through their handshakes in that order too, the
    /// second one is given up first if only that has to be a computer.
    #[gtest]
    #[tokio::test]
    async fn a_silent_computer_has_no_more_time_than_a_quick_one() -> googletest::Result<()> {
        /// Connects to a stand-in, and returns what that is asked for signaling with.
        async fn begin(
            expected: Expected,
        ) -> googletest::Result<(JoinHandle<Result<Opened, ConnectError>>, TcpStream)> {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let address = DeviceAddress::from(Endpoint::from(listener.local_addr()?));
            let opens = tokio::spawn(async move { open_at(&address, expected, None).await });
            let (stream, _) = listener.accept().await?;
            // The time for a computer runs once this is there.
            stream.readable().await?;
            Ok((opens, stream))
        }

        // Tells the deadlines apart, which are as far from each other at least.
        let apart = || tokio::time::sleep(Duration::from_millis(100));
        let (any, stream) = begin(Expected::Any).await?;
        apart().await;
        let (computer, to_computer) = begin(Expected::Computer(None)).await?;
        apart().await;
        let mut first = tokio_tungstenite::accept_async(stream).await?;
        // The viewer answers only once it waits for the introduction.
        first.send(Message::Ping(tungstenite::Bytes::new())).await?;
        let waits = first.next().await.or_fail()??;
        expect_that!(waits.is_pong(), eq(true));
        apart().await;
        let _second = tokio_tungstenite::accept_async(to_computer).await?;

        let given_up = tokio::select! {
            biased;
            given_up = computer => given_up?,
            _ = any => return fail!("the computer had more time"),
        };
        expect_that!(
            given_up.err(),
            some(matches_pattern!(ConnectError::Timeout))
        );
        Ok(())
    }

    /// What a client offered a device.
    struct Offered {
        sdp: String,
        /// Where the client connected from.
        client: IpAddr,
    }

    /// Connects to a stand-in for a JetKVM of this version, or for a computer, and returns the offer.
    async fn offer_to(
        jetkvm: Option<&str>,
        video_from_computer: bool,
        audio: Option<Audio>,
    ) -> googletest::Result<Offered> {
        let key = Arc::new(KeyPair::generate());
        let acquaintance = Acquaintance {
            own: Some(Arc::new(KeyPair::generate())),
            known: vec![key.public()],
            ..Acquaintance::default()
        };
        let version = env!("CARGO_PKG_VERSION");
        let computer = Connection::new(key, Name::new("office")?, version, None);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("localhost:{}", listener.local_addr()?.port());
        let device = async move {
            let (stream, client) = listener.accept().await?;
            let mut socket = tokio_tungstenite::accept_async(stream).await?;
            let metadata = match jetkvm {
                Some(version) => {
                    let version = json!({"deviceVersion": version});
                    json!({"type": "device-metadata", "data": version}).to_string()
                }
                None => computer.message().to_owned(),
            };
            socket.send(Message::text(metadata)).await?;
            let offer = socket.next().await.or_fail()??.into_text()?;
            let sdp = if jetkvm.is_some() {
                let offer = serde_json::from_str::<Value>(&offer)?;
                let offer = BASE64.decode(offer["data"]["sd"].as_str().or_fail()?)?;
                let offer = serde_json::from_slice::<Value>(&offer)?;
                offer["sdp"].as_str().or_fail()?.into()
            } else {
                let offer = match computer.read(&offer)? {
                    Read::Next(First::Offer(offer)) => Some(offer),
                    _ => None,
                };
                let offer = match offer.or_fail()?.check(|_| true)? {
                    Checked::Offer(offer) => Some(offer),
                    _ => None,
                };
                offer.or_fail()?.sdp().into()
            };
            Ok(Offered {
                sdp,
                client: client.ip(),
            })
        };
        let mut options = SessionOptions {
            acquaintance,
            video_from_computer,
            ..options(address.parse()?, None)
        };
        let (video, _frames) = std::sync::mpsc::sync_channel(1);
        let (session, offered): (_, googletest::Result<_>) = tokio::join!(
            Box::pin(Session::connect(&mut options, video, audio)),
            device
        );
        // The stand-in hangs up on the offer, which is all it is there for.
        assert_that!(session.err(), some(anything()));
        offered
    }

    #[gtest]
    #[tokio::test]
    async fn only_the_requested_audio_directions_are_offered() -> googletest::Result<()> {
        for jetkvm in [None, Some("0.5.12")] {
            let (sound, _) = std::sync::mpsc::sync_channel(1);
            for (audio, expected) in [
                (None, None),
                (Some(Audio::Sound(sound.clone())), Some(Direction::RecvOnly)),
                (Some(Audio::Microphone), Some(Direction::SendOnly)),
                (Some(Audio::Both(sound)), Some(Direction::SendRecv)),
            ] {
                let Offered { sdp, .. } = offer_to(jetkvm, true, audio).await?;
                let offer = SdpOffer::from_sdp_string(&sdp)?;
                let mut directions = Vec::new();
                for line in &offer.media_lines {
                    if line.typ.is_media() && MediaKind::from(line.typ.clone()).is_audio() {
                        directions.push(line.direction());
                    }
                }
                expect_that!(directions, eq(expected.as_slice()), "{sdp}");
            }
        }
        Ok(())
    }

    /// Media is offered at the address signaling reached the device from, also when the device's
    /// name lists one first that nothing listens at, as `localhost` can with `::1`.
    #[tokio::test]
    async fn media_follows_signaling() -> googletest::Result<()> {
        let Offered { sdp, client } = offer_to(Some("0.0.0"), true, None).await?;
        let candidate = sdp
            .lines()
            .find_map(|line| line.strip_prefix("a=candidate:"));
        // The address comes after the foundation, component, protocol and priority.
        let offered = candidate.or_fail()?.split(' ').nth(4).or_fail()?;
        assert_that!(offered.parse::<IpAddr>()?, eq(client));
        Ok(())
    }

    /// A computer says in its first message that it is one, and is then asked for no video unless
    /// the caller takes it; a JetKVM always is, whatever its version.
    #[gtest]
    #[tokio::test]
    async fn a_computer_is_asked_for_video_only_if_it_is_taken() -> googletest::Result<()> {
        for (jetkvm, video_from_computer, has_video) in [
            (Some("999.0.0"), false, true),
            (None, false, false),
            (None, true, true),
        ] {
            let Offered { sdp, .. } = offer_to(jetkvm, video_from_computer, None).await?;
            expect_that!(sdp.contains("m=video "), eq(has_video), "{jetkvm:?}");
        }
        Ok(())
    }

    /// Only a computer is asked for the clock in its packets, so a JetKVM gets the offer that it knows.
    #[gtest]
    #[tokio::test]
    async fn only_a_computer_is_asked_for_its_clock() -> googletest::Result<()> {
        for (jetkvm, asked) in [(None, true), (Some("0.0.0"), false)] {
            let Offered { sdp, .. } = offer_to(jetkvm, true, None).await?;
            expect_that!(sdp.contains("#sent-at"), eq(asked), "{sdp}");
        }
        Ok(())
    }

    /// A computer is offered the H.264 that it sends, with room for 4K, and a JetKVM what it always was.
    #[gtest]
    #[tokio::test]
    async fn a_computer_is_offered_h264_for_4k() -> googletest::Result<()> {
        for (jetkvm, high, others) in [(Some("0.5.12"), "64001f", true), (None, "640034", false)] {
            let Offered { sdp, .. } = offer_to(jetkvm, true, None).await?;
            let has = |profile| sdp.contains(&format!("profile-level-id={profile}"));
            expect_that!(has(high), eq(true), "{sdp}");
            expect_that!(has("42e01f"), eq(others), "{sdp}");
        }
        Ok(())
    }

    /// A name that leads nowhere says so in words that help, with a port or without one.
    #[tokio::test]
    async fn an_unknown_name_says_so() -> googletest::Result<()> {
        // DNS has no room for more than 63 characters between two dots, so the system refuses the name
        // without asking the network, whose answer could take longer than a step.
        let name = "a".repeat(64);
        let expected = format!(
            "nothing called {name} was found. Check the name, whether it is on, and your network"
        );
        for address in [name.clone(), format!("{name}:8080")] {
            let missing = open_at(&address.parse()?, Expected::Any, None).await.err();
            assert_that!(missing.map(|err| err.to_string()), some(eq(&expected)));
        }
        Ok(())
    }

    /// A link-local IPv6 address, at which the device takes no media, is not connected to.
    #[tokio::test]
    async fn a_link_local_address_is_left_out() -> googletest::Result<()> {
        let address = SocketAddr::from(("fe80::1".parse::<IpAddr>()?, 80));
        assert_that!(http::resolve(&address.into()).await, err(anything()));
        Ok(())
    }

    /// Opens signaling with a login to a device stand-in that answers the upgrade with
    /// `answer`, and returns the outcome of reading the device's first signal together with
    /// the cookie the upgrade carried.
    async fn signal_through_stand_in(
        close_code: u16,
    ) -> googletest::Result<(Result<DeviceSignal, ConnectError>, Option<HeaderValue>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let device = Endpoint::from(listener.local_addr()?);
        let stand_in = tokio::spawn(async move {
            let (stream, _) = listener.accept().await?;
            let mut cookie = None;
            let upgraded = tokio_tungstenite::accept_hdr_async(
                stream,
                |request: &Request, response: Response| {
                    cookie = request.headers().get(COOKIE).cloned();
                    Ok(response)
                },
            )
            .await;
            if let Ok(mut socket) = upgraded {
                let frame = CloseFrame {
                    code: close_code.into(),
                    reason: "".into(),
                };
                socket.close(Some(frame)).await?;
            }
            Ok::<_, tungstenite::Error>(cookie)
        });
        let login = Login {
            device: device.clone(),
            cookie: HeaderValue::from_static("authToken=7d2e"),
        };
        let stream = TcpStream::connect(device.host_and_port()).await?;
        let signal = match open_signaling(stream, &device, Some(&login)).await {
            Ok(mut socket) => next_signal(&mut socket).await,
            Err(err) => Err(err),
        };
        Ok((signal, stand_in.await??))
    }

    /// The upgrade carries the login's cookie, and a device can end the login while the session is set
    /// up.
    #[tokio::test]
    async fn a_login_can_end_during_setup() -> googletest::Result<()> {
        let (signal, cookie) = signal_through_stand_in(LOGIN_EXPIRED).await?;
        assert_that!(
            cookie,
            some(eq(&HeaderValue::from_static("authToken=7d2e")))
        );
        let ended = err(matches_pattern!(ConnectError::Ended(eq(
            &CloseReason::SessionExpired
        ))));
        assert_that!(signal, ended);
        Ok(())
    }

    /// A device that refuses a login gets the password only where it says that the login timed out;
    /// otherwise another one has replaced it.
    #[gtest]
    #[tokio::test]
    async fn a_refused_login_has_timed_out_or_was_replaced() -> googletest::Result<()> {
        let refused_with = async |status: &str, body: &str| {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let login = Login {
                device: listener.local_addr()?.into(),
                cookie: HeaderValue::from_static("authToken=7d2e"),
            };
            let stream = TcpStream::connect(login.device.host_and_port()).await?;
            let refuse = async {
                for status in ["401 Unauthorized", status] {
                    let (mut stream, _) = listener.accept().await?;
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        stream.read_buf(&mut request).await?;
                    }
                    let request = String::from_utf8(request)?;
                    verify_that!(request, contains_substring("authToken=7d2e"))?;
                    // The body comes after the head, as it may from any device.
                    let head = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n",
                        body.len()
                    );
                    stream.write_all(head.as_bytes()).await?;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    stream.write_all(body.as_bytes()).await?;
                }
                std::future::pending::<googletest::Result<Infallible>>().await
            };
            tokio::select! {
                signaling = open_signaling(stream, &login.device, Some(&login)) => {
                    signaling.err().or_fail()
                }
                Err(err) = refuse => Err(err),
            }
        };
        let refused = "401 Unauthorized";

        let timed_out = r#"{"error": "Session expired", "code": "session_expired"}"#;
        expect_that!(
            refused_with(refused, timed_out).await?,
            matches_pattern!(ConnectError::PasswordRequired { .. })
        );
        for replaced in [
            r#"{"error": "Unauthorized"}"#,
            r#"{"error": "Unauthorized", "code": "other"}"#,
            "",
        ] {
            expect_that!(
                refused_with(refused, replaced).await?,
                matches_pattern!(ConnectError::Ended(eq(&CloseReason::TakenOver {
                    by: None
                }))),
                "{replaced:?}"
            );
        }
        // Anything else decides nothing.
        expect_that!(
            refused_with("502 Bad Gateway", timed_out).await?,
            matches_pattern!(ConnectError::Login(_))
        );
        Ok(())
    }
}
