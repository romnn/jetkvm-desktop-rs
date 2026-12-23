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
mod video;
mod web;

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceInfo};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::host::Host;
use crate::identity::Identity;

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
    /// It ended, as it could not go on.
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
    EnterPin(String),
    ForgetTvs,
}

/// A computer the TVs on the network can play the stream of, until it is dropped.
///
/// Dropping it waits until the ports are free again, and the TV that plays the stream has heard
/// that it ended.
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
    sounds: mpsc::Sender<Sound>,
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
    pub fn sound(&self, sound: Sound) {
        if self.sounds.try_send(sound).is_err() {
            tracing::trace!("dropped sound for the TV");
        }
    }
}

impl Cast {
    /// Starts to be there for the TVs, on a thread of its own, which reports to `events`.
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
        let fed = Fed {
            pictures: fed_pictures,
            sounds: fed_sounds,
        };
        let thread = std::thread::Builder::new()
            .name("cast".into())
            .spawn(move || {
                let events = Arc::new(events);
                let on_event = Arc::clone(&events);
                let on_event = Box::new(move |event| on_event(event));
                if let Err(err) = runtime.block_on(run(options, on_event, received, fed)) {
                    events(Event::Failed(err));
                }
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

    /// Returns where the pictures and the sound go.
    #[must_use]
    pub fn feed(&self) -> Feed {
        self.feed.clone()
    }

    /// Enters the PIN that the TV of [`Status::pairing`] shows.
    pub fn enter_pin(&self, pin: String) {
        self.send(Command::EnterPin(pin));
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

/// What the [`Feed`] hands over.
struct Fed {
    pictures: mpsc::Receiver<Next>,
    sounds: mpsc::Receiver<Sound>,
}

async fn run(
    options: Options,
    events: Box<dyn Fn(Event) + Send + Sync>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    fed: Fed,
) -> Result<(), CastError> {
    let host = Arc::new(Host::new(
        options.name,
        Identity::open(&options.identity)?,
        events,
    ));
    let (http, https, rtsp) = (
        listen(HTTP_PORT).await?,
        listen(HTTPS_PORT).await?,
        listen(RTSP_PORT).await?,
    );
    let advertised = advertise(&host)
        .inspect_err(|err| tracing::warn!(%err, "TVs do not find this computer by themselves"))
        .ok();
    host.report_status();

    tokio::spawn(web::serve(Arc::clone(&host), http, https));
    tokio::spawn(rtsp::serve(Arc::clone(&host), rtsp));
    tokio::spawn(video::serve(Arc::clone(&host), fed.pictures));
    tokio::spawn(audio::serve(Arc::clone(&host), fed.sounds));
    tokio::spawn(control::serve(Arc::clone(&host)));
    while let Some(command) = commands.recv().await {
        match command {
            Command::EnterPin(pin) => host.enter_pin(&pin),
            Command::ForgetTvs => {
                if let Err(err) = host.forget_tvs() {
                    tracing::warn!(%err, "the TVs are back when the app starts again");
                }
            }
        }
    }
    if host.end_stream() {
        tokio::time::sleep(FAREWELL).await;
    }
    if let Some(daemon) = advertised
        && let Err(err) = daemon.shutdown()
    {
        tracing::debug!(%err, "ending the announcement to the TVs failed");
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
