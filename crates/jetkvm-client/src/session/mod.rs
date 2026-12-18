//! One WebRTC session with a device, which is one connection attempt.
//!
//! [`Session::connect`] opens the signaling WebSocket, exchanges the offer and answer, and
//! spawns one task that owns the UDP socket, the str0m peer connection, the data channels
//! and the pending requests.
//! Everything of the session ends with that task: a reconnect is a new [`Session`].

pub mod channel;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::Value;
use str0m::change::SdpAnswer;
use str0m::channel::{ChannelConfig, ChannelData, ChannelId, Reliability};
use str0m::format::Codec;
use str0m::media::{Direction, KeyframeRequestKind, MediaData, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_tungstenite::tungstenite::{self, Message};

use crate::hid::{ClientMessage, DeviceMessage, KeyUsage};
use crate::rpc::{self, Incoming, RequestId, RpcError};
use crate::signaling::{self, DeviceSignal};

use channel::{CHANNEL_WINDOW_BYTES, OUTBOX_BYTES, Outgoing, SCTP_BUFFER_BYTES};
pub use channel::{ChannelClosed, ChannelMessage, DataChannel};

type WebSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// How long the device may take to send its metadata and its answer.
const SIGNALING_TIMEOUT: Duration = Duration::from_secs(10);

/// The interval at which held keys are kept down, from the firmware's keep-alive check.
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_millis(50);

/// The shortest interval between keyframe requests; the firmware ignores faster ones.
const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(300);

/// The video codecs the client's decoder can take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoCodecs {
    /// Whether H.265 can be decoded; the device prefers it whenever it is offered.
    pub h265: bool,
    /// Whether H.264 can be decoded.
    pub h264: bool,
}

/// What [`Session::connect`] needs to reach a device.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    /// The device's address: a host name or IP address, with an optional port.
    pub address: String,
    /// The codecs to offer.
    pub codecs: VideoCodecs,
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
    /// When the first packet of the access unit arrived.
    pub received_at: Instant,
}

/// Something that happened in a session.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// The peer connection is up; video and channels follow.
    Connected,
    /// The HID handshake completed, so input reaches the target from now on.
    InputReady,
    /// A HID message from the device, such as the keyboard LEDs.
    Device(DeviceMessage),
    /// A JSON-RPC event from the device, such as `videoInputState`.
    Rpc {
        /// The event name.
        method: String,
        /// The event payload.
        params: Value,
    },
    /// The session ended; nothing more follows.
    Closed(CloseReason),
}

/// Why a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// The client closed it.
    Closed,
    /// The network path failed; a new session may succeed.
    Disconnected(String),
    /// The device ended the login; reconnecting needs a new login.
    SessionExpired,
}

/// A session that could not be established.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// The device's address did not resolve.
    #[error("failed to resolve {address}")]
    Resolve {
        /// The address as given.
        address: String,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The device requires a password, which this client does not send yet.
    #[error("the device requires a password")]
    PasswordRequired,
    /// The signaling WebSocket failed.
    #[error("signaling failed")]
    Signaling(#[from] tungstenite::Error),
    /// A signaling message was malformed.
    #[error("malformed signaling message")]
    Signal(#[from] signaling::SignalError),
    /// The device did not answer in time.
    #[error("the device did not answer within {SIGNALING_TIMEOUT:?}")]
    Timeout,
    /// The WebSocket closed before the answer.
    #[error("the device closed signaling before answering")]
    SignalingClosed,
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
    #[error("the device rejected the call")]
    Rpc(#[from] RpcError),
    /// The session ended before the answer.
    #[error("the session ended before the device answered")]
    SessionClosed,
    /// The device's result does not have the expected shape.
    #[error("the device's answer was not understood")]
    Answer(#[source] serde_json::Error),
}

enum Command {
    Hid(ClientMessage),
    Call {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    },
    RequestKeyframe,
    OpenChannel {
        label: String,
        reply: oneshot::Sender<DataChannel>,
    },
    ChannelSend {
        id: ChannelId,
        message: Outgoing,
    },
    CloseChannel(ChannelId),
    Close,
}

/// A handle to a running session.
///
/// Cloning the handle does not clone the session; every clone talks to the same task.
#[derive(Debug, Clone)]
pub struct Session {
    commands: mpsc::UnboundedSender<Command>,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Hid(message) => write!(formatter, "Hid({message:?})"),
            Self::Call { method, .. } => write!(formatter, "Call({method})"),
            Self::RequestKeyframe => write!(formatter, "RequestKeyframe"),
            Self::OpenChannel { label, .. } => write!(formatter, "OpenChannel({label})"),
            Self::ChannelSend { id, .. } => write!(formatter, "ChannelSend({id:?})"),
            Self::CloseChannel(id) => write!(formatter, "CloseChannel({id:?})"),
            Self::Close => write!(formatter, "Close"),
        }
    }
}

impl Session {
    /// Connects to a device and starts the session's task on the current tokio runtime.
    ///
    /// Encoded video goes to `video` without ever blocking: when the queue is full, the
    /// session drops frames until the next keyframe and asks the device for one.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectError`] when the device is unreachable, needs a password, or does
    /// not complete the offer and answer exchange.
    pub async fn connect(
        options: SessionOptions,
        video: SyncSender<EncodedFrame>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SessionEvent>), ConnectError> {
        let SessionOptions { address, codecs } = options;
        let device_ip = resolve(&address).await?;

        // Signaling: the device speaks first
        let url = format!("ws://{address}/webrtc/signaling/client");
        let (mut socket, _) = match tokio_tungstenite::connect_async(url).await {
            Ok(connection) => connection,
            Err(tungstenite::Error::Http(response)) if response.status() == 401 => {
                return Err(ConnectError::PasswordRequired);
            }
            Err(err) => return Err(err.into()),
        };
        let device_version = loop {
            if let DeviceSignal::Metadata { device_version } = next_signal(&mut socket).await? {
                break device_version;
            }
        };
        tracing::info!(%device_version, "signaling connected");

        // Offer, with the one host candidate inside it
        let udp = UdpSocket::bind(SocketAddr::new(unspecified(device_ip), 0))
            .await
            .map_err(ConnectError::Socket)?;
        let local_address = SocketAddr::new(
            route_to(device_ip).map_err(ConnectError::Socket)?,
            udp.local_addr().map_err(ConnectError::Socket)?.port(),
        );
        let mut rtc = Rtc::builder()
            .set_sctp_max_buffered_amount(SCTP_BUFFER_BYTES)
            .clear_codecs()
            .enable_h265(codecs.h265)
            .enable_h264(codecs.h264)
            .build(Instant::now());
        rtc.add_local_candidate(Candidate::host(local_address, "udp")?);
        let mut change = rtc.sdp_api();
        let video_mid = change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let channels = Channels {
            rpc: change.add_channel("rpc".into()),
            hid: change.add_channel_with_config(ChannelConfig {
                label: "hidrpc".into(),
                ordered: true,
                reliability: Reliability::Reliable,
                ..ChannelConfig::default()
            }),
        };
        let Some((offer, pending)) = change.apply() else {
            return Err(ConnectError::SignalingClosed);
        };
        socket
            .send(Message::text(signaling::encode_offer(
                &offer.to_sdp_string(),
            )))
            .await?;

        // Answer; candidates that come first wait for it
        let mut early_candidates = Vec::new();
        let answer = loop {
            match next_signal(&mut socket).await? {
                DeviceSignal::Answer { sdp } => break SdpAnswer::from_sdp_string(&sdp)?,
                DeviceSignal::Candidate(candidate) => early_candidates.push(candidate),
                DeviceSignal::Metadata { .. } | DeviceSignal::Ignored => {}
            }
        };
        rtc.sdp_api().accept_answer(pending, answer)?;
        for candidate in early_candidates {
            add_remote_candidate(&mut rtc, &candidate.candidate);
        }

        let (commands, command_receiver) = mpsc::unbounded_channel();
        let (events, event_receiver) = mpsc::unbounded_channel();
        let peer = Peer {
            commands: commands.downgrade(),
            opened: HashMap::new(),
            rtc,
            local_address,
            video_mid,
            channels,
            open_channels: HashSet::new(),
            rpc_backlog: Vec::new(),
            pending_calls: HashMap::new(),
            next_request_id: 1,
            held_keys: HashSet::new(),
            video,
            awaiting_keyframe: true,
            last_keyframe_request: None,
            events,
        };
        tokio::spawn(peer.run(socket, udp, command_receiver));
        Ok((Self { commands }, event_receiver))
    }

    /// Sends a HID report to the target.
    ///
    /// Reports sent before [`SessionEvent::InputReady`] are dropped, as the device would
    /// ignore them.
    pub fn send_hid(&self, message: ClientMessage) {
        self.send(Command::Hid(message));
    }

    /// Calls a JSON-RPC method on the device.
    ///
    /// # Errors
    ///
    /// Returns [`CallError::Rpc`] when the device rejects the call and
    /// [`CallError::SessionClosed`] when the session ends first.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CallError> {
        let (reply, answer) = oneshot::channel();
        self.send(Command::Call {
            method: method.into(),
            params,
            reply,
        });
        answer
            .await
            .map_err(|_| CallError::SessionClosed)?
            .map_err(CallError::Rpc)
    }

    /// Opens a reliable, ordered data channel with `label` on the running session.
    ///
    /// The device decides by the label what the channel is for, such as
    /// `guest-terminal`.
    ///
    /// # Errors
    ///
    /// Returns [`CallError::SessionClosed`] when the session has ended.
    pub async fn open_channel(&self, label: &str) -> Result<DataChannel, CallError> {
        let (reply, channel) = oneshot::channel();
        self.send(Command::OpenChannel {
            label: label.into(),
            reply,
        });
        channel.await.map_err(|_| CallError::SessionClosed)
    }

    /// Asks the device for a keyframe and drops video until it arrives.
    ///
    /// The decoder calls this when it can no longer decode the stream.
    pub fn request_keyframe(&self) {
        self.send(Command::RequestKeyframe);
    }

    /// Ends the session.
    pub fn close(&self) {
        self.send(Command::Close);
    }

    fn send(&self, command: Command) {
        // A closed session has already reported why; commands to it have no effect.
        if self.commands.send(command).is_err() {
            tracing::debug!("command to a closed session ignored");
        }
    }
}

struct Channels {
    rpc: ChannelId,
    hid: ChannelId,
}

struct Peer {
    /// A sender for the handles of opened channels; weak, so the session still ends when
    /// every [`Session`] handle is gone.
    commands: mpsc::WeakUnboundedSender<Command>,
    /// The channels opened with [`Session::open_channel`].
    opened: HashMap<ChannelId, OpenedChannel>,
    rtc: Rtc,
    local_address: SocketAddr,
    video_mid: Mid,
    channels: Channels,
    open_channels: HashSet<ChannelId>,
    rpc_backlog: Vec<String>,
    pending_calls: HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>,
    next_request_id: u64,
    held_keys: HashSet<KeyUsage>,
    video: SyncSender<EncodedFrame>,
    awaiting_keyframe: bool,
    last_keyframe_request: Option<Instant>,
    events: mpsc::UnboundedSender<SessionEvent>,
}

struct OpenedChannel {
    incoming: mpsc::UnboundedSender<ChannelMessage>,
    outbox: VecDeque<Outgoing>,
    budget: Arc<Semaphore>,
    open: bool,
}

impl OpenedChannel {
    /// Tells the handle the channel is gone and wakes any sender waiting for budget.
    fn end(&self) {
        self.budget.close();
        // A handle that is gone needs no notice.
        if self.incoming.send(ChannelMessage::Closed).is_err() {
            tracing::debug!("channel closed after its handle");
        }
    }
}

impl Peer {
    async fn run(
        mut self,
        mut socket: WebSocket,
        udp: UdpSocket,
        mut commands: mpsc::UnboundedReceiver<Command>,
    ) {
        let reason = self.drive(&mut socket, &udp, &mut commands).await;
        tracing::info!(?reason, "session closed");
        if let Err(err) = socket.close(None).await {
            tracing::debug!(%err, "closing signaling failed");
        }
        // Dropping the pending replies fails every outstanding call.
        self.pending_calls.clear();
        for (_, opened) in self.opened.drain() {
            opened.end();
        }
        self.emit(SessionEvent::Closed(reason));
    }

    /// Runs the session until it ends, following str0m's rule that every mutation of the
    /// peer connection is followed by draining its output.
    async fn drive(
        &mut self,
        socket: &mut WebSocket,
        udp: &UdpSocket,
        commands: &mut mpsc::UnboundedReceiver<Command>,
    ) -> CloseReason {
        let mut buffer = vec![0; 2000];
        let mut keep_alive = tokio::time::interval(KEEP_ALIVE_INTERVAL);
        keep_alive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // A pointer move that arrived while collapsing moves, waiting for its turn.
        let mut deferred: Option<Command> = None;
        loop {
            let deadline = match self.drain(udp) {
                Ok(deadline) => deadline,
                Err(reason) => return reason,
            };
            if let Some(command) = deferred.take() {
                if let Err(reason) = self.on_command(command, commands, &mut deferred) {
                    return reason;
                }
                continue;
            }
            let keys_held = !self.held_keys.is_empty();
            tokio::select! {
                received = udp.recv_from(&mut buffer) => {
                    let (length, source) = match received {
                        Ok(received) => received,
                        Err(err) => return CloseReason::Disconnected(err.to_string()),
                    };
                    let Some(contents) = buffer.get(..length) else { continue };
                    let Ok(contents) = contents.try_into() else { continue };
                    let input = Input::Receive(Instant::now(), Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: self.local_address,
                        contents,
                    });
                    if let Err(err) = self.rtc.handle_input(input) {
                        tracing::warn!(%err, "dropped a datagram");
                    }
                }
                () = tokio::time::sleep_until(deadline.into()) => {
                    if let Err(err) = self.rtc.handle_input(Input::Timeout(Instant::now())) {
                        return CloseReason::Disconnected(err.to_string());
                    }
                }
                message = socket.next() => {
                    if let Err(reason) = self.on_signaling(message) {
                        return reason;
                    }
                }
                command = commands.recv() => {
                    let Some(command) = command else { return CloseReason::Closed };
                    if let Err(reason) = self.on_command(command, commands, &mut deferred) {
                        return reason;
                    }
                }
                _ = keep_alive.tick(), if keys_held => {
                    self.write_hid(&ClientMessage::KeypressKeepAlive);
                }
            }
        }
    }

    fn drain(&mut self, udp: &UdpSocket) -> Result<Instant, CloseReason> {
        loop {
            match self.rtc.poll_output() {
                // Queued channel messages go out once nothing else is pending.
                // Writing one changes the peer, whose output is then drained again.
                Ok(Output::Timeout(deadline)) => {
                    if !self.flush() {
                        return Ok(deadline);
                    }
                }
                Ok(Output::Transmit(transmit)) => {
                    if let Err(err) = udp.try_send_to(&transmit.contents, transmit.destination) {
                        tracing::debug!(%err, "dropped an outgoing datagram");
                    }
                }
                Ok(Output::Event(event)) => self.on_event(event)?,
                Err(err) => return Err(CloseReason::Disconnected(err.to_string())),
            }
        }
    }

    fn on_event(&mut self, event: Event) -> Result<(), CloseReason> {
        match event {
            Event::Connected => self.emit(SessionEvent::Connected),
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                return Err(CloseReason::Disconnected("ice disconnected".into()));
            }
            Event::MediaData(media) => self.on_video(media),
            Event::ChannelOpen(id, label) => {
                tracing::debug!(%label, "data channel open");
                self.open_channels.insert(id);
                if let Some(opened) = self.opened.get_mut(&id) {
                    opened.open = true;
                    if opened.incoming.send(ChannelMessage::Open).is_err() {
                        tracing::debug!(%label, "channel opened after its handle was dropped");
                    }
                }
                if id == self.channels.hid {
                    self.write_hid_unchecked(&ClientMessage::Handshake);
                } else if id == self.channels.rpc {
                    for request in std::mem::take(&mut self.rpc_backlog) {
                        self.write_rpc(&request);
                    }
                }
            }
            Event::ChannelData(data) => self.on_channel_data(data),
            Event::ChannelClose(id) => {
                self.open_channels.remove(&id);
                if let Some(opened) = self.opened.remove(&id) {
                    opened.end();
                }
            }
            _ => {}
        }
        Ok(())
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
        let keyframe = media.is_keyframe();
        if !media.contiguous && !keyframe {
            tracing::debug!("video gap; waiting for a keyframe");
            self.awaiting_keyframe = true;
        }
        if self.awaiting_keyframe && !keyframe {
            self.request_keyframe();
            return;
        }
        self.awaiting_keyframe = false;
        let frame = EncodedFrame {
            codec,
            data: media.data,
            keyframe,
            received_at: media.network_time,
        };
        // A decoder that went away takes no more video, which the session does not need
        // to act on: its owner is closing it.
        if let Err(TrySendError::Full(_)) = self.video.try_send(frame) {
            tracing::debug!("decoder behind; waiting for a keyframe");
            self.awaiting_keyframe = true;
            self.request_keyframe();
        }
    }

    fn request_keyframe(&mut self) {
        let now = Instant::now();
        if self
            .last_keyframe_request
            .is_some_and(|last| now.duration_since(last) < KEYFRAME_REQUEST_INTERVAL)
        {
            return;
        }
        let Some(mut writer) = self.rtc.writer(self.video_mid) else {
            return;
        };
        match writer.request_keyframe(None, KeyframeRequestKind::Pli) {
            Ok(()) => self.last_keyframe_request = Some(now),
            Err(err) => tracing::debug!(%err, "keyframe request failed"),
        }
    }

    fn on_channel_data(&mut self, data: ChannelData) {
        if let Some(opened) = self.opened.get(&data.id) {
            let message = if data.binary {
                ChannelMessage::Binary(data.data)
            } else {
                ChannelMessage::Text(String::from_utf8_lossy(&data.data).into_owned())
            };
            if opened.incoming.send(message).is_err() {
                tracing::debug!("message for a dropped channel handle");
            }
        } else if data.id == self.channels.rpc {
            let Ok(text) = std::str::from_utf8(&data.data) else {
                tracing::warn!("rpc message is not utf-8");
                return;
            };
            match Incoming::decode(text) {
                Ok(Incoming::Response { id, outcome }) => {
                    if let Some(reply) = self.pending_calls.remove(&id.0) {
                        // The caller may have stopped waiting; then the answer has no reader.
                        if reply.send(outcome).is_err() {
                            tracing::debug!("rpc answer arrived after its caller left");
                        }
                    }
                }
                Ok(Incoming::Event { method, params }) => {
                    self.emit(SessionEvent::Rpc { method, params });
                }
                Err(err) => tracing::warn!(%err, "ignored rpc message"),
            }
        } else if data.id == self.channels.hid {
            match DeviceMessage::decode(&data.data) {
                Ok(DeviceMessage::Handshake { version }) => {
                    tracing::debug!(version, "hid handshake complete");
                    self.emit(SessionEvent::InputReady);
                }
                Ok(message) => self.emit(SessionEvent::Device(message)),
                Err(err) => tracing::warn!(%err, "ignored hid message"),
            }
        }
    }

    fn on_signaling(
        &mut self,
        message: Option<Result<Message, tungstenite::Error>>,
    ) -> Result<(), CloseReason> {
        let message = match message {
            None => return Err(CloseReason::Disconnected("signaling closed".into())),
            Some(Err(err)) => return Err(CloseReason::Disconnected(err.to_string())),
            Some(Ok(message)) => message,
        };
        match message {
            Message::Text(text) => match DeviceSignal::decode(&text) {
                Ok(DeviceSignal::Candidate(candidate)) => {
                    add_remote_candidate(&mut self.rtc, &candidate.candidate);
                }
                Ok(_) => {}
                Err(err) => tracing::warn!(%err, "ignored signaling message"),
            },
            Message::Close(frame) => {
                // The device closes with 4003 when the login expired.
                let expired = frame.is_some_and(|frame| u16::from(frame.code) == 4003);
                return Err(if expired {
                    CloseReason::SessionExpired
                } else {
                    CloseReason::Disconnected("signaling closed".into())
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn on_command(
        &mut self,
        command: Command,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        deferred: &mut Option<Command>,
    ) -> Result<(), CloseReason> {
        match command {
            Command::Hid(ClientMessage::Pointer { .. }) => {
                // Send only the newest of the moves already queued; any other command
                // ends the run and waits for the next turn.
                let mut newest = command;
                while let Ok(next) = commands.try_recv() {
                    if matches!(next, Command::Hid(ClientMessage::Pointer { .. })) {
                        newest = next;
                    } else {
                        *deferred = Some(next);
                        break;
                    }
                }
                if let Command::Hid(message) = newest {
                    self.write_hid(&message);
                }
            }
            Command::Hid(message) => {
                self.track_held_keys(&message);
                self.write_hid(&message);
            }
            Command::Call {
                method,
                params,
                reply,
            } => {
                let id = self.next_request_id;
                self.next_request_id += 1;
                self.pending_calls.insert(id, reply);
                let request = rpc::encode_request(RequestId(id), &method, &params);
                if self.open_channels.contains(&self.channels.rpc) {
                    self.write_rpc(&request);
                } else {
                    self.rpc_backlog.push(request);
                }
            }
            Command::RequestKeyframe => {
                self.awaiting_keyframe = true;
                self.request_keyframe();
            }
            Command::OpenChannel { label, reply } => {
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
                        outbox: VecDeque::new(),
                        budget: Arc::clone(&budget),
                        open: false,
                    },
                );
                let channel = DataChannel {
                    id,
                    commands,
                    budget,
                    incoming,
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
            Command::CloseChannel(id) => {
                if let Some(opened) = self.opened.remove(&id) {
                    opened.end();
                    self.rtc.direct_api().close_data_channel(id);
                }
            }
            Command::Close => return Err(CloseReason::Closed),
        }
        Ok(())
    }

    /// Tracks the keys the device would auto-release without a keep-alive.
    ///
    /// The firmware auto-releases ordinary keys after 100 ms of silence but never the
    /// modifiers (usages `0xE0` to `0xE7`), so only ordinary keys need the keep-alive.
    fn track_held_keys(&mut self, message: &ClientMessage) {
        match message {
            ClientMessage::Keypress { key, pressed } if !(0xE0..=0xE7).contains(&key.0) => {
                if *pressed {
                    self.held_keys.insert(*key);
                } else {
                    self.held_keys.remove(key);
                }
            }
            ClientMessage::KeyboardReport { keys, .. } => {
                self.held_keys = keys.iter().copied().collect();
            }
            _ => {}
        }
    }

    /// Hands queued messages to SCTP while their channel holds less than
    /// [`CHANNEL_WINDOW_BYTES`] there; returns whether any message was written.
    ///
    /// A message that does not fit waits for the next call, which follows every input.
    fn flush(&mut self) -> bool {
        let mut wrote = false;
        for (&id, opened) in self.opened.iter_mut().filter(|(_, opened)| opened.open) {
            let Some(mut channel) = self.rtc.channel(id) else {
                continue;
            };
            while channel.buffered_amount() < CHANNEL_WINDOW_BYTES {
                let Some(message) = opened.outbox.front() else {
                    break;
                };
                match channel.write(message.binary, &message.data) {
                    // Dropping the message returns its bytes to the sender's budget.
                    Ok(true) => {
                        drop(opened.outbox.pop_front());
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
        wrote
    }

    fn write_hid(&mut self, message: &ClientMessage) {
        if self.open_channels.contains(&self.channels.hid) {
            self.write_hid_unchecked(message);
        }
    }

    fn write_hid_unchecked(&mut self, message: &ClientMessage) {
        let Some(mut channel) = self.rtc.channel(self.channels.hid) else {
            return;
        };
        match channel.write(true, &message.encode()) {
            Ok(true) => {}
            Ok(false) => tracing::warn!(?message, "hid channel full; report dropped"),
            Err(err) => tracing::warn!(%err, "hid write failed"),
        }
    }

    fn write_rpc(&mut self, request: &str) {
        let Some(mut channel) = self.rtc.channel(self.channels.rpc) else {
            return;
        };
        match channel.write(false, request.as_bytes()) {
            Ok(true) => {}
            Ok(false) => tracing::warn!("rpc channel full; request dropped"),
            Err(err) => tracing::warn!(%err, "rpc write failed"),
        }
    }

    fn emit(&self, event: SessionEvent) {
        // Without a listener the events have nowhere to go, which ends nothing.
        if self.events.send(event).is_err() {
            tracing::debug!("session event without a listener");
        }
    }
}

async fn next_signal(socket: &mut WebSocket) -> Result<DeviceSignal, ConnectError> {
    loop {
        let message = tokio::time::timeout(SIGNALING_TIMEOUT, socket.next())
            .await
            .map_err(|_| ConnectError::Timeout)?;
        match message {
            Some(Ok(Message::Text(text))) => return Ok(DeviceSignal::decode(&text)?),
            Some(Ok(Message::Close(_))) | None => return Err(ConnectError::SignalingClosed),
            Some(Ok(_)) => {}
            Some(Err(err)) => return Err(err.into()),
        }
    }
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

async fn resolve(address: &str) -> Result<IpAddr, ConnectError> {
    let with_port = if address.contains(':') {
        address.to_owned()
    } else {
        format!("{address}:80")
    };
    let resolved = tokio::net::lookup_host(&with_port)
        .await
        .map_err(|source| ConnectError::Resolve {
            address: address.into(),
            source,
        })?
        .next();
    resolved
        .map(|socket_address| socket_address.ip())
        .ok_or_else(|| ConnectError::Resolve {
            address: address.into(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "no addresses"),
        })
}

/// Returns the local address the operating system routes to `device`.
///
/// Connecting a UDP socket sends nothing; it only selects the route.
fn route_to(device: IpAddr) -> std::io::Result<IpAddr> {
    let probe = std::net::UdpSocket::bind(SocketAddr::new(unspecified(device), 0))?;
    probe.connect(SocketAddr::new(device, 9))?;
    Ok(probe.local_addr()?.ip())
}

fn unspecified(like: IpAddr) -> IpAddr {
    match like {
        IpAddr::V4(_) => IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
    }
}
