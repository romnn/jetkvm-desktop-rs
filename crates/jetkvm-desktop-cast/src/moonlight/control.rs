//! The control channel of a stream: the TV reports lost pictures over it, and either side ends
//! the stream.
//!
//! ENet gets to see only what came from the address of the stream's TV, so no other machine
//! gets a place in the channel.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use rusty_enet::{Event, HostSettings, MTU_MAX, Packet, PacketReceived, PeerID};
use tokio::net::UdpSocket;
use tokio::sync::Notify;

use crate::FAREWELL;
use crate::moonlight::host::Launch;

/// How often the channel's own timers run, such as those of lost packets.
const TICK: Duration = Duration::from_millis(20);
/// How long a TV may take to connect after its stream started.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The most bytes of a message, and of all that wait; those of a TV are far smaller.
const MESSAGES: usize = 64 * 1024;

const HEADER: usize = 8;
const TAG: usize = 16;

/// The type of an encrypted message, and those of the messages inside.
const ENCRYPTED: u16 = 0x0001;
const TERMINATION: u16 = 0x0109;
const INVALIDATE_REFERENCES: u16 = 0x0301;
const REQUEST_KEYFRAME: u16 = 0x0302;
/// The reason of a termination that is no failure.
const ENDED: u32 = 0x8003_0023;

/// The sides of the channel, as the nonce of a message names them.
const HOST: u8 = b'H';
const CLIENT: u8 = b'C';

/// A tokio socket as ENet uses one: without ever waiting, and for the stream's TV alone.
struct Socket {
    port: Arc<UdpSocket>,
    tv: IpAddr,
}

impl rusty_enet::Socket for Socket {
    type Address = SocketAddr;
    type Error = std::io::Error;

    fn send(&mut self, address: SocketAddr, buffer: &[u8]) -> std::io::Result<usize> {
        match self.port.try_send_to(buffer, address) {
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(0),
            sent => sent,
        }
    }

    fn receive(
        &mut self,
        buffer: &mut [u8; MTU_MAX],
    ) -> std::io::Result<Option<(SocketAddr, PacketReceived)>> {
        match self.port.try_recv_from(buffer) {
            Ok((length, from)) if from.ip() == self.tv => {
                Ok(Some((from, PacketReceived::Complete(length))))
            }
            // Somebody else's datagram ends this turn of ENet, as an empty port does.
            Ok(_) => Ok(None),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// What a message of the TV is.
struct Opened {
    /// The number the TV gave it, which grows from message to message.
    sequence: u32,
    kind: u16,
}

/// Encrypts and decrypts the messages of a stream.
struct Cipher(LessSafeKey);

impl Cipher {
    fn new(key: &[u8; 16]) -> Option<Self> {
        let key = UnboundKey::new(&AES_128_GCM, key).ok()?;
        Some(Self(LessSafeKey::new(key)))
    }

    /// Returns what the message in `packet` is, if the stream's TV sent it.
    fn open(&self, packet: &[u8]) -> Option<Opened> {
        let (header, sealed) = packet.split_at_checked(HEADER)?;
        let &[kind_low, kind_high, _, _, s0, s1, s2, s3] = header else {
            return None;
        };
        if u16::from_le_bytes([kind_low, kind_high]) != ENCRYPTED {
            return None;
        }
        let sequence = u32::from_le_bytes([s0, s1, s2, s3]);
        let (tag, message) = sealed.split_at_checked(TAG)?;
        let mut message = [message, tag].concat();
        let message = self
            .0
            .open_in_place(nonce(sequence, CLIENT), Aad::empty(), &mut message);
        let kind = message
            .ok()?
            .first_chunk()
            .copied()
            .map(u16::from_le_bytes)?;
        Some(Opened { sequence, kind })
    }

    /// Encrypts the message that `side` numbers `sequence`, which no other of its messages may
    /// be.
    fn seal(&self, side: u8, sequence: u32, kind: u16, payload: &[u8]) -> Option<Vec<u8>> {
        let length = u16::try_from(payload.len()).ok()?;
        let mut message = [&kind.to_le_bytes(), &length.to_le_bytes(), payload].concat();
        let tag = self
            .0
            .seal_in_place_separate_tag(nonce(sequence, side), Aad::empty(), &mut message)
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
#[derive(Debug, PartialEq, Eq)]
enum Message {
    /// It has connected.
    Joined,
    /// It needs a picture it can start at.
    Refresh,
    /// It has left.
    Left,
}

/// The control channel of one stream.
pub(crate) struct Channel {
    /// What the stream's TV connects with.
    connect: u32,
    cipher: Cipher,
    port: Arc<UdpSocket>,
    enet: rusty_enet::Host<Socket>,
    /// The stream's TV, once it has connected.
    tv: Option<PeerID>,
    /// The number of the newest message that asked for a picture to start at.
    asked: Option<u32>,
}

impl Channel {
    /// Starts the channel of the stream of `launch` on `port`, or returns `None` when that
    /// fails.
    pub(crate) fn new(port: UdpSocket, launch: &Launch) -> Option<Self> {
        let port = Arc::new(port);
        let socket = Socket {
            port: Arc::clone(&port),
            tv: launch.tv,
        };
        let started = tokio::time::Instant::now();
        let settings = HostSettings {
            // Whoever else connects from the TV's address takes a place for a moment too.
            peer_limit: 4,
            channel_limit: 48,
            // The clock of the computer may be set, which is no time that passed.
            time: Box::new(move || started.elapsed()),
            ..HostSettings::default()
        };
        let mut enet = rusty_enet::Host::new(socket, settings)
            .inspect_err(|err| tracing::error!(?err, "the TV's control channel cannot start"))
            .ok()?;
        enet.set_maximum_packet_size(MESSAGES).ok()?;
        enet.set_maximum_waiting_data(MESSAGES).ok()?;
        Some(Self {
            connect: launch.connect,
            cipher: Cipher::new(&launch.key)?,
            port,
            enet,
            tv: None,
            asked: None,
        })
    }

    /// Waits for what the TV tells next.
    async fn next(&mut self) -> Message {
        loop {
            if let Some(message) = self.arrived() {
                return message;
            }
            tokio::select! {
                readable = self.port.readable() => {
                    if let Err(err) = readable {
                        tracing::debug!(%err, "the TV's control channel failed");
                    }
                }
                () = tokio::time::sleep(TICK) => {}
            }
            // A turn of ENet reads only so much, and whatever else the thread has to do comes
            // before the next one, however many datagrams wait.
            tokio::task::yield_now().await;
        }
    }

    /// Gives ENet its turns until the TV tells something, or nothing is left to handle.
    fn arrived(&mut self) -> Option<Message> {
        loop {
            let event = self
                .enet
                .service()
                // The error of an earlier datagram, such as to a TV that is gone.
                .inspect_err(|err| tracing::debug!(%err, "the TV's control channel failed"))
                .ok()??;
            match event {
                Event::Connect { peer, data } => {
                    if data == self.connect && self.tv.is_none() {
                        self.tv = Some(peer.id());
                        return Some(Message::Joined);
                    }
                    tracing::debug!("refused a control connection that is not the stream's");
                    peer.disconnect_now(0);
                }
                Event::Disconnect { peer, .. } => {
                    if self.tv.take_if(|tv| *tv == peer.id()).is_some() {
                        return Some(Message::Left);
                    }
                }
                Event::Receive { peer, packet, .. } => {
                    if self.tv == Some(peer.id()) && self.asks(packet.data()) {
                        return Some(Message::Refresh);
                    }
                }
            }
        }
    }

    /// Whether the TV asks in `packet` for a picture to start at, and has not asked so before.
    fn asks(&mut self, packet: &[u8]) -> bool {
        let Some(Opened {
            sequence,
            kind: REQUEST_KEYFRAME | INVALIDATE_REFERENCES,
        }) = self.cipher.open(packet)
        else {
            return false;
        };
        // A request that is no newer than one that counted is one somebody sent again.
        let anew = self.asked.is_none_or(|asked| sequence > asked);
        if anew {
            self.asked = Some(sequence);
        }
        anew
    }

    /// Waits for the TV to connect; returns whether it did in time.
    pub(crate) async fn join(&mut self) -> bool {
        // Nothing else can be told before.
        let joined = tokio::time::timeout(CONNECT_TIMEOUT, self.next()).await;
        if joined.is_err() {
            tracing::warn!("the TV set up a stream and never connected");
        }
        joined.is_ok()
    }

    /// Passes on what the TV asks for, until it has left.
    pub(crate) async fn listen(&mut self, refresh: &Notify) {
        loop {
            match self.next().await {
                // It connects only once.
                Message::Joined => {}
                Message::Refresh => refresh.notify_one(),
                Message::Left => return,
            }
        }
    }

    /// Tells the TV that the stream ended, and gives it a moment to hear that.
    pub(crate) async fn end(mut self) {
        let Some(tv) = self.tv else {
            return;
        };
        // The only message this computer sends, and so its first.
        let message = self.cipher.seal(HOST, 0, TERMINATION, &ENDED.to_be_bytes());
        let tv = self.enet.peer_mut(tv);
        let sent = message.map(|message| tv.send(0, &Packet::reliable(message)));
        tracing::debug!(?sent, "told the TV that its stream ended");
        tv.disconnect_later(0);
        let left = async { while self.next().await != Message::Left {} };
        if tokio::time::timeout(FAREWELL, left).await.is_err() {
            tracing::debug!("the TV did not answer the end of its stream");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::future::Future as _;
    use std::net::Ipv4Addr;
    use std::task::{Context, Waker};

    const KEY: [u8; 16] = [5; 16];
    const CONNECT: u32 = 77;
    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    /// Opens the channel of a stream whose TV is at `tv`, and returns where it listens.
    async fn channel(tv: IpAddr) -> googletest::Result<(Channel, SocketAddr)> {
        let port = UdpSocket::bind((HERE, 0)).await?;
        let address = port.local_addr()?;
        let launch = Launch {
            tv,
            local: HERE,
            key: KEY,
            key_id: 0,
            video_ping: [0; 16],
            audio_ping: [0; 16],
            connect: CONNECT,
        };
        Ok((Channel::new(port, &launch).or_fail()?, address))
    }

    /// Lets some time pass once every datagram sent so far has arrived.
    ///
    /// macOS delivers them on a thread of its own, which the test's clock would overtake, and
    /// ENet would take that for a slow network.
    async fn pass(marker: &std::net::UdpSocket) -> std::io::Result<()> {
        // They arrive in the order they were sent in.
        marker.send_to(&[0], marker.local_addr()?)?;
        marker.recv(&mut [0])?;
        tokio::time::advance(TICK).await;
        Ok(())
    }

    /// How a TV goes.
    #[derive(Debug, Clone, Copy)]
    enum Going {
        Leaves,
        Vanishes,
    }

    /// Connects a TV that asks for nothing, which stays for twice as long as it may take to
    /// connect, and then goes; returns how long its stream still lasts.
    async fn after(going: Going) -> googletest::Result<Duration> {
        let (mut channel, address) = channel(HERE).await?;
        let started = tokio::time::Instant::now();
        let settings = HostSettings {
            peer_limit: 1,
            channel_limit: 48,
            time: Box::new(move || started.elapsed()),
            ..HostSettings::default()
        };
        let socket = std::net::UdpSocket::bind((HERE, 0))?;
        let mut tv = rusty_enet::Host::new(socket, settings).or_fail()?;
        let peer = tv.connect(address, 48, CONNECT).or_fail()?.id();
        let marker = std::net::UdpSocket::bind((HERE, 0))?;
        let refresh = Notify::new();
        let mut stream = std::pin::pin!(async {
            if channel.join().await {
                channel.listen(&refresh).await;
            }
        });

        // The clock stands still until the TV has connected.
        while !matches!(tv.service()?, Some(Event::Connect { .. })) {
            tokio::select! {
                biased;
                () = &mut stream => fail!("the stream ended before its TV had connected")?,
                () = tokio::task::yield_now() => {}
            }
        }
        let connected = tokio::time::Instant::now();
        while connected.elapsed() < 2 * CONNECT_TIMEOUT {
            tv.service()?;
            tokio::select! {
                biased;
                () = &mut stream => fail!("the stream ended before its TV")?,
                passed = pass(&marker) => passed?,
            }
        }

        let gone = tokio::time::Instant::now();
        if let Going::Leaves = going {
            tv.peer_mut(peer).disconnect(0);
        }
        loop {
            if let Going::Leaves = going {
                tv.service()?;
            }
            tokio::select! {
                biased;
                () = &mut stream => return Ok(gone.elapsed()),
                passed = pass(&marker) => passed?,
            }
        }
    }

    /// A stream lasts as long as its TV stays connected, whether or not the TV ever asks for
    /// anything, and ends soon after the TV has left or vanished.
    #[tokio::test(start_paused = true)]
    async fn a_stream_lasts_as_long_as_its_tv_stays() -> googletest::Result<()> {
        assert_that!(after(Going::Leaves).await?, lt(Duration::from_secs(1)));
        assert_that!(after(Going::Vanishes).await?, lt(Duration::from_secs(15)));
        Ok(())
    }

    /// A TV that never connects does not get a stream.
    #[tokio::test(start_paused = true)]
    async fn a_tv_has_to_connect() -> googletest::Result<()> {
        let (mut channel, _) = channel(HERE).await?;
        let started = tokio::time::Instant::now();
        assert_that!(channel.join().await, eq(false));
        assert_that!(started.elapsed(), ge(CONNECT_TIMEOUT));
        Ok(())
    }

    /// A request for a picture to start at counts once, whoever sends it again later, and only
    /// with the stream's key.
    #[tokio::test]
    async fn a_request_counts_once() -> googletest::Result<()> {
        let (mut channel, _) = channel(HERE).await?;
        let cipher = Cipher::new(&KEY).or_fail()?;
        let request = |sequence| cipher.seal(CLIENT, sequence, REQUEST_KEYFRAME, &[0; 8]);
        let mut asks = |packet: Option<Vec<u8>>| packet.is_some_and(|packet| channel.asks(&packet));
        assert_that!(asks(request(3)), eq(true));
        assert_that!(asks(request(3)), eq(false));
        assert_that!(asks(request(2)), eq(false));
        assert_that!(asks(request(4)), eq(true));

        // Another message, this computer's own, and one of somebody without the key.
        assert_that!(
            asks(cipher.seal(CLIENT, 5, TERMINATION, &[0; 4])),
            eq(false)
        );
        assert_that!(
            asks(cipher.seal(HOST, 6, REQUEST_KEYFRAME, &[0; 8])),
            eq(false)
        );
        let stranger = Cipher::new(&[6; 16]).or_fail()?;
        let forged = stranger.seal(CLIENT, 7, REQUEST_KEYFRAME, &[0; 8]);
        assert_that!(asks(forged), eq(false));
        assert_that!(asks(request(8)), eq(true));
        Ok(())
    }

    /// Datagrams from elsewhere than the stream's TV never reach ENet, and however many wait,
    /// reading them gives way to the rest of the thread's work.
    #[tokio::test]
    async fn a_flood_does_not_keep_the_thread() -> googletest::Result<()> {
        // The flood comes from this computer, and the TV is another one.
        let (mut channel, address) = channel([192, 0, 2, 1].into()).await?;
        let socket = std::net::UdpSocket::bind((HERE, 0))?;
        let mut stranger = rusty_enet::Host::new(socket, HostSettings::default()).or_fail()?;
        stranger.connect(address, 48, CONNECT).or_fail()?;
        stranger.service()?;
        let flood = std::net::UdpSocket::bind((HERE, 0))?;
        for _ in 0..200 {
            flood.send_to(&[0; 16], address)?;
        }
        // The runtime learns that the port can be read.
        tokio::task::yield_now().await;

        let mut context = Context::from_waker(Waker::noop());
        for _ in 0..2 {
            let mut next = std::pin::pin!(channel.next());
            assert_that!(next.as_mut().poll(&mut context).is_pending(), eq(true));
        }
        // Each poll read some of them, and came back although more were there to read.
        let waiting = std::iter::from_fn(|| channel.port.try_recv_from(&mut [0; 16]).ok());
        assert_that!(waiting.count(), all!(gt(0), lt(200)));
        // Nobody got a place in the channel.
        let Channel { enet, .. } = &channel;
        let places = (0..enet.peer_limit()).map(|place| enet.peer(PeerID(place)).state());
        assert_that!(
            places.collect::<Vec<_>>(),
            each(eq(&rusty_enet::PeerState::Disconnected))
        );
        Ok(())
    }
}
