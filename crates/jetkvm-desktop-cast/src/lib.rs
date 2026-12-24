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

mod moonlight;
mod pictures;
mod sounds;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::pictures::Pictures;
use crate::sounds::Sounds;

pub use moonlight::IdentityError;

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

impl<P> Worker<P> {
    /// Follows the commands until nobody is left to give one.
    async fn run(mut self) {
        while let Some(command) = self.commands.recv().await {
            let ended = match command {
                Command::Switch(true) => self.serve_tvs().await,
                Command::Switch(false) => Ok(()),
                // It was switched off or failed just before; the next time begins without them.
                Command::ForgetTvs => {
                    self.forgetting = true;
                    continue;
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
}
