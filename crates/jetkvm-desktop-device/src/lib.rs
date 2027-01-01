//! A stand-in for a JetKVM device, for tests and to try the app without one.
//!
//! It speaks the device's side of what the client crate implements: the login, signaling, WebRTC
//! with video, the viewer's microphone, JSON-RPC, HID input, the terminal and dropped files.
//! [`Device`] listens and lets viewers in, one at a time as a device does, and each [`Viewer`]
//! hands over what its viewer sends.
//!
//! It holds no state of a device beyond who is connected and logged in.
//! The video state, the settings, the clipboard or the keys held belong to the test that plays the
//! device, which answers each [`Call`] itself.
//!
//! The messages are written out here a second time, apart from the client's own types: with
//! shared types, a mistake in the format would agree with itself.
//! Only the pairing is the crate that the client uses too, as another program made its examples.
//! Whether a real device agrees is for the client's `probe` and `guest` examples to show.

mod computer;
mod connection;
mod hid;
mod login;
mod viewer;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use jetkvm_desktop_pairing::PublicKey;
use str0m::RtcConfig;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

pub use computer::Computer;
pub use hid::HidInput;
pub use viewer::{Call, Event, FILE_CHANNEL, VideoFrame, Viewer, VoicePacket};

use connection::Seat;
use login::Lock;

/// An address of this computer for a test that leaves it free for a while, which no other test gets then.
///
/// Systems give a port from 32768 on to whoever asks for any, so these are below that. nextest runs each
/// test as a process of its own, and those at the same time have different ones.
pub fn reserved_address() -> SocketAddr {
    const FIRST: u32 = 10_000;
    const PORTS: u32 = 22_000;
    const FOR_EACH_PROCESS: u32 = 8;
    static USED: AtomicU32 = AtomicU32::new(0);
    loop {
        let used = USED.fetch_add(1, Ordering::Relaxed);
        let number = std::process::id()
            .wrapping_mul(FOR_EACH_PROCESS)
            .wrapping_add(used);
        let port = u16::try_from(FIRST + number % PORTS).unwrap_or(u16::MAX);
        let address = (Ipv4Addr::LOCALHOST, port).into();
        // Another program can have it.
        if std::net::TcpListener::bind(address).is_ok() {
            return address;
        }
    }
}

/// How a [`Device`] is set up.
#[derive(Debug, Clone)]
pub struct DeviceOptions {
    /// The address to listen at; port 0 takes a free one.
    pub address: SocketAddr,
    /// The password viewers log in with, or `None` for a device without one.
    pub password: Option<String>,
    /// The computer that it is, which runs OS Services itself, or `None` for a JetKVM.
    pub computer: Option<Computer>,
    /// The version it names, of its firmware or of OS Services; by default that of this crate, which
    /// a viewer of the same build gets along with.
    pub version: String,
    /// Whether it turns every viewer away after its offer, as if another one had overtaken it.
    pub overtakes: bool,
    /// What its side of WebRTC is built from, such as the ciphers that it takes.
    pub webrtc: RtcConfig,
}

impl Default for DeviceOptions {
    fn default() -> Self {
        Self {
            address: (Ipv4Addr::LOCALHOST, 0).into(),
            password: None,
            computer: None,
            version: env!("CARGO_PKG_VERSION").into(),
            overtakes: false,
            webrtc: RtcConfig::new(),
        }
    }
}

/// A device that viewers connect to, until it is dropped with every session it has.
#[derive(Debug)]
pub struct Device {
    address: SocketAddr,
    key: Option<PublicKey>,
    viewers: mpsc::UnboundedReceiver<Viewer>,
    /// Dropping it ends the listener and its sessions.
    listener: JoinSet<()>,
}

impl Device {
    /// Starts to listen for viewers.
    ///
    /// # Errors
    ///
    /// Returns the error of binding to the address.
    pub async fn start(options: DeviceOptions) -> io::Result<Self> {
        let socket = TcpListener::bind(options.address).await?;
        let address = socket.local_addr()?;
        let (entered, viewers) = mpsc::unbounded_channel();
        let key = options
            .computer
            .as_ref()
            .map(|computer| computer.key.public());
        let seat = Arc::new(Seat::new(entered, &options));
        let lock = Arc::new(Lock::new(options.password));
        let mut listener = JoinSet::new();
        listener.spawn(listen(socket, lock, seat));
        Ok(Self {
            address,
            key,
            viewers,
            listener,
        })
    }

    /// Returns the address viewers connect to.
    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Returns the key that a computer proves who it is with.
    #[must_use]
    pub fn key(&self) -> Option<PublicKey> {
        self.key
    }

    /// Ends every session and waits until the address is free again.
    pub async fn stop(mut self) {
        self.listener.shutdown().await;
    }

    /// Waits for the next viewer that starts a session, which ends the session before it.
    ///
    /// Viewers get in without this being called; it returns `None` only when the listener failed.
    pub async fn accept(&mut self) -> Option<Viewer> {
        self.viewers.recv().await
    }
}

/// Serves every connection until the listener's task is dropped, and the connections with it.
async fn listen(socket: TcpListener, lock: Arc<Lock>, seat: Arc<Seat>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = connections.join_next() => {}
            accepted = socket.accept() => match accepted {
                Ok((stream, _)) => {
                    connections.spawn(serve(stream, Arc::clone(&lock), Arc::clone(&seat)));
                }
                Err(err) => {
                    tracing::error!(%err, "the listener failed");
                    return;
                }
            }
        }
    }
}

/// Serves a session, or a login or a question before it, whichever the connection begins with.
async fn serve(stream: TcpStream, lock: Arc<Lock>, seat: Arc<Seat>) {
    let mut start = [0; 8];
    let served = match stream.peek(&mut start).await {
        Ok(_) if start.starts_with(b"POST") || start == *b"GET /dev" => {
            login::serve(stream, &lock, seat.gate.as_ref()).await
        }
        Ok(_) => connection::serve(stream, lock, &seat).await,
        Err(err) => Err(err.into()),
    };
    if let Err(err) = served {
        tracing::warn!(%err, "a connection failed");
    }
}
