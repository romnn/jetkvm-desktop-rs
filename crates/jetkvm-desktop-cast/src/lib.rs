//! Streams encoded video, and sound, to a TV that runs Moonlight.
//!
//! [Moonlight](https://moonlight-stream.org) is an app for playing games from another
//! computer, with little delay, on Apple TV, Google TV, Fire TV and others.
//! This crate is such a computer to it: a [`Cast`] shows up in the app by itself, pairs with a
//! TV by the PIN the TV shows, and sends it the pictures it is fed as they are, and the sound,
//! encrypted.
//!
//! The protocol follows [moonshine](https://github.com/hgaiser/moonshine), a host under the
//! BSD 2-Clause License, copyright (c) 2024 Hans Gaiser.
//!
//! A [`Cast`] runs on a thread of its own, and feeding it never waits: a TV or network that
//! cannot keep up loses pictures, and whoever feeds them does not notice.

mod audio;
mod control;
mod host;
mod identity;
mod packets;
mod pairing;
mod port;
mod rtsp;
mod stream;
mod video;
mod web;

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::audio::Sounds;
use crate::host::Host;
use crate::identity::Identity;
use crate::video::Pictures;

pub use identity::IdentityError;

/// The ports Moonlight expects, all counted from the first.
const HTTP_PORT: u16 = 47989;
const HTTPS_PORT: u16 = 47984;
const RTSP_PORT: u16 = 48010;
const VIDEO_PORT: u16 = 47998;
const CONTROL_PORT: u16 = 47999;
const AUDIO_PORT: u16 = 48000;

/// How many pictures wait for the TV before newer ones are dropped.
const PICTURES: usize = 8;
/// The same for the sound, of 20 ms each.
const SOUNDS: usize = 8;

/// How long the TV gets to hear that the stream ended.
const FAREWELL: Duration = Duration::from_millis(100);

/// A video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    /// H.264 (AVC).
    H264,
    /// H.265 (HEVC).
    H265,
}

/// One encoded picture.
#[derive(Debug, Clone)]
pub struct Picture {
    /// Its codec.
    pub codec: Codec,
    /// Its access unit in Annex B format, with the parameter sets in front of a keyframe.
    pub data: Arc<[u8]>,
    /// Whether a decoder can start at it.
    pub keyframe: bool,
    /// Whether no picture is missing between the last one and this.
    ///
    /// After a gap, whoever feeds the pictures is expected to ask for a keyframe itself.
    pub contiguous: bool,
    /// When it arrived.
    pub received: Instant,
}

/// A short piece of sound, in one channel.
#[derive(Debug, Clone)]
pub struct Sound {
    /// Its samples, each in `-1.0..=1.0`.
    pub samples: Vec<f32>,
    /// How many there are per second: 8000, 12000, 16000, 24000 or 48000.
    pub rate: u32,
}

/// A TV that waits for the PIN it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinRequest {
    /// The TV's address.
    pub tv: IpAddr,
    /// Which request it is of all there ever were, so that none is taken for another one, of the
    /// same TV or not.
    pub number: u64,
}

/// What the TVs do with a [`Cast`] that is switched on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The TV that waits for its PIN, for [`Cast::enter_pin`].
    pub pairing: Option<PinRequest>,
    /// How many TVs are paired.
    pub paired: usize,
    /// The address of the TV that plays the stream.
    pub streaming: Option<IpAddr>,
}

/// What a [`Cast`] tells whoever started it.
///
/// The last of [`On`](Self::On), [`Off`](Self::Off) and [`Failed`](Self::Failed) is how it is
/// doing.
#[derive(Debug)]
pub enum Event {
    /// It is switched on, or what the TVs do with it changed.
    On(Status),
    /// It is switched off.
    Off,
    /// It switched itself off, as it could not go on.
    Failed(CastError),
    /// A TV needs a keyframe to start or go on.
    KeyframeWanted,
}

/// Why a [`Cast`] cannot run.
#[derive(Debug, thiserror::Error)]
pub enum CastError {
    /// The computer's identity cannot be used.
    #[error(transparent)]
    Identity(#[from] IdentityError),
    /// Another program, such as Sunshine, uses a port Moonlight expects.
    #[error("port {port} is not available")]
    Port {
        /// The port.
        port: u16,
        /// What went wrong.
        #[source]
        source: std::io::Error,
    },
    /// The computer's certificate does not work for TLS.
    #[error("the computer's certificate cannot be used")]
    Certificate(#[source] tokio_rustls::rustls::Error),
    /// The thread or its runtime cannot start.
    #[error("starting the thread for the TVs failed")]
    Thread(#[source] std::io::Error),
}

/// What a [`Cast`] needs to know.
#[derive(Debug, Clone)]
pub struct Options {
    /// The name the TVs show.
    pub name: String,
    /// The file that holds this computer's identity and the paired TVs.
    pub identity: PathBuf,
}

/// What the thread is told, which it does in this order.
enum Command {
    Switch(bool),
    EnterPin { request: PinRequest, pin: String },
    ForgetTvs,
}

/// A computer the TVs on the network can play the stream of, while it is switched on.
///
/// Its thread alone knows how it is doing, and tells with an [`Event`].
/// Dropping it waits a moment for the TV that plays the stream to hear that it ended.
#[derive(Debug)]
pub struct Cast {
    /// Only gone once it is being dropped, which ends the thread.
    commands: Option<mpsc::UnboundedSender<Command>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Cast {
    fn drop(&mut self) {
        self.commands = None;
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("the thread for the TVs panicked");
        }
    }
}

/// One thing that was fed.
struct Fed<T> {
    /// How many were fed before it, so that the thread sees when some were left out.
    number: u64,
    item: T,
}

/// A queue to the thread.
#[derive(Debug)]
struct Queue<T> {
    waiting: mpsc::Sender<Fed<T>>,
    fed: AtomicU64,
}

impl<T> Queue<T> {
    fn new(length: usize) -> (Self, mpsc::Receiver<Fed<T>>) {
        let (waiting, received) = mpsc::channel(length);
        let fed = AtomicU64::new(0);
        (Self { waiting, fed }, received)
    }

    /// Counts `item`, and puts it in unless the queue is full.
    fn put(&self, item: T) {
        let number = self.fed.fetch_add(1, Ordering::Relaxed);
        // The thread sees by the numbers what did not get in.
        self.waiting.try_send(Fed { number, item }).ok();
    }
}

/// Where the pictures and the sound for the TV go.
#[derive(Debug)]
pub struct Feed<P> {
    pictures: Queue<Picture>,
    sounds: Queue<P>,
}

impl<P> Feed<P> {
    /// Hands over the next picture, or drops it while the thread is behind or switched off;
    /// never waits.
    pub fn picture(&self, picture: Picture) {
        self.pictures.put(picture);
    }

    /// Hands over the next packet of sound, or drops it as it would a picture; never waits.
    pub fn sound(&self, packet: P) {
        self.sounds.put(packet);
    }
}

impl Cast {
    /// Starts the thread, still switched off, which reports to `events`; returns also where the
    /// pictures and the sound go.
    ///
    /// `decode` turns a packet of sound that was fed into samples, on the thread and only while
    /// a TV plays.
    /// Its second argument tells whether the packet was fed right after the one it decoded
    /// last: packets are left out while no TV plays and when the TV is behind, and a decoder
    /// that predicts from one packet to the next has to start anew after that.
    ///
    /// `events` runs on the thread too, and has to return at once.
    ///
    /// # Errors
    ///
    /// Returns [`CastError::Thread`] when the thread cannot start.
    /// Whatever fails later arrives as [`Event::Failed`].
    pub fn start<P: Send + 'static>(
        options: Options,
        decode: impl FnMut(P, bool) -> Sound + Send + 'static,
        events: impl Fn(Event) + Send + 'static,
    ) -> Result<(Self, Feed<P>), CastError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(CastError::Thread)?;
        let (commands, received) = mpsc::unbounded_channel();
        let (pictures, fed_pictures) = Queue::new(PICTURES);
        let (sounds, fed_sounds) = Queue::new(SOUNDS);
        let worker = Worker {
            options,
            events: Box::new(events),
            commands: received,
            pictures: Pictures::new(fed_pictures),
            sounds: Sounds {
                fed: fed_sounds,
                decode: Box::new(decode),
                next: None,
            },
            forgetting: false,
        };
        let thread = std::thread::Builder::new()
            .name("cast".into())
            .spawn(move || runtime.block_on(worker.run()))
            .map_err(CastError::Thread)?;
        let cast = Self {
            commands: Some(commands),
            thread: Some(thread),
        };
        Ok((cast, Feed { pictures, sounds }))
    }

    /// Lets the TVs on the network play the stream, or ends that; never waits.
    ///
    /// The thread tells with [`Event::On`], [`Event::Off`] or [`Event::Failed`] what became of
    /// it.
    /// Switching it on after a failure tries again.
    pub fn switch(&self, on: bool) {
        self.send(Command::Switch(on));
    }

    /// Enters the PIN that the TV of `request` shows, the one of [`Status::pairing`].
    pub fn enter_pin(&self, request: PinRequest, pin: String) {
        self.send(Command::EnterPin { request, pin });
    }

    /// Forgets every paired TV, and ends the stream.
    pub fn forget_tvs(&self) {
        self.send(Command::ForgetTvs);
    }

    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands
            && commands.send(command).is_err()
        {
            tracing::debug!("the thread for the TVs has ended");
        }
    }
}

/// What the thread works with.
struct Worker<P> {
    options: Options,
    events: Box<dyn Fn(Event) + Send>,
    commands: mpsc::UnboundedReceiver<Command>,
    pictures: Pictures,
    sounds: Sounds<P>,
    /// Whether the user has forgotten the TVs and the identity's file does not say so yet.
    forgetting: bool,
}

/// The ports a TV connects to, open for as long as it is switched on.
struct Ports {
    http: TcpListener,
    https: TcpListener,
    rtsp: TcpListener,
}

impl<P> Worker<P> {
    /// Follows the commands until nobody is left to give one.
    async fn run(mut self) {
        while let Some(command) = self.commands.recv().await {
            let ended = match command {
                Command::Switch(true) => self.serve_tvs().await,
                Command::Switch(false) => Ok(()),
                Command::ForgetTvs => {
                    self.forgetting = true;
                    match open_identity(&self.options.identity, &mut self.forgetting) {
                        Ok(_) => continue,
                        Err(err) => Err(err.into()),
                    }
                }
                // Nothing waits for it any more.
                Command::EnterPin { .. } => continue,
            };
            (self.events)(match ended {
                Ok(()) => Event::Off,
                Err(err) => Event::Failed(err),
            });
        }
    }

    /// Is there for the TVs until it is switched off.
    async fn serve_tvs(&mut self) -> Result<(), CastError> {
        // The ports first: whoever has them is the one to read and write the identity.
        let ports = Ports {
            http: listen(HTTP_PORT).await?,
            https: listen(HTTPS_PORT).await?,
            rtsp: listen(RTSP_PORT).await?,
        };
        // Forgetting the TVs ends everything there is of them, and begins anew without them.
        while self.serve_paired(&ports).await? {
            self.forgetting = true;
        }
        Ok(())
    }

    /// Is there for the paired TVs, and those that pair, until it is switched off or the user
    /// forgets them; returns whether they did.
    ///
    /// All that belongs to the TVs ends with this, before anything else is reported.
    async fn serve_paired(&mut self, ports: &Ports) -> Result<bool, CastError> {
        let Options { name, identity } = &self.options;
        let identity = open_identity(identity, &mut self.forgetting)?;
        let tls = web::tls(&identity).map_err(CastError::Certificate)?;
        let host = Host::new(name, identity, self.pictures.codec, &self.events);
        let daemon = advertise(&host);
        host.report();

        let (orders, received) = mpsc::unbounded_channel();
        let commands = &mut self.commands;
        let admit = async {
            // The first to end drops the others, and with them every connection, what a TV
            // launched, and the orders, which ends the streams.
            let forgotten = tokio::select! {
                forgotten = follow(&host, commands) => forgotten,
                never = web::serve(&host, &ports.http, &ports.https, tls) => match never {},
                never = rtsp::serve(&host, &ports.rtsp, orders) => match never {},
            };
            if let Some(daemon) = daemon {
                end_advertising(&daemon).await;
            }
            forgotten
        };
        let streams = stream::serve(&host, received, &mut self.pictures, &mut self.sounds);
        let (forgotten, ()) = tokio::join!(admit, streams);
        Ok(forgotten)
    }
}

/// Reads the identity in the file at `path`, without its TVs while they are to be forgotten,
/// which is done once the file says so.
fn open_identity(path: &Path, forgetting: &mut bool) -> Result<Identity, IdentityError> {
    let mut identity = Identity::open(path)?;
    if *forgetting {
        identity.forget_all()?;
        *forgetting = false;
    }
    Ok(identity)
}

/// Enters the PINs until the TVs are not to be served any more; returns whether that is because
/// the user forgets them.
async fn follow(host: &Host<'_>, commands: &mut mpsc::UnboundedReceiver<Command>) -> bool {
    loop {
        match commands.recv().await {
            Some(Command::EnterPin { request, pin }) => host.enter_pin(request, &pin),
            Some(Command::ForgetTvs) => return true,
            // It is on already.
            Some(Command::Switch(true)) => {}
            Some(Command::Switch(false)) | None => return false,
        }
    }
}

async fn listen(port: u16) -> Result<TcpListener, CastError> {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .map_err(|source| CastError::Port { port, source })
}

/// Tells the network that TVs can find this computer here, until [`end_advertising`].
///
/// Without that, a TV can still be given the computer's address.
fn advertise(host: &Host<'_>) -> Option<ServiceDaemon> {
    let warn = |err: &mdns_sd::Error| {
        tracing::warn!(%err, "TVs do not find this computer by themselves");
    };
    let daemon = ServiceDaemon::new().inspect_err(warn).ok()?;
    register(&daemon, host).unwrap_or_else(|err| warn(&err));
    Some(daemon)
}

fn register(daemon: &ServiceDaemon, host: &Host<'_>) -> Result<(), mdns_sd::Error> {
    // The ports are open for IPv4 alone.
    daemon.disable_interface(IfKind::IPv6)?;
    let name = format!("jetkvm-{}.local.", host.id());
    let service = ServiceInfo::new(
        "_nvstream._tcp.local.",
        host.name,
        &name,
        "",
        HTTP_PORT,
        None,
    )?
    .enable_addr_auto();
    daemon.register(service)
}

/// Ends the thread of `daemon`, and waits a moment until it has let go of its port.
async fn end_advertising(daemon: &ServiceDaemon) {
    let ended = async { daemon.shutdown().ok()?.recv_async().await.ok() };
    if !matches!(tokio::time::timeout(FAREWELL, ended).await, Ok(Some(_))) {
        tracing::debug!("the announcement to the TVs did not end in time");
    }
}

/// Whether `address` is on a private network, the only place TVs are served.
fn is_local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            // The last is the range of overlay networks, such as Tailscale's.
            address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || (first == 100 && second & 0xc0 == 64)
        }
        // The ports are open for IPv4 alone.
        IpAddr::V6(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// TVs the user has forgotten stay forgotten when their file cannot be written at first: it
    /// is written the next time, before anything reads who is in it.
    #[test]
    fn forgotten_tvs_stay_forgotten() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("computer.pem");
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        Identity::open(&path)?.pair(tv.certificate().clone())?;
        let mut forgetting = true;

        // A directory is in the file's place for a while.
        let kept = directory.path().join("kept.pem");
        std::fs::rename(&path, &kept)?;
        std::fs::create_dir(&path)?;
        assert_that!(
            open_identity(&path, &mut forgetting).err(),
            some(anything())
        );
        std::fs::remove_dir(&path)?;
        std::fs::rename(&kept, &path)?;
        assert_that!(Identity::open(&path)?.paired(), len(eq(1)));

        assert_that!(open_identity(&path, &mut forgetting)?.paired(), is_empty());
        assert_that!(forgetting, eq(false));
        assert_that!(Identity::open(&path)?.paired(), is_empty());
        Ok(())
    }
}
