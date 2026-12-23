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
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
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

/// A TV that waits for the PIN it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinRequest {
    /// The TV's address.
    pub tv: IpAddr,
    /// Which request it is of all there were since the [`Cast`] started, so that none is taken
    /// for another one, of the same TV or not.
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
    EnterPin { request: PinRequest, pin: String },
    ForgetTvs,
}

/// A computer the TVs on the network can play the stream of, while it is switched on.
///
/// Its thread alone knows how it is doing, and tells with an [`Event`].
/// Dropping it waits a moment for the TV that plays the stream to hear that it ended.
#[derive(Debug)]
pub struct Cast<P> {
    /// Whether it is to be on; only gone once it is being dropped, which ends the thread.
    wanted: Option<watch::Sender<bool>>,
    commands: mpsc::UnboundedSender<Command>,
    feed: Feed<P>,
    thread: Option<JoinHandle<()>>,
}

impl<P> Drop for Cast<P> {
    fn drop(&mut self) {
        self.wanted = None;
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
#[derive(Debug, Clone)]
struct Queue<T> {
    waiting: mpsc::Sender<Fed<T>>,
    fed: Arc<AtomicU64>,
}

impl<T> Queue<T> {
    /// Counts `item`, and puts it in unless the queue is full.
    fn put(&self, item: T) {
        let number = self.fed.fetch_add(1, Ordering::Relaxed);
        // The thread sees by the numbers what did not get in.
        self.waiting.try_send(Fed { number, item }).ok();
    }
}

/// Where the pictures and the sound for the TV go.
#[derive(Debug, Clone)]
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

impl<P: Send + 'static> Cast<P> {
    /// Starts the thread, still switched off, which reports to `events`.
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
    pub fn start(
        options: Options,
        decode: impl FnMut(P, bool) -> Sound + Send + 'static,
        events: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self, CastError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(CastError::Thread)?;
        let (wanted, wish) = watch::channel(false);
        let (commands, received) = mpsc::unbounded_channel();
        let (pictures, fed_pictures) = mpsc::channel(PICTURES);
        let (sounds, fed_sounds) = mpsc::channel(SOUNDS);
        let worker = Worker {
            options,
            events: Arc::new(events),
            wish,
            commands: received,
            pictures: Pictures::new(fed_pictures),
            sounds: Sounds {
                fed: fed_sounds,
                decode: Box::new(decode),
                next: None,
            },
            host: None,
        };
        let thread = std::thread::Builder::new()
            .name("cast".into())
            .spawn(move || runtime.block_on(worker.run()))
            .map_err(CastError::Thread)?;
        Ok(Self {
            wanted: Some(wanted),
            commands,
            feed: Feed {
                pictures: Queue {
                    waiting: pictures,
                    fed: Arc::default(),
                },
                sounds: Queue {
                    waiting: sounds,
                    fed: Arc::default(),
                },
            },
            thread: Some(thread),
        })
    }

    /// Lets the TVs on the network play the stream, or ends that; never waits.
    ///
    /// The thread follows the newest wish, and tells with [`Event::On`], [`Event::Off`] or
    /// [`Event::Failed`] what became of it.
    /// Switching it on after a failure tries again.
    pub fn switch(&self, on: bool) {
        if let Some(wanted) = &self.wanted
            && wanted.send(on).is_err()
        {
            tracing::debug!("the thread for the TVs has ended");
        }
    }

    /// Returns where the pictures and the sound go.
    #[must_use]
    pub fn feed(&self) -> Feed<P>
    where
        P: Clone,
    {
        self.feed.clone()
    }

    /// Enters the PIN that the TV of `request` shows, the one of [`Status::pairing`].
    pub fn enter_pin(&self, request: PinRequest, pin: String) {
        self.send(Command::EnterPin { request, pin });
    }

    /// Forgets every paired TV, and ends the stream.
    ///
    /// While it is switched off, that happens before it is on the next time.
    pub fn forget_tvs(&self) {
        self.send(Command::ForgetTvs);
    }

    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            tracing::debug!("the thread for the TVs has ended");
        }
    }
}

/// What the thread works with.
struct Worker<P> {
    options: Options,
    events: Arc<dyn Fn(Event) + Send + Sync>,
    /// Whether it is to be on.
    wish: watch::Receiver<bool>,
    commands: mpsc::UnboundedReceiver<Command>,
    pictures: Pictures,
    sounds: Sounds<P>,
    /// What it knows of the TVs, from the first time it is switched on.
    host: Option<Arc<Host>>,
}

impl<P> Worker<P> {
    /// Follows the wishes until nobody is left to have one.
    async fn run(mut self) {
        while self.wish.changed().await.is_ok() {
            let ended = if *self.wish.borrow_and_update() {
                self.serve_tvs().await
            } else {
                Ok(())
            };
            (self.events)(match ended {
                Ok(()) => Event::Off,
                Err(err) => Event::Failed(err),
            });
        }
    }

    /// Is there for the TVs until it is switched off.
    async fn serve_tvs(&mut self) -> Result<(), CastError> {
        // The ports first: whoever has them is the one to create the identity.
        let http = listen(HTTP_PORT).await?;
        let https = listen(HTTPS_PORT).await?;
        let rtsp = listen(RTSP_PORT).await?;
        let host = if let Some(host) = &self.host {
            // The thread's own knowledge goes before what the file says, such as of TVs it has
            // forgotten without being able to write that down.
            host.save()?;
            Arc::clone(host)
        } else {
            let Options { name, identity } = &self.options;
            let identity = Identity::open(identity)?;
            let host = Host::new(name.clone(), identity, Arc::clone(&self.events));
            Arc::clone(self.host.insert(Arc::new(host)))
        };
        let advertised = advertise(&host)
            .inspect_err(|err| tracing::warn!(%err, "TVs do not find this computer by themselves"))
            .ok();
        host.switch_on();

        let (orders, received_orders) = mpsc::unbounded_channel();
        let mut servers = JoinSet::new();
        servers.spawn(web::serve(Arc::clone(&host), http, https));
        servers.spawn(rtsp::serve(Arc::clone(&host), rtsp, orders.clone()));
        let follow = async {
            // The orders end with this block, and with them the task that plays the streams.
            let orders = orders;
            let ended = follow(&host, &mut self.wish, &mut self.commands, &orders).await;
            // No TV can launch anything any more, and the one that plays hears of the end.
            servers.shutdown().await;
            ended
        };
        let streams = stream::serve(&host, received_orders, &mut self.pictures, &mut self.sounds);
        let (ended, ()) = tokio::join!(follow, streams);
        if let Some(daemon) = advertised
            && let Err(err) = daemon.shutdown()
        {
            tracing::debug!(%err, "ending the announcement to the TVs failed");
        }
        ended
    }
}

/// Follows the commands for the TVs until they are to be switched off.
async fn follow(
    host: &Host,
    wish: &mut watch::Receiver<bool>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    orders: &mpsc::UnboundedSender<Order>,
) -> Result<(), CastError> {
    loop {
        tokio::select! {
            changed = wish.changed() => {
                // Nobody is left to wish for anything once the `Cast` is dropped.
                if changed.is_err() || !*wish.borrow_and_update() {
                    return Ok(());
                }
            }
            Some(command) = commands.recv() => match command {
                Command::EnterPin { request, pin } => host.enter_pin(request, &pin),
                Command::ForgetTvs => {
                    if orders.send(Order::Stop).is_err() {
                        tracing::error!("the task that plays the streams is gone");
                    }
                    host.forget_tvs()?;
                }
            },
        }
    }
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
