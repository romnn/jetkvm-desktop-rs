//! Records the sessions into a file: the video as it arrives, the sound of the other computer, and a
//! microphone of this one.
//!
//! The sessions hand their media to a [`Feed`], which never waits, and one thread does the rest.
//! See [ADR 92](../../../../adr/0092-a-recording-is-what-arrived.md).

mod matroska;
mod sound;
#[cfg(test)]
pub mod tests;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio};
use jetkvm_desktop_client::microphone::GAP;
use jetkvm_desktop_client::session::{EncodedFrame, KEYFRAME_RETRY};
use jetkvm_desktop_video::decode::Pictures;
use parking_lot::Mutex;
use tokio::runtime::Handle;

use self::matroska::{Format, Matroska, PIECE, Source, Track};
use self::sound::{Placed, Stream, frames};
use crate::audio::codec::Decoder;
use crate::audio::microphone::{self, Input, Opened, Reader, Sink, Which};
use crate::pipeline::video_codec;

/// How many pictures and packets wait for the thread before newer ones are lost to the recording: those of
/// three seconds with a microphone, and more without one.
const QUEUE: usize = 1024;

/// How long the pictures go on without a keyframe, to which players jump.
const KEYFRAMES: Duration = Duration::from_secs(60);

/// How long a stream of sound may break off and still go on by its own clock.
const BREAK: Duration = Duration::from_secs(1);

/// How long the end of the app waits for the disk.
const PATIENCE: Duration = Duration::from_secs(2);

/// What the user wants to record.
pub struct Options {
    pub path: PathBuf,
    /// The microphone to record too, if any.
    pub microphone: Option<Which>,
}

/// Takes the path of a recording, whose name has to say what kind of file it is.
pub fn matroska(path: PathBuf) -> Result<PathBuf, &'static str> {
    let extension = path.extension().unwrap_or_default();
    if extension.eq_ignore_ascii_case("mkv") {
        Ok(path)
    } else {
        Err("the recording is a Matroska file, so its name has to end in .mkv")
    }
}

/// What the recording tells the app.
#[derive(Debug)]
pub enum News {
    /// It needs a keyframe to begin with, or for players to jump to.
    KeyframeWanted,
    /// It ended before the viewer, and its thread has logged why.
    BrokeOff,
}

/// What goes into the recording.
enum Item {
    Picture {
        frame: EncodedFrame,
        /// Whether no picture is missing before it.
        contiguous: bool,
    },
    Sound {
        packet: EncodedAudio,
        /// Whether its session handed over another one before.
        follows: bool,
    },
    Voice {
        /// When the first of its samples was recorded.
        recorded: Instant,
        samples: Vec<[f32; 1]>,
    },
    /// The microphone gives nothing more, for this reason.
    MicrophoneFailed(eyre::Report),
    End,
}

/// Where the sessions hand over what is to be recorded.
pub struct Feed {
    items: SyncSender<Item>,
    /// Whether the last picture found no room.
    missed: AtomicBool,
    /// Only the one session in use looks at it.
    keyframes: Mutex<Keyframes>,
    tell: Box<dyn Fn(News) + Send + Sync>,
}

impl std::fmt::Debug for Feed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Feed").finish_non_exhaustive()
    }
}

impl Feed {
    /// Hands over the next picture, or loses it while the disk is behind; never waits.
    ///
    /// It is `contiguous` if none is missing before it, and `follows` if its session handed over another one
    /// before.
    pub fn picture(&self, frame: &EncodedFrame, contiguous: bool, follows: bool) {
        let missed = self.missed.load(Ordering::Relaxed);
        let item = Item::Picture {
            frame: frame.clone(),
            contiguous: contiguous && !missed,
        };
        let is_full = match self.items.try_send(item) {
            Ok(()) => false,
            Err(TrySendError::Full(_)) => true,
            // The recording broke off.
            Err(TrySendError::Disconnected(_)) => return,
        };
        if is_full && !missed {
            tracing::warn!("the disk is too slow for the recording, which misses pictures");
        }
        self.missed.store(is_full, Ordering::Relaxed);
        if self.keyframes.lock().are_due(frame, follows) {
            (self.tell)(News::KeyframeWanted);
        }
    }

    /// Hands over the next packet of sound in the same way.
    pub fn sound(&self, packet: &EncodedAudio, follows: bool) {
        let packet = packet.clone();
        // What finds no room is a gap in the sound, which shows by the next packet's position.
        self.items.try_send(Item::Sound { packet, follows }).ok();
    }
}

/// The keyframes of a session, whoever asked for them.
#[derive(Debug, Default)]
struct Keyframes {
    /// When the last one came.
    last: Option<Instant>,
    /// When the recording asked for the next one.
    asked: Option<Instant>,
}

impl Keyframes {
    /// Notes a picture, and returns whether to ask for a keyframe now: when the session has sent none yet, or
    /// none for a while.
    fn are_due(&mut self, frame: &EncodedFrame, follows: bool) -> bool {
        let now = frame.received;
        let is_past = |time: Option<Instant>, pause| {
            time.is_none_or(|time| now.saturating_duration_since(time) >= pause)
        };
        if !follows {
            *self = Self::default();
        }
        if frame.keyframe {
            self.last = Some(now);
            self.asked = None;
        }
        // One that was asked for is on its way for as long as the decoder gives it.
        let is_due = is_past(self.last, KEYFRAMES) && is_past(self.asked, KEYFRAME_RETRY);
        if is_due {
            self.asked = Some(now);
        }
        is_due
    }
}

/// A recording, which ends when this is dropped.
pub struct Recorder {
    feed: Arc<Feed>,
    /// Gone once it was told to end.
    thread: Option<JoinHandle<eyre::Result<()>>>,
}

impl Recorder {
    /// Starts to record what the [`feed`](Self::feed) gets from its first keyframe on, and hands its news to
    /// `tell`.
    ///
    /// # Errors
    ///
    /// Fails when the file exists or cannot be created, and when the microphone cannot be recorded.
    pub fn start(
        options: Options,
        runtime: &Handle,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> eyre::Result<Self> {
        let Options { path, microphone } = options;
        let files = Files::create(path)?;
        let open = microphone.map(|which| move |sink| microphone::open(&which, sink));
        if open.is_some() {
            runtime.block_on(microphone::permission())?;
        }
        Self::with(files, open, runtime, tell)
    }

    /// Records into these `files`, with the microphone that `open` opens.
    fn with<I: Input>(
        files: Files,
        open: Option<impl FnOnce(Sink) -> eyre::Result<Opened<I>> + Send + 'static>,
        runtime: &Handle,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> eyre::Result<Self> {
        let (items, queue) = mpsc::sync_channel(QUEUE);
        let microphone = open
            .map(|open| listen(open, runtime, items.clone()))
            .transpose()
            .wrap_err("the microphone cannot be recorded")?;
        let feed = Arc::new(Feed {
            items,
            missed: AtomicBool::new(false),
            keyframes: Mutex::default(),
            tell: Box::new(tell),
        });
        let thread = std::thread::Builder::new()
            .name("recording".into())
            .spawn({
                let feed = Arc::clone(&feed);
                move || {
                    let written = Recording::new(files, microphone).write(&queue);
                    if let Err(err) = &written {
                        tracing::error!("the recording broke off: {err:#}");
                        (feed.tell)(News::BrokeOff);
                    }
                    written
                }
            })?;
        Ok(Self {
            feed,
            thread: Some(thread),
        })
    }

    pub fn feed(&self) -> Arc<Feed> {
        Arc::clone(&self.feed)
    }

    /// Ends the recording, and waits a while for the disk to have all of it; fails if it broke off before.
    pub async fn finish(mut self) -> eyre::Result<()> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        let feed = self.feed();
        let end = tokio::task::spawn_blocking(move || end(&feed, thread));
        let Ok(ended) = tokio::time::timeout(PATIENCE, end).await else {
            let problem = "the disk is too slow for the end of the recording, which has no index";
            tracing::error!("{problem}");
            eyre::bail!(problem);
        };
        ended?
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // The thread has logged why it failed.
            end(&self.feed, thread).ok();
        }
    }
}

/// Lets the thread write what it still has, and waits for that.
fn end(feed: &Feed, thread: JoinHandle<eyre::Result<()>>) -> eyre::Result<()> {
    // It may have ended by itself.
    feed.items.send(Item::End).ok();
    let written = thread.join();
    written.unwrap_or_else(|_| Err(eyre::eyre!("the recording crashed")))
}

/// Records from the microphone that `open` opens, on a thread of its own, for as long as somebody takes the
/// `items`; returns its rate once it records.
fn listen<I: Input>(
    open: impl FnOnce(Sink) -> eyre::Result<Opened<I>> + Send + 'static,
    runtime: &Handle,
    items: SyncSender<Item>,
) -> eyre::Result<u32> {
    let (started, outcome) = mpsc::channel();
    runtime.spawn_blocking(move || {
        let reader = Reader::open(open).and_then(|reader| reader.start().map(|()| reader));
        let mut reader = match reader {
            Ok(reader) => reader,
            Err(err) => {
                started.send(Err(err)).ok();
                return;
            }
        };
        started.send(Ok(reader.microphone.rate)).ok();
        loop {
            // Nothing live waits for this thread, so it may wait for the disk.
            let item = match reader.next_block() {
                Ok(None) => continue,
                Ok(Some(block)) => Item::Voice {
                    recorded: block.recorded,
                    samples: block.samples().iter().map(|&sample| [sample]).collect(),
                },
                Err(err) => Item::MicrophoneFailed(err),
            };
            let is_over = matches!(item, Item::MicrophoneFailed(_));
            if items.send(item).is_err() || is_over {
                return;
            }
        }
    });
    outcome.recv()?
}

/// The files of a recording: the one that the user named, and those after it.
struct Files {
    path: PathBuf,
    /// The first one, until there is something to write.
    first: Option<File>,
    /// How many there are, whether or not they are of this recording.
    count: u32,
}

impl Files {
    fn create(path: PathBuf) -> eyre::Result<Self> {
        let first =
            create(&path).wrap_err_with(|| format!("cannot record into {}", path.display()))?;
        Ok(Self {
            path,
            first: Some(first),
            count: 1,
        })
    }

    /// Returns the next file, which is empty.
    fn next(&mut self) -> eyre::Result<File> {
        if let Some(first) = self.first.take() {
            return Ok(first);
        }
        let stem = self.path.file_stem().unwrap_or_default().display();
        loop {
            self.count += 1;
            let path = self
                .path
                .with_file_name(format!("{stem}-{}.mkv", self.count));
            match create(&path) {
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                file => {
                    return file.wrap_err_with(|| format!("cannot record into {}", path.display()));
                }
            }
        }
    }
}

impl Drop for Files {
    /// Removes the file of a recording without a picture, so that the next one can have its name.
    fn drop(&mut self) {
        if self.first.take().is_some()
            && let Err(err) = std::fs::remove_file(&self.path)
        {
            tracing::warn!(%err, "the empty recording stays");
        }
    }
}

/// Creates a file that only the user can read, as it has whatever the screen shows.
fn create(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    // On Windows, the folder decides who can read it.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// What the thread has of a recording.
struct Recording {
    files: Files,
    /// The rate of the microphone, if that is recorded.
    microphone: Option<u32>,
    /// When the first file began, from which the sound counts.
    began: Option<Instant>,
    /// The file that is being written, once there was a keyframe.
    current: Option<Current>,
    pictures: Option<Pictures>,
    /// Whether a picture is missing, so that the file can only go on with a keyframe.
    needs_keyframe: bool,
    sound: Option<Sound>,
    voice: Option<Voice>,
}

struct Current {
    file: Matroska,
    format: Format,
    began: Instant,
    /// The same in frames of the recording.
    start: u64,
}

/// The sound of a session.
struct Sound {
    codec: AudioCodec,
    decoder: Decoder,
    stream: Stream<2>,
    /// The position of the packet that follows on the last one.
    next: u64,
}

/// What the microphone records without a break.
struct Voice {
    stream: Stream<1>,
    /// When its last sample ended.
    end: Instant,
}

impl Recording {
    fn new(files: Files, microphone: Option<u32>) -> Self {
        Self {
            files,
            microphone,
            began: None,
            current: None,
            pictures: None,
            needs_keyframe: true,
            sound: None,
            voice: None,
        }
    }

    /// Writes what comes through the `queue` until its end.
    fn write(mut self, queue: &Receiver<Item>) -> eyre::Result<()> {
        loop {
            match queue.recv_timeout(PIECE) {
                Ok(Item::Picture { frame, contiguous }) => self.picture(&frame, contiguous)?,
                Ok(Item::Sound { packet, follows }) => self.sound(&packet, follows)?,
                Ok(Item::Voice { recorded, samples }) => self.voice(recorded, &samples)?,
                Ok(Item::MicrophoneFailed(err)) => {
                    self.finish(Instant::now())?;
                    return Err(err);
                }
                Ok(Item::End) | Err(RecvTimeoutError::Disconnected) => {
                    return self.finish(Instant::now());
                }
                Err(RecvTimeoutError::Timeout) => self.advance(Instant::now())?,
            }
        }
    }

    /// Lets the file go on to `now`, also while nothing comes.
    fn advance(&mut self, now: Instant) -> eyre::Result<()> {
        if let Some(Current { file, began, .. }) = &mut self.current {
            file.advance(now.saturating_duration_since(*began))?;
        }
        Ok(())
    }

    fn picture(&mut self, frame: &EncodedFrame, contiguous: bool) -> eyre::Result<()> {
        self.needs_keyframe |= !contiguous;
        let codec = video_codec(frame.codec);
        let pictures = self.pictures.take_if(|pictures| pictures.codec() == codec);
        let pictures = self
            .pictures
            .insert(pictures.unwrap_or_else(|| Pictures::new(codec)));
        let unit = match pictures.take(&frame.data, frame.keyframe) {
            Ok(Some(unit)) => unit,
            Ok(None) => return Ok(()),
            Err(err) => {
                tracing::debug!(%err, "a picture cannot be recorded");
                self.needs_keyframe = true;
                return Ok(());
            }
        };
        if frame.keyframe {
            self.needs_keyframe = false;
            let format = Format::read(codec, &unit)?;
            let goes_on = |current: &Current| current.format.shows_like(&format);
            if !self.current.as_ref().is_some_and(goes_on) {
                self.begin(format, frame.handed_over)?;
            }
        }
        if let Some(Current { file, began, .. }) = &mut self.current
            && !self.needs_keyframe
        {
            let time = frame.received.saturating_duration_since(*began);
            file.picture(time, frame.keyframe, &unit)?;
        }
        Ok(())
    }

    /// Goes on in the next file from `now` on.
    fn begin(&mut self, format: Format, now: Instant) -> eyre::Result<()> {
        let sound = if let Some(Current { file, began, .. }) = self.current.take() {
            file.close(now.saturating_duration_since(began))?
        } else {
            let microphone = self.microphone.map(|_| Track::new(Source::Microphone));
            let computer = Track::new(Source::Computer);
            std::iter::once(computer).chain(microphone).collect()
        };
        let began = *self.began.get_or_insert(now);
        self.current = Some(Current {
            file: Matroska::new(self.files.next()?, &format, sound)?,
            format,
            began: now,
            start: frames(now.saturating_duration_since(began)),
        });
        Ok(())
    }

    fn sound(&mut self, packet: &EncodedAudio, follows: bool) -> eyre::Result<()> {
        let (Some(current), Some(began)) = (&mut self.current, self.began) else {
            return Ok(());
        };
        let codec = packet.codec;
        let rate = codec.sample_rate();
        let arrived = frames(packet.received.saturating_duration_since(began));
        // The same stream goes on, also after packets that are missing or silence that was not sent.
        let missing = self.sound.as_ref().and_then(|sound| {
            let missing = packet.position.checked_sub(sound.next)?;
            let most = BREAK.as_secs() * u64::from(rate);
            (follows && sound.codec == codec && missing <= most).then_some(missing)
        });
        let sound = match (&mut self.sound, missing) {
            (Some(sound), Some(missing)) => {
                sound.stream.skip(missing);
                sound
            }
            (sound, _) => sound.insert(Sound {
                codec,
                decoder: Decoder::new(codec),
                stream: Stream::new(rate, arrived)?,
                next: 0,
            }),
        };
        let mut samples = Vec::new();
        sound.decoder.decode(&packet.data, &mut samples);
        sound.next = packet.position + samples.len() as u64;
        current.add(Source::Computer, &mut sound.stream, &samples, arrived);
        self.advance(packet.received)
    }

    fn voice(&mut self, recorded: Instant, samples: &[[f32; 1]]) -> eyre::Result<()> {
        let (Some(current), Some(began), Some(rate)) =
            (&mut self.current, self.began, self.microphone)
        else {
            return Ok(());
        };
        let arrived = frames(recorded.saturating_duration_since(began));
        // The system hands over the parts of one recording a little early or late.
        let goes_on = |voice: &Voice| recorded.saturating_duration_since(voice.end) <= GAP;
        let end = recorded + microphone::length(samples.len(), rate);
        let voice = match &mut self.voice {
            Some(voice) if goes_on(voice) => voice,
            voice => voice.insert(Voice {
                stream: Stream::new(rate, arrived)?,
                end,
            }),
        };
        voice.end = end;
        current.add(Source::Microphone, &mut voice.stream, samples, arrived);
        self.advance(recorded)
    }

    /// Ends the last file, if there is one, with all the sound there is by `now`.
    fn finish(&mut self, now: Instant) -> eyre::Result<()> {
        if let Some(Current { file, began, .. }) = self.current.take() {
            let end = now.saturating_duration_since(began);
            let end = end.max(file.end_of_sound());
            file.close(end)?;
        }
        Ok(())
    }
}

impl Current {
    /// Adds the next `samples` of a `stream`, which have `arrived` then.
    fn add<const CHANNELS: usize>(
        &mut self,
        source: Source,
        stream: &mut Stream<CHANNELS>,
        samples: &[[f32; CHANNELS]],
        arrived: u64,
    ) {
        // Nothing of a stream is left out, so what belongs before the end of the track goes behind it.
        let floor = self.start + self.file.end(source);
        let Placed { at, frames } = stream.take(samples, arrived, floor);
        self.file
            .sound(source, at - self.start, frames.as_flattened());
    }
}
