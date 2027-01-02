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
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use crossbeam_channel::{Receiver, RecvTimeoutError, SendTimeoutError, Sender, TrySendError};
use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio};
use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::microphone::GAP;
use jetkvm_desktop_client::session::{EncodedFrame, KEYFRAME_RETRY};
use jetkvm_desktop_video::decode::Pictures;
use parking_lot::Mutex;
use tokio::runtime::Handle;

use self::matroska::{Format, Matroska, OVERDUE, PIECE, Source, Track};
use self::sound::{Placed, Stream, frames};
use crate::audio::codec::Decoder;
use crate::audio::microphone::{self, Input, Opened, Reader, Sink, Which};
use crate::pipeline::video_codec;

/// How many pictures and packets wait for the thread before newer ones are lost to the recording: those of
/// three seconds with a microphone, and more without one.
const QUEUE: usize = 1024;

/// How long the pictures of OS Services go on without a keyframe, to which players jump.
const KEYFRAMES: Duration = Duration::from_secs(5);

/// The same through a JetKVM, which sends one every ten seconds by itself and holds up the picture when it is asked.
const JETKVM_KEYFRAMES: Duration = Duration::from_secs(60);

/// How long a stream of sound may break off and still go on by its own clock.
const BREAK: Duration = Duration::from_secs(1);

/// How long opening the microphone may take, which then has some seconds to give its first samples.
const OPENING: Duration = Duration::from_secs(10);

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
        gap: Gap,
    },
    Sound {
        packet: EncodedAudio,
        /// Whether its session handed over none before that is here.
        begins: bool,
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

/// What is missing between a picture and the one before it, by how much of that the next one can use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    #[default]
    None,
    /// Pictures of the same session.
    Loss,
    /// Another session, whose parameter sets say nothing of this one.
    Session,
}

/// Where the sessions hand over what is to be recorded.
pub struct Feed {
    items: Sender<Item>,
    /// How many items found no room, as far as the log does not say so.
    lost: Arc<AtomicU32>,
    /// Only the one session in use looks at it.
    progress: Mutex<Progress>,
    tell: Arc<Tell>,
}

/// Takes the news of the recording.
type Tell = dyn Fn(News) + Send + Sync;

/// What the recording still has to learn with the next item that finds room, and the keyframes so far.
#[derive(Default)]
struct Progress {
    gap: Gap,
    begins: bool,
    keyframes: Keyframes,
}

impl std::fmt::Debug for Feed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Feed").finish_non_exhaustive()
    }
}

impl Feed {
    /// Hands over the next picture from this `kind` of machine, or loses it while the disk is behind; never waits.
    ///
    /// It is `contiguous` if none is missing before it, and `follows` if its session handed over another one
    /// before.
    pub fn picture(&self, frame: &EncodedFrame, kind: Kind, contiguous: bool, follows: bool) {
        let mut progress = self.progress.lock();
        let gap = match (follows, contiguous) {
            (false, _) => Gap::Session,
            (true, false) => Gap::Loss,
            (true, true) => Gap::None,
        };
        let gap = progress.gap.max(gap);
        let item = Item::Picture {
            frame: frame.clone(),
            gap,
        };
        match self.items.try_send(item) {
            Ok(()) => progress.gap = Gap::None,
            Err(TrySendError::Full(_)) => {
                progress.gap = gap.max(Gap::Loss);
                self.lost.fetch_add(1, Ordering::Relaxed);
            }
            // The recording broke off.
            Err(TrySendError::Disconnected(_)) => return,
        }
        if progress.keyframes.are_due(frame, kind, follows) {
            (self.tell)(News::KeyframeWanted);
        }
    }

    /// Hands over the next packet of sound in the same way.
    pub fn sound(&self, packet: &EncodedAudio, follows: bool) {
        let mut progress = self.progress.lock();
        progress.begins |= !follows;
        let packet = packet.clone();
        let begins = progress.begins;
        // The gap in the sound shows by the next packet's position.
        match self.items.try_send(Item::Sound { packet, begins }) {
            Ok(()) => progress.begins = false,
            Err(_) => {
                self.lost.fetch_add(1, Ordering::Relaxed);
            }
        }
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
    fn are_due(&mut self, frame: &EncodedFrame, kind: Kind, follows: bool) -> bool {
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
        let pause = match kind {
            Kind::Computer => KEYFRAMES,
            Kind::JetKvm => JETKVM_KEYFRAMES,
        };
        // One that was asked for is on its way for as long as the decoder gives it.
        let is_due = is_past(self.last, pause) && is_past(self.asked, KEYFRAME_RETRY);
        if is_due {
            self.asked = Some(now);
        }
        is_due
    }
}

/// A recording, until it is [finished](Self::finish).
pub struct Recorder {
    feed: Arc<Feed>,
    /// Says how it ended, once it did.
    ended: Receiver<eyre::Result<()>>,
}

impl Recorder {
    /// Starts to record what the [`feed`](Self::feed) gets from its first keyframe on, and hands its news to
    /// `tell`.
    ///
    /// # Errors
    ///
    /// Fails when the file exists or cannot be created, and when nothing comes from the microphone.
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
        let (items, queue) = crossbeam_channel::bounded(QUEUE);
        let microphone = open
            .map(|open| listen(open, runtime, items.clone()))
            .transpose()
            .wrap_err("the microphone cannot be recorded")?;
        let tell: Arc<Tell> = Arc::new(tell);
        let lost = Arc::<AtomicU32>::default();
        let (end, ended) = crossbeam_channel::bounded(1);
        // The app may end without this thread, which a disk can hold for as long as it likes.
        std::thread::Builder::new()
            .name("recording".into())
            .spawn({
                let tell = Arc::clone(&tell);
                let recording = Recording::new(files, microphone, Arc::clone(&lost));
                move || {
                    let written = recording.write(&queue);
                    if let Err(err) = &written {
                        tracing::error!("the recording broke off: {err:#}");
                        tell(News::BrokeOff);
                    }
                    end.send(written).ok();
                }
            })?;
        let feed = Arc::new(Feed {
            items,
            lost,
            progress: Mutex::default(),
            tell,
        });
        Ok(Self { feed, ended })
    }

    pub fn feed(&self) -> Arc<Feed> {
        Arc::clone(&self.feed)
    }

    /// Ends the recording, and waits for the disk to have all of it, but no longer than the `patience` lasts.
    ///
    /// # Errors
    ///
    /// Fails if it broke off before, or the disk did not have all of it in time.
    pub fn finish(self, patience: Duration) -> eyre::Result<()> {
        let deadline = Instant::now() + patience;
        let sent = self.feed.items.send_deadline(Item::End, deadline);
        let ended = match sent {
            Err(SendTimeoutError::Timeout(_)) => Err(RecvTimeoutError::Timeout),
            // It may have ended by itself.
            Ok(()) | Err(SendTimeoutError::Disconnected(_)) => self.ended.recv_deadline(deadline),
        };
        ended.unwrap_or_else(|err| {
            let problem = match err {
                RecvTimeoutError::Timeout => "the disk was too slow for the end of the recording",
                RecvTimeoutError::Disconnected => "the recording crashed",
            };
            tracing::error!("{problem}");
            Err(eyre::eyre!(problem))
        })
    }
}

/// Records from the microphone that `open` opens, on a thread of its own, for as long as somebody takes the
/// `items`; returns its rate once the first ones are there.
fn listen<I: Input>(
    open: impl FnOnce(Sink) -> eyre::Result<Opened<I>> + Send + 'static,
    runtime: &Handle,
    items: Sender<Item>,
) -> eyre::Result<u32> {
    let (started, outcome) = crossbeam_channel::bounded(1);
    runtime.spawn_blocking(move || {
        let first = Reader::open(open).and_then(|mut reader| {
            reader.start()?;
            // Some systems say only now that it does not work.
            let first = loop {
                if let Some(block) = reader.next_block()? {
                    break block;
                }
            };
            Ok((reader, first))
        });
        let (mut reader, first) = match first {
            Ok(first) => first,
            Err(err) => {
                started.send(Err(err)).ok();
                return;
            }
        };
        started.send(Ok(reader.microphone.rate)).ok();
        let mut next = Ok(Some(first));
        loop {
            // Nothing live waits for this thread, so it may wait for the disk.
            let sent = match next {
                Ok(None) => Ok(()),
                Ok(Some(block)) => items.send(Item::Voice {
                    recorded: block.recorded,
                    samples: block.samples().iter().map(|&sample| [sample]).collect(),
                }),
                Err(err) => {
                    items.send(Item::MicrophoneFailed(err)).ok();
                    return;
                }
            };
            if sent.is_err() {
                return;
            }
            next = reader.next_block();
        }
    });
    let started = outcome.recv_timeout(OPENING);
    started.wrap_err("the system does not open it")?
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
    ///
    /// One with something in it is another file, which somebody put there since.
    fn drop(&mut self) {
        let is_empty = |path| std::fs::symlink_metadata(path).is_ok_and(|file| file.len() == 0);
        if self.first.take().is_some()
            && is_empty(&self.path)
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
    /// What the [`Feed`] counts.
    lost: Arc<AtomicU32>,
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
    fn new(files: Files, microphone: Option<u32>, lost: Arc<AtomicU32>) -> Self {
        Self {
            files,
            microphone,
            began: None,
            current: None,
            pictures: None,
            needs_keyframe: true,
            lost,
            sound: None,
            voice: None,
        }
    }

    /// Writes what comes through the `queue` until its end.
    fn write(mut self, queue: &Receiver<Item>) -> eyre::Result<()> {
        loop {
            match queue.recv_timeout(PIECE) {
                Ok(Item::Picture { frame, gap }) => self.picture(&frame, gap)?,
                Ok(Item::Sound { packet, begins }) => self.sound(&packet, begins)?,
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
        let (Some(current), Some(began)) = (&mut self.current, self.began) else {
            return Ok(());
        };
        // A stream that is over hands over its last samples before silence takes their place.
        let over = frames(now.saturating_duration_since(began + OVERDUE));
        if let Some(mut sound) = self.sound.take_if(|sound| sound.stream.end() < over) {
            current.finish(Source::Computer, &mut sound.stream);
        }
        if let Some(mut voice) = self.voice.take_if(|voice| voice.stream.end() < over) {
            current.finish(Source::Microphone, &mut voice.stream);
        }
        let time = now.saturating_duration_since(current.began);
        current.file.advance(time)
    }

    fn picture(&mut self, frame: &EncodedFrame, gap: Gap) -> eyre::Result<()> {
        self.advance(frame.received)?;
        self.needs_keyframe |= gap != Gap::None;
        let codec = video_codec(frame.codec);
        let pictures = self
            .pictures
            .take_if(|pictures| gap != Gap::Session && pictures.codec() == codec);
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
            self.report_loss();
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
        self.drain();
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

    /// Says once what the disk was too slow for, at the next keyframe or the end.
    fn report_loss(&self) {
        let lost = self.lost.swap(0, Ordering::Relaxed);
        if lost > 0 {
            tracing::warn!(
                "the disk was too slow for {lost} pictures and packets of sound, which the recording misses"
            );
        }
    }

    fn sound(&mut self, packet: &EncodedAudio, begins: bool) -> eyre::Result<()> {
        self.advance(packet.received)?;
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
            (!begins && sound.codec == codec && missing <= most).then_some(missing)
        });
        if let Some(sound) = &mut self.sound
            && missing != Some(0)
        {
            current.finish(Source::Computer, &mut sound.stream);
        }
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
        Ok(())
    }

    fn voice(&mut self, recorded: Instant, samples: &[[f32; 1]]) -> eyre::Result<()> {
        self.advance(recorded)?;
        let (Some(current), Some(began), Some(rate)) =
            (&mut self.current, self.began, self.microphone)
        else {
            return Ok(());
        };
        let arrived = frames(recorded.saturating_duration_since(began));
        let end = recorded + microphone::length(samples.len(), rate);
        // The system hands over the parts of one recording a little early or late.
        let is_over = |voice: &mut Voice| recorded.saturating_duration_since(voice.end) > GAP;
        if let Some(mut voice) = self.voice.take_if(is_over) {
            current.finish(Source::Microphone, &mut voice.stream);
        }
        let voice = match &mut self.voice {
            Some(voice) => voice,
            voice => voice.insert(Voice {
                stream: Stream::new(rate, arrived)?,
                end,
            }),
        };
        voice.end = end;
        current.add(Source::Microphone, &mut voice.stream, samples, arrived);
        Ok(())
    }

    /// Ends the last file, if there is one, with all the sound there is by `now`.
    fn finish(&mut self, now: Instant) -> eyre::Result<()> {
        self.report_loss();
        self.advance(now)?;
        self.drain();
        if let Some(Current { file, began, .. }) = self.current.take() {
            let end = now.saturating_duration_since(began);
            let end = end.max(file.end_of_sound());
            file.close(end)?;
        }
        Ok(())
    }

    /// Adds what both streams still have of their samples, before the file ends.
    fn drain(&mut self) {
        let Some(current) = &mut self.current else {
            return;
        };
        if let Some(sound) = &mut self.sound {
            current.finish(Source::Computer, &mut sound.stream);
        }
        if let Some(voice) = &mut self.voice {
            current.finish(Source::Microphone, &mut voice.stream);
        }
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
        let placed = stream.take(samples, arrived, self.floor(source));
        self.place(source, &placed);
    }

    /// Adds what the `stream` still has of its samples.
    fn finish<const CHANNELS: usize>(&mut self, source: Source, stream: &mut Stream<CHANNELS>) {
        let placed = stream.finish(self.floor(source));
        self.place(source, &placed);
    }

    /// Returns where the track ends, in frames since the recording began.
    ///
    /// Nothing of a stream is left out, so what belongs before that goes behind it.
    fn floor(&self, source: Source) -> u64 {
        self.start + self.file.end(source)
    }

    fn place<const CHANNELS: usize>(&mut self, source: Source, placed: &Placed<CHANNELS>) {
        let Placed { at, frames } = placed;
        self.file
            .sound(source, at - self.start, frames.as_flattened());
    }
}
