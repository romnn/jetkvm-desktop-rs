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
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::audio::Sounds;
use crate::host::Host;
use crate::identity::Identity;
use crate::stream::Order;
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

/// How a [`Cast`] is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The address of the TV that waits for its PIN, for [`Cast::enter_pin`].
    pub pairing: Option<IpAddr>,
    /// How many TVs are paired.
    pub paired: usize,
    /// The address of the TV that plays the stream.
    pub streaming: Option<IpAddr>,
}

/// What a [`Cast`] tells whoever started it.
#[derive(Debug)]
pub enum Event {
    /// Its status changed.
    Status(Status),
    /// A TV needs a keyframe to start or go on.
    KeyframeWanted,
    /// It switched itself off, as it could not go on.
    Failed(CastError),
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

enum Command {
    Switch(bool),
    EnterPin { tv: IpAddr, pin: String },
    ForgetTvs,
}

/// Turns a packet of sound into samples.
type Decode = Box<dyn FnOnce() -> Sound + Send>;

/// A computer the TVs on the network can play the stream of, while it is switched on.
///
/// Dropping it waits a moment for the TV that plays the stream to hear that it ended.
#[derive(Debug)]
pub struct Cast {
    /// Only gone once it is being dropped, which ends the thread.
    commands: Option<mpsc::UnboundedSender<Command>>,
    feed: Feed,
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

/// Where the pictures and the sound for the TV go.
#[derive(Debug, Clone)]
pub struct Feed {
    pictures: mpsc::Sender<Next>,
    sounds: mpsc::Sender<Decode>,
    /// Whether a picture was dropped since the last one that went in.
    dropped: Arc<AtomicBool>,
}

impl Feed {
    /// Hands over the next picture, or drops it when the TV is behind; never waits.
    pub fn picture(&self, picture: Picture) {
        let after_drop = self.dropped.load(Ordering::Relaxed);
        let next = Next {
            picture,
            after_drop,
        };
        let taken = self.pictures.try_send(next).is_ok();
        self.dropped.store(!taken, Ordering::Relaxed);
    }

    /// Hands over the next piece of sound, or drops it when the TV is behind; never waits.
    ///
    /// `decode` turns it into samples, on the thread of the [`Cast`] and only while a TV plays.
    pub fn sound(&self, decode: impl FnOnce() -> Sound + Send + 'static) {
        if self.sounds.try_send(Box::new(decode)).is_err() {
            tracing::trace!("dropped sound for the TV");
        }
    }
}

impl Cast {
    /// Starts the thread, still switched off, which reports to `events`.
    ///
    /// # Errors
    ///
    /// Returns [`CastError::Thread`] when the thread cannot start.
    /// Whatever fails later arrives as [`Event::Failed`].
    pub fn start(
        options: Options,
        events: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self, CastError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(CastError::Thread)?;
        let (commands, received) = mpsc::unbounded_channel();
        let (pictures, fed_pictures) = mpsc::channel(PICTURES);
        let (sounds, fed_sounds) = mpsc::channel(SOUNDS);
        let thread = std::thread::Builder::new()
            .name("cast".into())
            .spawn(move || {
                let pictures = Pictures::new(fed_pictures);
                let sounds = Sounds(fed_sounds);
                runtime.block_on(run(options, Arc::new(events), received, pictures, sounds));
            })
            .map_err(CastError::Thread)?;
        Ok(Self {
            commands: Some(commands),
            feed: Feed {
                pictures,
                sounds,
                dropped: Arc::default(),
            },
            thread: Some(thread),
        })
    }

    /// Lets the TVs on the network play the stream, or ends that; never waits.
    pub fn switch(&self, on: bool) {
        self.send(Command::Switch(on));
    }

    /// Returns where the pictures and the sound go.
    #[must_use]
    pub fn feed(&self) -> Feed {
        self.feed.clone()
    }

    /// Enters the PIN that the TV at `tv` shows, the one of [`Status::pairing`].
    pub fn enter_pin(&self, tv: IpAddr, pin: String) {
        self.send(Command::EnterPin { tv, pin });
    }

    /// Forgets every paired TV, and ends the stream.
    pub fn forget_tvs(&self) {
        self.send(Command::ForgetTvs);
    }

    fn send(&self, command: Command) {
        let commands = self.commands.as_ref();
        if commands.is_none_or(|commands| commands.send(command).is_err()) {
            tracing::debug!("the thread for the TVs has ended");
        }
    }
}

/// A picture on its way to the TV.
struct Next {
    picture: Picture,
    /// Whether the TV was too slow for the one before.
    after_drop: bool,
}

/// Follows the commands until nobody can give any more.
async fn run(
    options: Options,
    events: Arc<dyn Fn(Event) + Send + Sync>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    mut pictures: Pictures,
    mut sounds: Sounds,
) {
    while let Some(command) = commands.recv().await {
        if let Command::Switch(true) = command
            && let Err(err) =
                serve_tvs(&options, &events, &mut commands, &mut pictures, &mut sounds).await
        {
            events(Event::Failed(err));
        }
    }
}

/// Is there for the TVs until it is switched off.
async fn serve_tvs(
    options: &Options,
    events: &Arc<dyn Fn(Event) + Send + Sync>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    pictures: &mut Pictures,
    sounds: &mut Sounds,
) -> Result<(), CastError> {
    // The ports first: whoever has them is the one to create the identity.
    let http = listen(HTTP_PORT).await?;
    let https = listen(HTTPS_PORT).await?;
    let rtsp = listen(RTSP_PORT).await?;
    let (orders, received_orders) = mpsc::unbounded_channel();
    let host = Arc::new(Host::new(
        options.name.clone(),
        Identity::open(&options.identity)?,
        orders,
        Arc::clone(events),
    ));
    let advertised = advertise(&host)
        .inspect_err(|err| tracing::warn!(%err, "TVs do not find this computer by themselves"))
        .ok();
    host.report_status();

    let mut servers = JoinSet::new();
    servers.spawn(web::serve(Arc::clone(&host), http, https));
    servers.spawn(rtsp::serve(Arc::clone(&host), rtsp));
    let follow = async {
        let ended = follow(&host, commands).await;
        // No TV can launch anything any more, and the one that plays hears of the end.
        servers.shutdown().await;
        host.order(Order::Quit);
        ended
    };
    let streams = stream::serve(Arc::clone(&host), received_orders, pictures, sounds);
    let (ended, ()) = tokio::join!(follow, streams);
    if let Some(daemon) = advertised
        && let Err(err) = daemon.shutdown()
    {
        tracing::debug!(%err, "ending the announcement to the TVs failed");
    }
    ended
}

/// Follows the commands for the TVs until they are to be switched off.
async fn follow(
    host: &Host,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> Result<(), CastError> {
    while let Some(command) = commands.recv().await {
        match command {
            Command::Switch(true) => {}
            Command::Switch(false) => break,
            Command::EnterPin { tv, pin } => host.enter_pin(tv, &pin),
            Command::ForgetTvs => host.forget_tvs()?,
        }
    }
    Ok(())
}

async fn listen(port: u16) -> Result<TcpListener, CastError> {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .map_err(|source| CastError::Port { port, source })
}

/// Tells the network that TVs can find this computer here.
fn advertise(host: &Host) -> Result<ServiceDaemon, mdns_sd::Error> {
    let daemon = ServiceDaemon::new()?;
    // The ports are open for IPv4 alone.
    daemon.disable_interface(IfKind::IPv6)?;
    let name = format!("jetkvm-{}.local.", host.id());
    let service = ServiceInfo::new(
        "_nvstream._tcp.local.",
        &host.name,
        &name,
        "",
        HTTP_PORT,
        None,
    )?
    .enable_addr_auto();
    daemon.register(service)?;
    Ok(daemon)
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
