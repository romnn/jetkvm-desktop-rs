//! One session with a viewer: signaling, WebRTC and the channels in it.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use color_eyre::eyre::{self, OptionExt as _};
use futures_util::{SinkExt as _, StreamExt as _};
use jetkvm_desktop_pairing::PublicKey;
use jetkvm_desktop_pairing::service::Offer;
use parking_lot::Mutex;
use serde_json::{Value, json};
use str0m::change::SdpOffer;
use str0m::channel::{ChannelData, ChannelId};
use str0m::crypto::dtls::SrtpProfile;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{Frequency, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Input, Output, Rtc};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::header::COOKIE;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};

use crate::DeviceOptions;
use crate::computer::{Gate, Refusal};
use crate::encryption::Encryption;
use crate::hid::{HANDSHAKE, HidInput};
use crate::login::Lock;
use crate::viewer::{Call, Command, Event, FILE_CHANNEL, VideoFrame, Viewer, VoicePacket};

/// The WebSocket close code of a login that expired.
const LOGIN_EXPIRED: u16 = 4003;

/// The WebSocket close code for a viewer that another one overtook.
const TAKEN_OVER: u16 = 4409;

/// How long a viewer that was taken over has to leave.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);

/// The rate of the samples in a voice, which is not the one that RTP counts G.722 in.
fn voice_rate(codec: Codec) -> Frequency {
    match codec {
        Codec::G722 => Frequency::SIXTEEN_KHZ,
        _ => Frequency::FORTY_EIGHT_KHZ,
    }
}

/// The place of the one viewer a device has.
#[derive(Debug)]
pub(crate) struct Seat {
    taken: Mutex<Option<Taken>>,
    entered: mpsc::UnboundedSender<Viewer>,
    /// What a computer checks before a session.
    pub(crate) gate: Option<Gate>,
    version: String,
    overtakes: bool,
    takes_aes_256: bool,
}

impl Seat {
    pub(crate) fn new(entered: mpsc::UnboundedSender<Viewer>, options: &DeviceOptions) -> Self {
        Self {
            taken: Mutex::default(),
            entered,
            gate: options.computer.clone().map(Gate::new),
            version: options.version.clone(),
            overtakes: options.overtakes,
            takes_aes_256: options.takes_aes_256,
        }
    }

    /// Returns whoever has the seat of a computer, unless this `offer` gets it.
    fn occupant(&self, offer: &Offer) -> Option<PublicKey> {
        let taken = self.taken.lock();
        let Taken { commands, viewer } = taken.as_ref()?;
        let viewer = (*viewer)?;
        (!commands.is_closed() && !offer.may_replace(&viewer)).then_some(viewer)
    }

    /// Gives the seat to a new viewer, whose key a computer knows, and sends the one before it away.
    fn take(&self, viewer: Option<PublicKey>) -> Link {
        let (events_out, events) = mpsc::unbounded_channel();
        let (commands, commands_in) = mpsc::unbounded_channel();
        // Held to the end, so that viewers are handed out in the order they took over.
        let mut taken = self.taken.lock();
        let before = taken.replace(Taken {
            commands: commands.clone(),
            viewer,
        });
        // One that has already left, or whose device was dropped, needs no word.
        let by = viewer.and_then(|viewer| Some(self.gate.as_ref()?.name_of(&viewer)));
        if let Some(Taken { commands, .. }) = before
            && commands.send(Command::TakeOver(by)).is_err()
        {
            tracing::debug!("the viewer before has already left");
        }
        let encryption = Arc::default();
        let viewer = Viewer {
            events,
            commands: commands.clone(),
            encryption: Arc::clone(&encryption),
        };
        if self.entered.send(viewer).is_err() {
            tracing::debug!("the device was dropped");
        }
        Link {
            events: events_out,
            commands: commands_in,
            answers: commands,
            encryption,
        }
    }
}

/// Who has the seat.
#[derive(Debug)]
struct Taken {
    commands: mpsc::UnboundedSender<Command>,
    /// Its key, which only a computer knows.
    viewer: Option<PublicKey>,
}

/// The session's ends of the channels to its [`Viewer`].
struct Link {
    events: mpsc::UnboundedSender<Event>,
    commands: mpsc::UnboundedReceiver<Command>,
    /// For the answers of the calls.
    answers: mpsc::UnboundedSender<Command>,
    encryption: Arc<OnceLock<Encryption>>,
}

/// Lets a viewer in and serves its session until one of them ends it.
pub(crate) async fn serve(stream: TcpStream, lock: Arc<Lock>, seat: &Seat) -> eyre::Result<()> {
    // A listener for IPv6 can give an IPv4 address in IPv6 form, which no candidate has.
    let udp = UdpSocket::bind((stream.local_addr()?.ip().to_canonical(), 0)).await?;
    let upgraded = tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response| {
        admit(&lock, request, response)
    })
    .await;
    let mut signaling = match upgraded {
        Ok(signaling) => signaling,
        Err(tungstenite::Error::Http(_)) => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let (offer, checked) = if let Some(gate) = &seat.gate {
        match gate.admit(&mut signaling, &seat.version).await? {
            Some(Ok(offer)) => (SdpOffer::from_sdp_string(offer.sdp())?, Some(offer)),
            Some(Err(Refusal { code, reason })) => return close(signaling, code, reason).await,
            None => return Ok(()),
        }
    } else {
        let metadata = json!({"deviceVersion": seat.version});
        let metadata = json!({"type": "device-metadata", "data": metadata});
        signaling.send(Message::text(metadata.to_string())).await?;
        let offer = loop {
            match signaling.next().await {
                Some(Ok(Message::Text(signal))) => match Signal::decode(&signal)? {
                    Signal::Offer(offer) => break offer,
                    Signal::Candidate(_) | Signal::Other => {}
                },
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return Ok(()),
            }
        };
        (offer, None)
    };
    if seat.overtakes {
        return close(signaling, TAKEN_OVER.into(), String::new()).await;
    }
    let viewer = checked.as_ref().map(Offer::viewer);
    let checked = match (checked, &seat.gate) {
        (Some(offer), Some(gate)) => match seat.occupant(&offer) {
            Some(occupant) => {
                let answer = offer.occupied(gate.name_of(&occupant), occupant);
                signaling.send(Message::text(answer)).await?;
                return close(signaling, CloseCode::Normal, String::new()).await;
            }
            None => Some(offer),
        },
        _ => None,
    };
    // OS Services takes the cheapest one for a computer that it can, and the firmware leaves the choice to the
    // viewer.
    let mut srtp_profiles = match seat.gate {
        Some(_) => vec![SrtpProfile::AEAD_AES_128_GCM, SrtpProfile::AEAD_AES_256_GCM],
        None => SrtpProfile::ALL.to_vec(),
    };
    srtp_profiles.retain(|profile| seat.takes_aes_256 || *profile != SrtpProfile::AEAD_AES_256_GCM);
    let mut rtc = Box::new(
        Rtc::builder()
            .set_srtp_profiles(&srtp_profiles)
            // A viewer hears of it this often even while it sends no video, as from OS Services.
            .set_rtcp_report_interval_video(Duration::from_millis(250))
            .clear_codecs()
            .enable_h264(true)
            .enable_h265(true)
            .enable_g722(seat.gate.is_none(), false)
            .enable_opus(seat.gate.is_some(), true)
            .build(Instant::now()),
    );
    rtc.add_local_candidate(Candidate::host(udp.local_addr()?, "udp")?);
    let answer = rtc.sdp_api().accept_offer(offer)?.to_sdp_string();
    let answer = if let Some(offer) = checked {
        offer.answer(&answer)
    } else {
        let answer = json!({"type": "answer", "sdp": answer}).to_string();
        json!({"type": "answer", "data": BASE64.encode(answer)}).to_string()
    };
    signaling.send(Message::text(answer)).await?;

    let session = Session {
        local: udp.local_addr()?,
        udp,
        rtc,
        signaling,
        lock,
        link: seat.take(viewer),
        video: None,
        pictures: VecDeque::new(),
        connected: false,
        rpc: Channel::default(),
        hid: Channel::default(),
        terminal: Channel::default(),
        file: Channel::default(),
        incomplete: None,
        handshake: None,
        leave_by: None,
    };
    session.run().await
}

/// Closes `signaling` with this code and reason.
async fn close(
    mut signaling: WebSocketStream<TcpStream>,
    code: CloseCode,
    reason: String,
) -> eyre::Result<()> {
    let reason = reason.into();
    signaling.close(Some(CloseFrame { code, reason })).await?;
    Ok(())
}

/// Answers the upgrade to the signaling WebSocket.
fn admit(lock: &Lock, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
    let cookie = request.headers().get(COOKIE);
    let status = if request.uri().path() != "/webrtc/signaling/client" {
        StatusCode::NOT_FOUND
    } else if !lock.admits(cookie.map(HeaderValue::as_bytes)) {
        StatusCode::UNAUTHORIZED
    } else {
        return Ok(response);
    };
    let mut refusal = ErrorResponse::new(None);
    *refusal.status_mut() = status;
    Err(refusal)
}

/// A message of the viewer on the signaling WebSocket.
enum Signal {
    Offer(SdpOffer),
    Candidate(Candidate),
    Other,
}

impl Signal {
    fn decode(signal: &str) -> eyre::Result<Self> {
        let signal: Value = serde_json::from_str(signal)?;
        if let Some(offer) = signal.pointer("/data/sd").and_then(Value::as_str) {
            let offer: Value = serde_json::from_slice(&BASE64.decode(offer)?)?;
            let sdp = offer.get("sdp").and_then(Value::as_str);
            let sdp = sdp.ok_or_eyre("the offer has no sdp")?;
            // The firmware answers with `setup:active`, which makes the viewer the DTLS server.
            // str0m does so only for an offer that leaves it no choice.
            let sdp = sdp.replace("a=setup:actpass", "a=setup:passive");
            return Ok(Self::Offer(SdpOffer::from_sdp_string(&sdp)?));
        }
        let candidate = signal.pointer("/data/candidate").and_then(Value::as_str);
        // An empty candidate says that no more follow.
        match candidate.filter(|candidate| !candidate.is_empty()) {
            Some(candidate) => Ok(Self::Candidate(Candidate::from_sdp_string(candidate)?)),
            None => Ok(Self::Other),
        }
    }
}

/// A data channel, and what waits until it is open.
#[derive(Default)]
struct Channel {
    id: Option<ChannelId>,
    waiting: VecDeque<Vec<u8>>,
}

/// Whether `datagram` is the last packet of the picture with this RTP time, sent for the first time
/// or again.
fn ends_picture(datagram: &[u8], rtp_time: [u8; 4]) -> bool {
    // The header of RTP is not encrypted: the first bit of its second byte marks the last packet of
    // a picture, and the time is in the bytes 4 to 7.
    let marked = datagram.get(1).is_some_and(|byte| byte & 0x80 != 0);
    marked && datagram.get(4..8) == Some(&rtp_time)
}

struct Session {
    local: SocketAddr,
    udp: UdpSocket,
    rtc: Box<Rtc>,
    signaling: WebSocketStream<TcpStream>,
    lock: Arc<Lock>,
    link: Link,
    video: Option<Mid>,
    /// Pictures to send, once connected.
    pictures: VecDeque<VideoFrame>,
    connected: bool,
    rpc: Channel,
    /// Open once the viewer's handshake arrived.
    hid: Channel,
    terminal: Channel,
    /// The channel of the file that is dropped, or was last.
    file: Channel,
    /// The RTP time of the picture whose last packet never arrives, as its packets have it.
    incomplete: Option<[u8; 4]>,
    /// The channel the handshake has to come on.
    handshake: Option<ChannelId>,
    /// When the session ends even if the viewer has not left.
    leave_by: Option<Instant>,
}

impl Session {
    async fn run(mut self) -> eyre::Result<()> {
        let mut buffer = vec![0; 2000];
        loop {
            let wake = self.flush().await?;
            if !self.rtc.is_alive() || self.leave_by.is_some_and(|by| Instant::now() >= by) {
                return Ok(());
            }
            let wake = self.leave_by.map_or(wake, |by| wake.min(by));
            tokio::select! {
                () = tokio::time::sleep_until(wake.into()) => {
                    self.rtc.handle_input(Input::Timeout(Instant::now()))?;
                }
                received = self.udp.recv_from(&mut buffer) => {
                    let (length, source) = received?;
                    self.receive(buffer.get(..length).unwrap_or_default(), source)?;
                }
                Some(command) = self.link.commands.recv() => match command {
                    Command::Rpc(text) => self.rpc.waiting.push_back(text.into_bytes()),
                    Command::Hid(message) => self.hid.waiting.push_back(message),
                    Command::Terminal(output) => self.terminal.waiting.push_back(output),
                    Command::File(text) => self.file.waiting.push_back(text.into_bytes()),
                    Command::Video(picture) => self.pictures.push_back(picture),
                    Command::TakeOver(by) => {
                        let by = by.map(|by| json!({"by": by.as_str()}));
                        let notification = json!({
                            "jsonrpc": "2.0",
                            "method": "otherSessionConnected",
                            "params": by,
                        });
                        self.rpc.waiting.push_back(notification.to_string().into_bytes());
                        self.leave_by = Some(Instant::now() + LEAVE_TIMEOUT);
                    }
                    Command::FallSilent => return std::future::pending().await,
                    Command::ExpireLogin => {
                        self.lock.expire();
                        return close(self.signaling, LOGIN_EXPIRED.into(), String::new()).await;
                    }
                    Command::Fail(reason) => return close(self.signaling, CloseCode::Error, reason).await,
                },
                message = self.signaling.next() => match message {
                    Some(Ok(Message::Text(signal))) => {
                        if let Signal::Candidate(candidate) = Signal::decode(&signal)? {
                            self.rtc.add_remote_candidate(candidate);
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => {
                        // The viewer's last input can have arrived together with its leaving.
                        while let Ok((length, source)) = self.udp.try_recv_from(&mut buffer) {
                            self.receive(buffer.get(..length).unwrap_or_default(), source)?;
                            self.flush().await?;
                        }
                        return Ok(());
                    }
                    Some(Ok(_)) => {}
                },
            }
        }
    }

    fn receive(&mut self, packet: &[u8], source: SocketAddr) -> eyre::Result<()> {
        self.look_for_encryption(packet);
        let packet = Receive {
            proto: Protocol::Udp,
            source,
            destination: self.local,
            contents: packet.try_into()?,
        };
        self.rtc
            .handle_input(Input::Receive(Instant::now(), packet))?;
        Ok(())
    }

    /// Remembers what a `ServerHello` in `packet` says, whichever of the two sides is the server.
    fn look_for_encryption(&self, packet: &[u8]) {
        if let Some(encryption) = Encryption::of_server_hello(packet) {
            self.link.encryption.get_or_init(|| encryption);
        }
    }

    /// Sends everything that can go out, and returns when to look again.
    async fn flush(&mut self) -> eyre::Result<Instant> {
        loop {
            let wake = loop {
                match self.rtc.poll_output()? {
                    Output::Timeout(wake) => break wake,
                    Output::Transmit(packet) => {
                        self.look_for_encryption(&packet.contents);
                        let incomplete = self.incomplete;
                        if !incomplete.is_some_and(|time| ends_picture(&packet.contents, time)) {
                            self.udp
                                .send_to(&packet.contents, packet.destination)
                                .await?;
                        }
                    }
                    Output::Event(event) => self.on_event(event),
                }
            };
            // Each write needs a round of output before the next one.
            let wrote = write(&mut self.rtc, &mut self.rpc, false)?
                || write(&mut self.rtc, &mut self.hid, true)?
                || write(&mut self.rtc, &mut self.terminal, true)?
                || write(&mut self.rtc, &mut self.file, false)?
                || self.write_picture()?;
            if !wrote {
                return Ok(wake);
            }
        }
    }

    /// Writes the first picture that waits, or returns `false` when there is none to write.
    fn write_picture(&mut self) -> eyre::Result<bool> {
        if !self.connected {
            return Ok(false);
        }
        let Some(picture) = self.pictures.pop_front() else {
            return Ok(false);
        };
        let writer = self.video.and_then(|video| self.rtc.writer(video));
        let writer = writer.and_then(|writer| {
            let h265 = |params: &&PayloadParams| params.spec().codec == Codec::H265;
            let payload_type = writer.payload_params().find(h265)?.pt();
            Some((writer, payload_type))
        });
        if let Some((writer, payload_type)) = writer {
            if picture.loses_last_packet {
                // RTP has room for the low half of the time.
                let [_, _, _, _, low @ ..] = picture.time_90khz.to_be_bytes();
                self.incomplete = Some(low);
            }
            let time = MediaTime::from_90khz(picture.time_90khz);
            writer.write(payload_type, Instant::now(), time, picture.data)?;
        } else {
            tracing::debug!("the viewer takes no H.265");
        }
        Ok(true)
    }

    fn on_event(&mut self, event: str0m::Event) {
        match event {
            str0m::Event::Connected => self.connected = true,
            str0m::Event::MediaAdded(media) if media.kind == MediaKind::Video => {
                self.video = Some(media.mid);
            }
            str0m::Event::KeyframeRequest(_) => self.tell(Event::KeyframeRequest),
            str0m::Event::MediaData(voice) => {
                let time = voice.time.rebase(voice_rate(voice.params.spec().codec));
                self.tell(Event::Voice(VoicePacket {
                    // spellcheck:ignore-next-line
                    position: time.numer(),
                    data: voice.data,
                }));
            }
            str0m::Event::ChannelOpen(id, label) => match label.as_str() {
                "rpc" => self.rpc.id = Some(id),
                "hidrpc" => self.handshake = Some(id),
                "guest-terminal" => self.terminal.id = Some(id),
                FILE_CHANNEL => self.file.id = Some(id),
                _ => {}
            },
            str0m::Event::ChannelData(data) => self.on_message(&data),
            _ => {}
        }
    }

    fn on_message(&mut self, message: &ChannelData) {
        if self.rpc.id == Some(message.id) {
            if let Some(call) = Call::decode(&message.data, &self.link.answers) {
                self.tell(Event::Call(call));
            } else {
                tracing::warn!("a message on the rpc channel is no call");
            }
        } else if self.hid.id == Some(message.id) {
            self.tell(Event::Input(HidInput::decode(&message.data)));
        } else if self.terminal.id == Some(message.id) {
            let data = message.data.clone();
            self.tell(if message.binary {
                Event::TerminalInput(data)
            } else {
                Event::TerminalText(data)
            });
        } else if self.file.id == Some(message.id) && message.binary {
            self.tell(Event::FileData(message.data.clone()));
        } else if self.handshake == Some(message.id) && message.binary && message.data == HANDSHAKE
        {
            self.hid.id = Some(message.id);
            self.hid.waiting.push_front(HANDSHAKE.into());
            self.tell(Event::Ready);
        }
    }

    fn tell(&self, event: Event) {
        if self.link.events.send(event).is_err() {
            tracing::debug!("the viewer's handle was dropped");
        }
    }
}

/// Writes the first message that waits for the channel, if it is open.
fn write(rtc: &mut Rtc, channel: &mut Channel, binary: bool) -> eyre::Result<bool> {
    let Some(mut open) = channel.id.and_then(|id| rtc.channel(id)) else {
        return Ok(false);
    };
    let Some(message) = channel.waiting.front() else {
        return Ok(false);
    };
    // A full channel takes it once the viewer acknowledged some of what is on its way.
    let written = open.write(binary, message)?;
    if written {
        channel.waiting.pop_front();
    }
    Ok(written)
}
