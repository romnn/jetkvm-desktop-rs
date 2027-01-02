//! Streams encoded video, and sound, to a TV.
//!
//! There are two ways to one, and one TV plays at a time:
//!
//! - A TV that runs [Moonlight](https://moonlight-stream.org), an app for playing games from
//!   another computer with little delay, finds this computer by itself, pairs with it by the PIN
//!   the TV shows, and gets the pictures as they are, and the sound, encrypted.
//!   The protocol follows [moonshine](https://github.com/hgaiser/moonshine), a host under the
//!   BSD 2-Clause License, copyright (c) 2024 Hans Gaiser.
//! - A TV that takes AirPlay or Google Cast needs no app: this computer finds it and plays on it
//!   when told to, through [tvpipe](https://github.com/mitsuhiko/tvpipe).
//!   That takes H.264 only.
//!
//! A [`Cast`] runs on a thread of its own, and feeding it never waits: a TV or network that
//! cannot keep up loses pictures, and whoever feeds them does not notice.

mod claim;
mod moonlight;
mod pictures;
mod playback;
mod receivers;
mod refresh;
mod report;
mod sounds;
mod worker;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use jetkvm_desktop_cast_calibration::SoundLag;

use tokio::sync::{mpsc, watch};

use crate::claim::Claim;
use crate::pictures::Pictures;
use crate::receivers::{Pairings, Receivers};
use crate::sounds::Sounds;
use crate::worker::Worker;

/// How many pictures wait for the TV before newer ones are dropped.
const PICTURES: usize = 8;
/// The same for the sound, of 20 ms each.
const SOUNDS: usize = 8;

/// How long the TV gets to hear that the stream ended.
const FAREWELL: Duration = Duration::from_millis(100);

/// How long dropping a [`Cast`] waits for all it has to do at the end.
const QUIT: Duration = Duration::from_millis(300);

/// How long the user has to enter the PIN a TV shows.
const PIN_TIMEOUT: Duration = Duration::from_secs(180);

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

/// A TV's question for the PIN it shows, by its number among all there ever were, so that none is
/// taken for another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinRequest(pub u64);

/// What the TVs do with a [`Cast`] that is there for them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The TV that waits for its PIN, for [`Cast::enter_pin`].
    pub pairing: Option<PinRequest>,
    /// Why no TV with Moonlight can play the stream, while those that need no app can.
    pub moonlight: Option<MoonlightError>,
    /// The TVs on the network that need no app, for [`Cast::play`].
    pub found: Vec<Tv>,
    /// The TV that plays the stream, or is about to.
    pub playing: Option<Playing>,
}

/// Why a copy of the program cannot have the TVs, which only one of them can at a time.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaimError {
    /// Another copy has them.
    #[error("another window of this app has the TVs")]
    Elsewhere,
    /// The file that settles it cannot be locked.
    #[error("{path} cannot be locked: {reason}")]
    Lock {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        reason: String,
    },
}

/// Why no TV with Moonlight can play the stream.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MoonlightError {
    /// Another program has this port, which is tried again every few seconds.
    #[error("another program uses port {0}")]
    TakenPort(u16),
    /// The file with this computer's identity and its paired TVs cannot be read, written or
    /// used, in the words of what failed.
    ///
    /// It is tried again when the TVs are forgotten, and when somebody looks at them again.
    #[error("{0}")]
    Identity(String),
}

/// A TV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tv {
    /// What tells it from every other one, also from those with the same name.
    pub id: String,
    /// The name its owner gave it, or its address when it came with Moonlight.
    pub name: String,
}

/// The TV that plays the stream, or is about to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playing {
    /// Which one it is.
    pub tv: Tv,
    /// Whether it plays already.
    pub stage: Stage,
    /// Whether it plays H.264 only and was fed something else, which has to change until it is
    /// done.
    pub needs_h264: bool,
    /// Whether it plays the sound, which a TV may not take, and goes on with through a gap in the pictures.
    pub has_sound: bool,
    /// Whether it plays the [`Show::Test`] in the place of the stream.
    pub is_test: bool,
}

/// What a TV is to play.
#[derive(Debug, Clone)]
pub enum Show {
    /// The stream from the feed.
    Stream {
        /// How far the TV puts its sound behind its picture, which the times make up for.
        sound_lag: SoundLag,
    },
    /// The test that says how far that is.
    Test {
        /// How much sooner than its flash each beep is sent, which may change while it plays.
        sound_lag: watch::Receiver<SoundLag>,
    },
}

/// How far a TV is that is to play the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// It does not show anything yet.
    Connecting,
    /// It plays.
    Streaming,
}

/// A TV that does not play the stream it was to play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Its name.
    pub tv: String,
    /// What went wrong.
    pub reason: TvError,
}

/// Why a TV does not play the stream.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TvError {
    /// It does not answer, or not any more.
    #[error("the TV does not answer")]
    Gone,
    /// It is not paired with this computer, though it was just now.
    #[error("the TV does not accept the pairing")]
    Unpaired,
    /// The PIN was not the one it shows.
    #[error("the PIN was not right")]
    WrongPin,
    /// It showed the PIN for as long as it does.
    #[error("the pairing ended before it was done, so try again and enter the PIN soon")]
    PinExpired,
    /// Another TV waits for its PIN.
    #[error("another TV waits for its PIN")]
    OtherPin,
    /// It is protected by a password.
    #[error("the TV asks for an AirPlay password, which is not supported")]
    Password,
    /// It takes AirPlay only from its owner or the members of its Apple Home.
    #[error("the TV's AirPlay settings do not allow this computer")]
    NotAllowed,
    /// It takes AirPlay only with Apple's copy protection.
    #[error("the TV requires FairPlay, which this build does not have")]
    FairPlay,
    /// It waited for a picture it can start at, and none came for too long.
    #[error("no H.264 picture came from the JetKVM, the only video the TV takes")]
    NoPicture,
    /// Anything else, in the words of the library that speaks to it.
    #[error("{0}")]
    Other(String),
}

/// What a [`Cast`] tells whoever started it.
///
/// The last of [`On`](Self::On), [`Waiting`](Self::Waiting) and [`Off`](Self::Off) is how it is
/// doing.
#[derive(Debug)]
pub enum Event {
    /// It is there for the TVs, or what they do with it changed.
    On(Status),
    /// It is to be there for the TVs, but cannot have them yet, which it tries again meanwhile.
    Waiting(ClaimError),
    /// Nothing is there for the TVs any more.
    Off,
    /// A TV does not play the stream it was to play.
    Failed(Failure),
    /// The TVs were to be forgotten, and are, or why some may still be paired.
    Forgot(Result<(), String>),
    /// A TV needs a keyframe to start or go on.
    KeyframeWanted,
}

/// Why a [`Cast`] cannot start.
#[derive(Debug, thiserror::Error)]
pub enum CastError {
    /// The thread or its runtime cannot start.
    #[error("starting the thread for the TVs failed")]
    Thread(#[source] std::io::Error),
}

/// What a [`Cast`] needs to know.
#[derive(Debug, Clone)]
pub struct Options {
    /// The name the TVs show.
    pub name: String,
    /// The file that holds this computer's identity and the TVs paired with Moonlight.
    pub identity: PathBuf,
    /// The folder for the same of the TVs that need no app, which holds nothing else.
    pub pairings: PathBuf,
}

/// What the thread is told, which it does in this order.
enum Command {
    Look(bool),
    EnterPin { request: PinRequest, pin: String },
    Play { tv: Tv, show: Show },
    Stop,
    ForgetTvs,
}

/// A computer the TVs on the network can play the stream of, while somebody looks at them or one plays.
///
/// Its thread alone knows how it is doing, and tells with an [`Event`].
/// Dropping it waits a moment for the TV that plays the stream to hear that it ended.
#[derive(Debug)]
pub struct Cast {
    /// Only gone once it is being dropped, which ends the thread.
    commands: Option<mpsc::UnboundedSender<Command>>,
    /// Told when the thread ends.
    ended: std::sync::mpsc::Receiver<()>,
}

impl Drop for Cast {
    fn drop(&mut self) {
        self.commands = None;
        // It may wait for a TV that does not answer, which is no reason to keep the program.
        if let Err(RecvTimeoutError::Timeout) = self.ended.recv_timeout(QUIT) {
            tracing::debug!("the thread for the TVs did not end in time");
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
    /// Hands over the next picture, or drops it while the thread is behind or no TV plays;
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
    /// Starts the thread, not there for the TVs yet, which reports to `events`; returns also where the
    /// pictures and the sound go.
    ///
    /// `decode` turns a packet of sound that was fed into samples, on the thread and only while
    /// a TV plays.
    /// Its second argument tells whether the packet was fed right after the one it decoded
    /// last: packets are left out while no TV plays and when the TV is behind, and a decoder
    /// that predicts from one packet to the next has to start anew after that.
    /// The third is the rate the samples must have, or `None` for the packet's own.
    ///
    /// `events` runs on the thread too, and has to return at once.
    ///
    /// # Errors
    ///
    /// Returns [`CastError::Thread`] when the thread cannot start.
    /// Whatever fails later is in the [`Status`], and ends at most one way to the TVs.
    pub fn start<P: Send + 'static>(
        options: Options,
        decode: impl FnMut(P, bool, Option<u32>) -> Sound + Send + 'static,
        events: impl Fn(Event) + Send + 'static,
    ) -> Result<(Self, Feed<P>), CastError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(CastError::Thread)?;
        let (commands, received) = mpsc::unbounded_channel();
        let (pictures, fed_pictures) = Queue::new(PICTURES);
        let (sounds, fed_sounds) = Queue::new(SOUNDS);
        let pairings = Pairings::new(options.pairings);
        let worker = Worker {
            name: options.name,
            claim: Claim::new(options.identity.with_extension("lock")),
            identity: options.identity,
            receivers: Receivers::new(Arc::clone(&pairings)),
            pairings,
            events: Box::new(events),
            commands: received,
            pictures: Pictures::new(fed_pictures),
            sounds: Sounds {
                fed: fed_sounds,
                decode: Box::new(decode),
                next: None,
            },
        };
        let (end, ended) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("cast".into())
            .spawn(move || {
                runtime.block_on(worker.run());
                // What still runs beside the thread waits for a TV that is slow to answer.
                runtime.shutdown_background();
                end.send(())
            })
            .map_err(CastError::Thread)?;
        let cast = Self {
            commands: Some(commands),
            ended,
        };
        Ok((cast, Feed { pictures, sounds }))
    }

    /// Looks for the TVs on the network and lets them play the stream, or stops that once none plays any
    /// more; never waits.
    ///
    /// The thread tells with [`Event::On`] or [`Event::Off`] what became of it.
    pub fn look(&self, looks: bool) {
        self.send(Command::Look(looks));
    }

    /// Enters the PIN that the TV of `request` shows, the one of [`Status::pairing`].
    pub fn enter_pin(&self, request: PinRequest, pin: String) {
        self.send(Command::EnterPin { request, pin });
    }

    /// Plays the `show` on this TV of [`Status::found`], in place of any other.
    pub fn play(&self, tv: Tv, show: Show) {
        self.send(Command::Play { tv, show });
    }

    /// Ends the stream, on whichever TV it plays.
    pub fn stop(&self) {
        self.send(Command::Stop);
    }

    /// Forgets every paired TV, and ends the stream.
    ///
    /// [`Event::Forgot`] tells whether that worked, from when on none of them plays again without
    /// pairing anew.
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

/// Replaces the file at `path` in one step, readable by its owner alone.
fn replace_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(directory)?;
    // A temporary file is its owner's alone on Unix, and lies in the user's own directory on
    // Windows.
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moonlight::identity::Identity;
    use googletest::prelude::*;

    /// Whoever drops it gets on while the thread is still busy.
    #[test]
    fn dropping_it_does_not_wait_for_a_busy_thread() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let options = Options {
            name: "JetKVM".into(),
            identity: directory.path().join("computer.pem"),
            pairings: directory.path().join("tvs"),
        };
        let silence = |(), _, _| Sound {
            samples: Vec::new(),
            rate: 48_000,
        };
        let (busy, is_busy) = std::sync::mpsc::channel();
        let (let_go, held) = std::sync::mpsc::channel();
        let (cast, _feed) = Cast::start(options, silence, move |_| {
            busy.send(()).ok();
            // The limit ends a drop that waits for the thread, which would never let it go.
            held.recv_timeout(100 * QUIT).ok();
        })?;
        // It reports that it is off, which keeps it busy.
        cast.look(false);
        is_busy.recv()?;

        std::mem::drop(cast);
        // The thread has not ended, as it still listens.
        assert_that!(let_go.send(()), ok(eq(())));
        Ok(())
    }

    /// The TVs are forgotten over both ways to one, also while nobody looks at them.
    #[test]
    fn forgetting_needs_nobody_to_look() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let options = Options {
            name: "JetKVM".into(),
            identity: directory.path().join("computer.pem"),
            pairings: directory.path().join("tvs"),
        };
        // A TV with Moonlight is paired, and tvpipe has kept one that needs no app.
        let identity = || Identity::open(&options.identity);
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        identity()?.pair(tv.certificate().clone())?;
        let tv = tv.certificate().der();
        assert_that!(identity()?.is_paired(tv), eq(true));
        std::fs::create_dir(&options.pairings)?;
        std::fs::write(options.pairings.join("credentials.txt"), "a TV")?;

        let silence = |(), _, _| Sound {
            samples: Vec::new(),
            rate: 48_000,
        };
        let (told, events) = std::sync::mpsc::channel();
        let tell = move |event| {
            told.send(event).ok();
        };
        let (mut cast, _feed) = Cast::start(options.clone(), silence, tell)?;
        cast.forget_tvs();
        // The program ends, and the thread with it once it has done what it was told.
        cast.commands = None;
        cast.ended.recv_timeout(Duration::from_secs(10))?;

        assert_that!(events.recv()?, pat!(Event::Forgot(ok(anything()))));
        assert_that!(identity()?.is_paired(tv), eq(false));
        assert_that!(options.pairings.exists(), eq(false));
        Ok(())
    }
}
