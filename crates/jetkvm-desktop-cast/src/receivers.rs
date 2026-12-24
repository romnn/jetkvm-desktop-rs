//! TVs that take the stream without an app, over AirPlay or Google Cast.
//!
//! Here this computer finds the TV and connects to it, which is the other way round than with
//! Moonlight.
//! [tvpipe](https://github.com/mitsuhiko/tvpipe) speaks both protocols, on threads of its own.
//! What of it can block for seconds, such as the end of a stream, runs beside the thread the
//! streams are played on.

use std::cell::RefCell;
use std::convert::Infallible;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, timeout};
use tvpipe::{Device, ErrorKind, Event, H264, Storage, Written};

use crate::pictures::{Pictures, Unit};
use crate::playback::Order;
use crate::refresh::Refresh;
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{Codec, FAREWELL, Failure, FoundTv, PIN_TIMEOUT, Playing, Sound, Stage, TvError};

/// How long the TVs have to answer each time they are looked for, and the pause after that.
const SEARCH: Duration = Duration::from_secs(3);
const SEARCH_PAUSE: Duration = Duration::from_secs(5);
/// How long a TV stays on the list after it answered last, as an answer can get lost.
const REMEMBERED: Duration = Duration::from_secs(30);

/// How long the pictures may take to be H.264, for which the JetKVM is connected to anew.
const H264_WAIT: Duration = Duration::from_secs(20);

/// How often to look at how tvpipe is doing.
const LOOK: Duration = Duration::from_millis(100);

/// The rate of the sound each protocol takes.
const AIRPLAY_RATE: u32 = 44_100;
const CAST_RATE: u32 = 48_000;

/// A TV that was found.
#[derive(Debug, Clone)]
pub(crate) struct Tv(Arc<Device>);

impl Tv {
    /// Whether tvpipe reaches it over Google Cast, which it prefers to AirPlay.
    fn is_cast(&self) -> bool {
        self.0.cast.as_ref().is_some_and(|cast| cast.video)
    }

    /// Whether it shows pictures at all, as speakers answer too.
    fn has_screen(&self) -> bool {
        self.is_cast() || self.0.airplay.as_ref().is_some_and(|tv| tv.mirroring)
    }

    fn is_paired(&self) -> bool {
        let airplay = self.0.airplay.as_ref();
        airplay.is_some_and(|tv| tv.paired == Some(true))
    }

    /// Whether it wants a PIN before anything else.
    fn wants_pin(&self) -> bool {
        let airplay = self.0.airplay.as_ref();
        !self.is_cast() && !self.is_paired() && airplay.is_some_and(|tv| tv.pin)
    }
}

/// The TVs that were found, and when each answered last.
#[derive(Default)]
pub(crate) struct Found(RefCell<Vec<(Instant, Tv)>>);

impl Found {
    pub(crate) fn get(&self, name: &str) -> Option<Tv> {
        let tvs = self.0.borrow();
        let (_, tv) = tvs.iter().find(|(_, Tv(tv))| tv.name == name)?;
        Some(tv.clone())
    }

    /// Looks for TVs again and again, and reports those there are.
    pub(crate) async fn search(&self, options: tvpipe::Options, report: &Report<'_>) -> Infallible {
        loop {
            let options = options.clone();
            let answers = spawn_blocking(move || tvpipe::discover_with(&options, SEARCH)).await;
            match answers {
                Ok(Ok(answers)) => {
                    self.take_in(answers.into_iter().map(|tv| Tv(Arc::new(tv))).collect());
                }
                Ok(Err(err)) => tracing::warn!(%err, "looking for TVs failed"),
                Err(err) => tracing::error!(%err, "looking for TVs broke"),
            }
            let found = self.list();
            report.change(|status| status.found = found);
            tokio::time::sleep(SEARCH_PAUSE).await;
        }
    }

    fn list(&self) -> Vec<FoundTv> {
        let tvs = self.0.borrow();
        let tvs = tvs.iter().map(|(_, tv)| FoundTv {
            name: tv.0.name.clone(),
            paired: tv.is_paired(),
        });
        tvs.collect()
    }

    fn take_in(&self, answers: Vec<Tv>) {
        let now = Instant::now();
        let mut tvs = self.0.borrow_mut();
        tvs.retain(|(answered, Tv(tv))| {
            let again = answers.iter().any(|Tv(answer)| answer.name == tv.name);
            !again && now - *answered < REMEMBERED
        });
        let answers = answers.into_iter().filter(Tv::has_screen);
        tvs.extend(answers.map(|tv| (now, tv)));
        tvs.sort_by(|(_, Tv(one)), (_, Tv(other))| one.name.cmp(&other.name));
    }
}

/// How the stream to a TV ended, other than by an error.
enum Ended {
    /// Somebody ended it on the TV.
    OnTv,
    /// The pictures have another format from here on, which needs a new stream.
    NewFormat,
}

/// What plays the stream on the TVs that were found.
pub(crate) struct Receivers {
    /// The folder with this computer's identity to the TVs, and those it is paired with.
    pairings: PathBuf,
    stream: Option<tvpipe::Stream>,
    /// The pairing, or the end of a stream, that runs beside this thread.
    ///
    /// The next one waits for it, so that no two write the pairings, or are on the TV at once.
    work: Option<JoinHandle<Result<(), tvpipe::Error>>>,
    /// The name of the TV that was paired last, which the search may not have noticed yet.
    paired: Option<String>,
}

impl Receivers {
    pub(crate) fn new(pairings: PathBuf) -> Self {
        Self {
            pairings,
            stream: None,
            work: None,
            paired: None,
        }
    }

    pub(crate) fn options(&self) -> tvpipe::Options {
        tvpipe::Options::new()
            .storage(Storage::dir(&self.pairings))
            .reconnect(Duration::ZERO)
    }

    /// Forgets the TVs this computer is paired with.
    pub(crate) async fn forget_all(&mut self) -> io::Result<()> {
        self.finish_work().await.ok();
        self.paired = None;
        remove_folder(&self.pairings)
    }

    /// Plays the stream on `tv` to its end, and returns the order that ended it, if one did.
    pub(crate) async fn play<P>(
        &mut self,
        tv: Tv,
        report: &Report<'_>,
        orders: &mut mpsc::UnboundedReceiver<Order>,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Option<Order> {
        let playing = Playing {
            tv: tv.0.name.clone(),
            stage: Stage::Connecting,
            needs_h264: false,
        };
        report.change(|status| {
            status.playing = Some(playing);
            status.failure = None;
        });
        let order = tokio::select! {
            order = orders.recv() => order,
            ended = self.run(&tv, report, pictures, sounds) => {
                if let Err(reason) = ended {
                    tracing::warn!(tv = tv.0.name, %reason, "the TV does not play the stream");
                    let tv = tv.0.name.clone();
                    report.change(|status| status.failure = Some(Failure { tv, reason }));
                }
                None
            }
        };
        self.end_stream();
        // It goes on beside the next stream when the TV takes longer to hear of it.
        timeout(FAREWELL, self.finish_work()).await.ok();
        order
    }

    /// Plays the stream until it ends on the TV or fails.
    async fn run<P>(
        &mut self,
        tv: &Tv,
        report: &Report<'_>,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Result<(), TvError> {
        let mut pair = tv.wants_pin() && self.paired.as_ref() != Some(&tv.0.name);
        loop {
            let mut codec = pictures.codec.subscribe();
            let ready = async {
                self.finish_work().await.ok();
                if pair {
                    self.pair(tv, report).await?;
                }
                // Asked for only now, as it interrupts what the user sees on the computer.
                if *codec.borrow() != Some(Codec::H264) {
                    report.change(|status| {
                        if let Some(playing) = &mut status.playing {
                            playing.needs_h264 = true;
                        }
                    });
                }
                let h264 = codec.wait_for(|codec| *codec == Some(Codec::H264));
                let h264 = timeout(H264_WAIT, h264).await;
                h264.map(|_| ()).map_err(|_| TvError::NoH264)
            };
            tokio::select! {
                ready = ready => ready?,
                never = leave_out(pictures, sounds) => match never {},
            }
            match self.stream(tv, report, pictures, sounds).await {
                Ok(Ended::OnTv) => return Ok(()),
                Ok(Ended::NewFormat) => pair = false,
                // The TV has forgotten this computer, or did not say that it wants a PIN.
                Err(TvError::Unpaired) if !pair => pair = true,
                Err(err) => return Err(err),
            }
            self.end_stream();
        }
    }

    /// Pairs this computer with `tv` by the PIN it shows.
    async fn pair(&mut self, tv: &Tv, report: &Report<'_>) -> Result<(), TvError> {
        let (asks, mut asked) = mpsc::unbounded_channel();
        let (name, options) = (tv.0.name.clone(), self.options());
        self.work = Some(spawn_blocking(move || {
            // Whoever waits for the answer gives up when nobody is left to give it.
            let ask = |request: &tvpipe::PinRequest| {
                let (enter, entered) = oneshot::channel();
                asks.send((request.password, enter)).ok()?;
                entered.blocking_recv().ok()
            };
            tvpipe::pair_with(&name, &options, ask).map(|_| ())
        }));
        let asked = tokio::select! {
            asked = asked.recv() => asked,
            paired = self.finish_work() => return paired.map_err(|err| TvError::new(&err)),
        };
        if let Some((password, enter)) = asked {
            if password {
                return Err(TvError::Password);
            }
            let pin = timeout(PIN_TIMEOUT, report.ask_pin()).await;
            let pin = pin.map_err(|_| TvError::PinExpired)?;
            enter.send(pin.ok_or(TvError::OtherPin)?).ok();
        }
        self.finish_work().await.map_err(|err| match err.kind() {
            ErrorKind::Auth | ErrorKind::Crypto => TvError::WrongPin,
            // The TV closes the connection when it has shown the PIN for long enough.
            ErrorKind::Io | ErrorKind::Closed | ErrorKind::Timeout => TvError::PinExpired,
            _ => TvError::new(&err),
        })?;
        self.paired = Some(tv.0.name.clone());
        Ok(())
    }

    /// Sends the pictures and the sound to `tv` for as long as they keep their format.
    async fn stream<P>(
        &mut self,
        tv: &Tv,
        report: &Report<'_>,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Result<Ended, TvError> {
        let rate = if tv.is_cast() {
            CAST_RATE
        } else {
            AIRPLAY_RATE
        };
        let options = self.options().to_device(&tv.0).audio(rate, 2);
        // The size and rate the pictures really have come from their parameter sets.
        let options = options.h264(1920, 1080, 60);
        let started = std::time::Instant::now();
        let stream = tvpipe::Stream::start(options).map_err(|err| TvError::new(&err))?;
        let stream = self.stream.insert(stream);

        let mut connected = false;
        let mut format = None;
        let mut refresh = Refresh::new();
        let mut looks = tokio::time::interval(LOOK);
        loop {
            tokio::select! {
                unit = pictures.next() => {
                    let Unit { picture, slices, after_drop } = unit;
                    refresh.note_gaps(picture.contiguous, after_drop);
                    let slices = slices.and_then(|start| picture.data.get(start..));
                    let Some(slices) = slices.filter(|_| connected && picture.codec == Codec::H264)
                    else {
                        continue;
                    };
                    let mut keyframe = None;
                    if picture.keyframe {
                        let now = pictures.h264_format();
                        if format.get_or_insert_with(|| now.clone()) != &now {
                            return Ok(Ended::NewFormat);
                        }
                        refresh.start();
                        keyframe = Some(pictures.keyframe(slices));
                    }
                    if !refresh.is_current() {
                        continue;
                    }
                    let at = picture.received.saturating_duration_since(started);
                    let unit = H264::new(at, picture.keyframe, true);
                    let data = keyframe.as_deref().unwrap_or(&picture.data);
                    match stream.write_h264(data, unit) {
                        Ok(Written::Dropped) => refresh.lose(),
                        Ok(_) => {}
                        Err(err) => return Err(TvError::new(&err)),
                    }
                }
                packet = sounds.fed() => {
                    if !connected {
                        continue;
                    }
                    let Sound { samples, .. } = sounds.decode(packet, Some(rate));
                    let stereo: Vec<_> = samples.iter().flat_map(|&sample| [sample; 2]).collect();
                    stream
                        .write_audio_f32(&stereo, started.elapsed())
                        .map_err(|err| TvError::new(&err))?;
                }
                _ = looks.tick() => {
                    for event in stream.poll_events() {
                        match event {
                            Event::Connected(_) => connected = true,
                            Event::Started(how) => {
                                tracing::info!(tv = tv.0.name, ?how, "a TV plays the stream");
                                report.change(|status| {
                                    if let Some(playing) = &mut status.playing {
                                        playing.stage = Stage::Streaming;
                                    }
                                });
                            }
                            Event::Error(err) => {
                                return Err(TvError::from_code(err.code.as_deref(), err.message));
                            }
                            Event::End(_) => return Ok(Ended::OnTv),
                            event => tracing::debug!(tv = tv.0.name, ?event, "a TV reports"),
                        }
                    }
                    if stream.take_keyframe_request() {
                        refresh.lose();
                    }
                    if connected && refresh.is_due() {
                        report.want_keyframe();
                    }
                }
            }
        }
    }

    /// Ends the stream beside this thread, as that takes as long as the TV needs to answer.
    fn end_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            self.work = Some(spawn_blocking(move || stream.stop().map(|_| ())));
        }
    }

    /// Waits until nothing runs beside this thread any more, and returns how it ended.
    async fn finish_work(&mut self) -> Result<(), tvpipe::Error> {
        let Some(work) = &mut self.work else {
            return Ok(());
        };
        let ended = work.await;
        self.work = None;
        ended.unwrap_or_else(|err| {
            tracing::error!(%err, "a call to tvpipe broke");
            Ok(())
        })
    }
}

/// Takes what is fed while no TV can play it yet.
async fn leave_out<P>(pictures: &mut Pictures, sounds: &mut Sounds<P>) -> Infallible {
    loop {
        tokio::select! {
            _ = pictures.next() => {}
            _ = sounds.fed() => {}
        }
    }
}

fn remove_folder(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

impl TvError {
    fn new(err: &tvpipe::Error) -> Self {
        Self::from_code(err.code(), err.to_string())
    }

    fn from_code(code: Option<&str>, message: String) -> Self {
        match code {
            Some("pairing-required") => Self::Unpaired,
            Some("fairplay-required") => Self::FairPlay,
            Some("home-only" | "forbidden") => Self::NotAllowed,
            Some("password-unsupported") => Self::Password,
            Some("no-receiver" | "no-receivers") => Self::Gone,
            _ => Self::Other(message),
        }
    }
}
