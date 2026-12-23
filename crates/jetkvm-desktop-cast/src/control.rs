//! The control channel: the TV reports lost pictures over it, and either side ends the stream.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use rusty_enet::{Event, HostSettings, MTU_MAX, Packet, PacketReceived, PeerID};
use tokio::net::UdpSocket;
use tokio::sync::watch;

use crate::host::{Host, Stream};
use crate::{CONTROL_PORT, FAREWELL};

/// How often the channel's own timers run, such as those of lost packets.
const TICK: Duration = Duration::from_millis(20);
/// How long a TV may take to connect after its stream started.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const HEADER: usize = 8;
const TAG: usize = 16;

/// The type of an encrypted message, and those of the messages inside.
const ENCRYPTED: u16 = 0x0001;
const TERMINATION: u16 = 0x0109;
const INVALIDATE_REFERENCES: u16 = 0x0301;
const REQUEST_KEYFRAME: u16 = 0x0302;
/// The reason of a termination that is no failure.
const ENDED: u32 = 0x8003_0023;

/// A tokio socket as ENet uses one: without ever waiting.
struct Socket(Arc<UdpSocket>);

impl rusty_enet::Socket for Socket {
    type Address = SocketAddr;
    type Error = std::io::Error;

    fn send(&mut self, address: SocketAddr, buffer: &[u8]) -> std::io::Result<usize> {
        match self.0.try_send_to(buffer, address) {
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(0),
            sent => sent,
        }
    }

    fn receive(
        &mut self,
        buffer: &mut [u8; MTU_MAX],
    ) -> std::io::Result<Option<(SocketAddr, PacketReceived)>> {
        match self.0.try_recv_from(buffer) {
            Ok((length, from)) => Ok(Some((from, PacketReceived::Complete(length)))),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// Encrypts and decrypts the messages of a stream.
struct Cipher {
    key: LessSafeKey,
    /// The number of the next message to the TV.
    sequence: u32,
}

impl Cipher {
    fn new(key: &[u8; 16]) -> Option<Self> {
        let key = UnboundKey::new(&AES_128_GCM, key).ok()?;
        Some(Self {
            key: LessSafeKey::new(key),
            sequence: 0,
        })
    }

    /// Returns the type of the message in `packet`, if the stream's TV sent it.
    fn open(&self, packet: &[u8]) -> Option<u16> {
        let (header, sealed) = packet.split_at_checked(HEADER)?;
        let &[kind_low, kind_high, _, _, s0, s1, s2, s3] = header else {
            return None;
        };
        if u16::from_le_bytes([kind_low, kind_high]) != ENCRYPTED {
            return None;
        }
        let (tag, message) = sealed.split_at_checked(TAG)?;
        let mut message = [message, tag].concat();
        let nonce = nonce(u32::from_le_bytes([s0, s1, s2, s3]), b'C');
        let message = self.key.open_in_place(nonce, Aad::empty(), &mut message);
        message.ok()?.first_chunk().copied().map(u16::from_le_bytes)
    }

    fn seal(&mut self, kind: u16, payload: &[u8]) -> Option<Vec<u8>> {
        let length = u16::try_from(payload.len()).ok()?;
        let mut message = [&kind.to_le_bytes(), &length.to_le_bytes(), payload].concat();
        let sequence = self.sequence;
        self.sequence += 1;
        let tag = self
            .key
            .seal_in_place_separate_tag(nonce(sequence, b'H'), Aad::empty(), &mut message)
            .ok()?;
        let length = u16::try_from(4 + TAG + message.len()).ok()?;
        Some(
            [
                &ENCRYPTED.to_le_bytes(),
                &length.to_le_bytes(),
                sequence.to_le_bytes().as_slice(),
                tag.as_ref(),
                &message,
            ]
            .concat(),
        )
    }
}

/// The nonce of a message, which the side that sends it is a part of.
fn nonce(sequence: u32, side: u8) -> Nonce {
    let [a, b, c, d] = sequence.to_le_bytes();
    Nonce::assume_unique_for_key([a, b, c, d, 0, 0, 0, 0, 0, 0, side, b'C'])
}

/// What the TV tells.
enum Message {
    /// It needs a picture it can start at.
    Refresh,
    /// It has left.
    Left,
}

/// The control channel of one stream.
struct Channel {
    stream: Arc<Stream>,
    cipher: Cipher,
    socket: Arc<UdpSocket>,
    enet: rusty_enet::Host<Socket>,
    /// The stream's TV, once it has connected.
    tv: Option<PeerID>,
}

impl Channel {
    async fn open(stream: Arc<Stream>) -> Option<Self> {
        let socket = Arc::new(stream.bind(CONTROL_PORT).await?);
        let settings = HostSettings {
            // Whoever else connects takes a place for a moment too.
            peer_limit: 4,
            channel_limit: 48,
            ..HostSettings::default()
        };
        let enet = rusty_enet::Host::new(Socket(Arc::clone(&socket)), settings)
            .inspect_err(|err| tracing::error!(?err, "the TV's control channel cannot start"))
            .ok()?;
        Some(Self {
            cipher: Cipher::new(&stream.launch.key)?,
            stream,
            socket,
            enet,
            tv: None,
        })
    }

    /// Waits for what the TV tells next.
    async fn next(&mut self) -> Message {
        loop {
            if let Some(message) = self.arrived() {
                return message;
            }
            tokio::select! {
                readable = self.socket.readable() => {
                    if let Err(err) = readable {
                        tracing::debug!(%err, "the TV's control channel failed");
                    }
                }
                () = tokio::time::sleep(TICK) => {}
            }
        }
    }

    /// Handles what has arrived, up to something the TV tells.
    fn arrived(&mut self) -> Option<Message> {
        let launch = &self.stream.launch;
        loop {
            let event = self
                .enet
                .service()
                // The error of an earlier datagram, such as to a TV that is gone.
                .inspect_err(|err| tracing::debug!(%err, "the TV's control channel failed"))
                .ok()??;
            match event {
                Event::Connect { peer, data } => {
                    let from = peer.address().map(|address| address.ip());
                    if data == launch.connect && from == Some(launch.tv) {
                        self.tv = Some(peer.id());
                    } else {
                        tracing::debug!("refused a control connection that is not the TV's");
                        peer.disconnect_now(0);
                    }
                }
                Event::Disconnect { peer, .. } => {
                    if self.tv.take_if(|tv| *tv == peer.id()).is_some() {
                        return Some(Message::Left);
                    }
                }
                Event::Receive { peer, packet, .. } => {
                    if self.tv == Some(peer.id())
                        && let Some(REQUEST_KEYFRAME | INVALIDATE_REFERENCES) =
                            self.cipher.open(packet.data())
                    {
                        return Some(Message::Refresh);
                    }
                }
            }
        }
    }

    /// Tells the TV that the stream ended, and gives it a moment to hear that.
    async fn end(mut self) {
        let Some(tv) = self.tv else {
            return;
        };
        let message = self.cipher.seal(TERMINATION, &ENDED.to_be_bytes());
        let tv = self.enet.peer_mut(tv);
        let sent = message.map(|message| tv.send(0, &Packet::reliable(message)));
        tracing::debug!(?sent, "told the TV that its stream ended");
        tv.disconnect_later(0);
        let left = async { while !matches!(self.next().await, Message::Left) {} };
        if tokio::time::timeout(FAREWELL, left).await.is_err() {
            tracing::debug!("the TV did not answer the end of its stream");
        }
    }
}

/// Serves the control channel of each stream until it is dropped.
pub(crate) async fn serve(host: Arc<Host>) {
    let mut streams = host.stream();
    loop {
        let stream = streams.borrow_and_update().clone();
        let channel = match stream {
            Some(stream) => Channel::open(stream).await,
            None => None,
        };
        if let Some(mut channel) = channel {
            serve_stream(&host, &mut channel, &mut streams).await;
            channel.end().await;
        } else {
            host.end_stream();
            if streams.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Serves the channel until the TV has another stream, or none.
async fn serve_stream(
    host: &Host,
    channel: &mut Channel,
    streams: &mut watch::Receiver<Option<Arc<Stream>>>,
) {
    let mut unconnected = std::pin::pin!(tokio::time::sleep(CONNECT_TIMEOUT));
    loop {
        let connected = channel.tv.is_some();
        let message = tokio::select! {
            // What the TV of an earlier stream does must not end the next one.
            biased;
            _ = streams.changed() => return,
            message = channel.next() => message,
            () = &mut unconnected, if !connected => {
                tracing::warn!("the TV set up a stream and never connected");
                Message::Left
            }
        };
        match message {
            Message::Refresh => host.refresh.notify_one(),
            Message::Left => {
                host.end_stream();
                return;
            }
        }
    }
}
