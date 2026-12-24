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
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, timeout};
use tvpipe::{
    AirPlayService, CastService, Device, ErrorKind, Event, H264, SessionState, Storage, Written,
};

use crate::pictures::{Pictures, Unit};
use crate::playback::Order;
use crate::refresh::Refresh;
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{Codec, FAREWELL, Failure, PIN_TIMEOUT, Playing, Sound, Stage, Tv, TvError};

/// How long the TVs have to answer each time they are looked for, and the pause after that.
const SEARCH: Duration = Duration::from_secs(3);
const SEARCH_PAUSE: Duration = Duration::from_secs(5);
/// How long a TV stays on the list after it answered last, as an answer can get lost.
const REMEMBERED: Duration = Duration::from_secs(30);

/// How long the first picture may take once the TV has connected, which the JetKVM may have to
/// be connected to anew for, as it has to be H.264.
const PICTURE_WAIT: Duration = Duration::from_secs(20);

/// How often to look at how tvpipe is doing.
const LOOK: Duration = Duration::from_millis(100);

/// The rate of the sound each protocol takes.
const AIRPLAY_RATE: u32 = 44_100;
const CAST_RATE: u32 = 48_000;

/// A TV that was found.
#[derive(Debug, Clone)]
pub(crate) struct Receiver(Arc<Device>);

impl Receiver {
    /// Its service for Google Cast, which goes before `AirPlay`, unless it only plays sound.
    fn cast(&self) -> Option<&CastService> {
        self.0.cast.as_ref().filter(|cast| cast.video)
    }

    fn airplay(&self) -> Option<&AirPlayService> {
        self.0.airplay.as_ref().filter(|airplay| airplay.mirroring)
    }

    /// What the user sees of it, unless it only plays sound.
    fn tv(&self) -> Option<Tv> {
        let endpoint = match (self.cast(), self.airplay()) {
            (Some(cast), _) => &cast.endpoint,
            (None, Some(airplay)) => &airplay.endpoint,
            (None, None) => return None,
        };
        Some(Tv {
            id: endpoint.instance.clone(),
            name: self.0.name.clone(),
        })
    }

    /// Whether it wants a PIN before anything else.
    fn wants_pin(&self) -> bool {
        let airplay = self.airplay().filter(|_| self.cast().is_none());
        airplay.is_some_and(|airplay| airplay.pin && airplay.paired != Some(true))
    }

    /// Names it in `options` as what to play on.
    fn play_on(&self, options: tvpipe::Options) -> tvpipe::Options {
        match self.cast() {
            // Several may have the same name, which is all that names a device to tvpipe.
            Some(CastService { endpoint, .. }) => {
                options.to(format!("cast:{}:{}", endpoint.address, endpoint.port))
            }
            // Those with AirPlay have no name twice, and prove by their pairing who they are.
            None => options.to_device(&self.0),
        }
    }
}

/// A TV on the list, and when it answered last.
struct Listed {
    answered: Instant,
    tv: Tv,
    receiver: Receiver,
}

/// The TVs that were found.
#[derive(Default)]
pub(crate) struct Found(RefCell<Vec<Listed>>);

impl Found {
    fn get(&self, tv: &Tv) -> Option<Receiver> {
        let list = self.0.borrow();
        let listed = list.iter().find(|listed| listed.tv.id == tv.id)?;
        Some(listed.receiver.clone())
    }

    /// Looks for TVs again and again, and reports those there are.
    pub(crate) async fn search(&self, options: tvpipe::Options, report: &Report<'_>) -> Infallible {
        loop {
            let options = options.clone();
            let answers = spawn_blocking(move || tvpipe::discover_with(&options, SEARCH)).await;
            let answers = match answers {
                Ok(Ok(answers)) => answers,
                Ok(Err(err)) => {
                    tracing::warn!(%err, "looking for TVs failed");
                    Vec::new()
                }
                Err(err) => {
                    tracing::error!(%err, "looking for TVs broke");
                    Vec::new()
                }
            };
            let tvs = self.take_in(answers);
            report.change(|status| status.found = tvs);
            tokio::time::sleep(SEARCH_PAUSE).await;
        }
    }

    /// Puts those that answered on the list, takes off those that have not for a while, and
    /// returns who is on it.
    fn take_in(&self, answers: Vec<Device>) -> Vec<Tv> {
        let now = Instant::now();
        let mut list = self.0.borrow_mut();
        list.retain(|listed| now - listed.answered < REMEMBERED);
        for device in answers {
            let receiver = Receiver(Arc::new(device));
            if let Some(tv) = receiver.tv() {
                list.retain(|listed| listed.tv.id != tv.id);
                list.push(Listed {
                    answered: now,
                    tv,
                    receiver,
                });
            }
        }
        list.sort_by(|one, other| (&one.tv.name, &one.tv.id).cmp(&(&other.tv.name, &other.tv.id)));
        list.iter().map(|listed| listed.tv.clone()).collect()
    }

    /// Notes that `tv` is paired, which the next search finds out too.
    fn note_paired(&self, tv: &Tv) {
        let mut list = self.0.borrow_mut();
        let listed = list.iter_mut().find(|listed| listed.tv.id == tv.id);
        if let Some(listed) = listed
            && let Receiver(device) = &mut listed.receiver
            && let Some(airplay) = &mut Arc::make_mut(device).airplay
        {
            airplay.paired = Some(true);
        }
    }
}

/// Why a stream has to end.
enum End {
    /// It has ended: tvpipe knows how.
    Ended,
    /// The pictures have another format from here on, which needs a new stream.
    NewFormat,
}

/// What plays the stream on the TVs that were found.
pub(crate) struct Receivers {
    /// The folder with this computer's identity to the TVs, and those it is paired with.
    pairings: PathBuf,
    /// Whether the user has forgotten the TVs and the folder is still there.
    pub(crate) forgetting: bool,
    stream: Option<tvpipe::Stream>,
    /// The pairing, or the end of a stream, that runs beside this thread.
    ///
    /// The next one waits for it, so that no two write the pairings or are on the TV at once.
    work: Option<JoinHandle<Result<(), TvError>>>,
}

impl Receivers {
    pub(crate) fn new(pairings: PathBuf) -> Self {
        Self {
            pairings,
            forgetting: false,
            stream: None,
            work: None,
        }
    }

    pub(crate) fn options(&self) -> tvpipe::Options {
        tvpipe::Options::new()
            .storage(Storage::dir(&self.pairings))
            .reconnect(Duration::ZERO)
    }

    /// Whether there may be a TV this computer is paired with.
    pub(crate) fn has_pairings(&self) -> bool {
        self.pairings.exists()
    }

    /// Removes the pairings if the user has forgotten the TVs, once nothing can write them any
    /// more.
    pub(crate) async fn forget(&mut self) -> io::Result<()> {
        if self.forgetting {
            self.finish_work().await.ok();
            match std::fs::remove_dir_all(&self.pairings) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => self.forgetting = false,
            }
        }
        Ok(())
    }

    /// Plays the stream on `tv` to its end, and returns the order that ended it, if one did.
    pub(crate) async fn play<P>(
        &mut self,
        tv: Tv,
        found: &Found,
        report: &Report<'_>,
        orders: &mut mpsc::UnboundedReceiver<Order>,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Option<Order> {
        let fail = |reason: TvError| {
            tracing::warn!(tv = tv.name, %reason, "the TV does not play the stream");
            let tv = tv.name.clone();
            report.change(|status| status.failure = Some(Failure { tv, reason }));
        };
        let Some(receiver) = found.get(&tv) else {
            // It left the list just before the user picked it.
            fail(TvError::Gone);
            return None;
        };
        let playing = Playing {
            tv: tv.clone(),
            stage: Stage::Connecting,
            needs_h264: false,
        };
        report.change(|status| {
            status.playing = Some(playing);
            status.failure = None;
        });
        let mut attempt = Attempt {
            receivers: self,
            receiver: &receiver,
            report,
            refresh: Refresh::new(),
        };
        let order = tokio::select! {
            order = orders.recv() => order,
            ended = attempt.run(|| found.note_paired(&tv), pictures, sounds) => {
                ended.unwrap_or_else(fail);
                None
            }
        };
        self.end_stream();
        // Whichever TV plays next has the pictures to itself from here on, and a slow one hears
        // of its end beside that.
        timeout(FAREWELL, self.finish_work()).await.ok();
        order
    }

    /// Ends the stream beside this thread, as that takes as long as the TV needs to answer.
    fn end_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            self.work = Some(spawn_blocking(move || {
                let ended = stream.stop();
                ended.map(|_| ()).map_err(|err| TvError::new(&err))
            }));
        }
    }

    /// Waits until nothing runs beside this thread any more, and returns how it ended.
    async fn finish_work(&mut self) -> Result<(), TvError> {
        let Some(work) = &mut self.work else {
            return Ok(());
        };
        let ended = work.await;
        self.work = None;
        ended.unwrap_or_else(|err| Err(TvError::Other(err.to_string())))
    }
}

/// The time from when the user picked a TV until it plays no more.
///
/// It can be dropped at any point: what is left then runs beside the thread, in
/// [`Receivers::work`].
struct Attempt<'a> {
    receivers: &'a mut Receivers,
    receiver: &'a Receiver,
    report: &'a Report<'a>,
    refresh: Refresh,
}

impl Attempt<'_> {
    /// Plays the stream until it ends on the TV or fails; calls `paired` once the TV is.
    async fn run<P>(
        &mut self,
        paired: impl Fn(),
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Result<(), TvError> {
        let mut pair = self.receiver.wants_pin();
        loop {
            let ready = async {
                self.receivers.finish_work().await.ok();
                if pair {
                    self.pair().await?;
                    paired();
                }
                Ok(())
            };
            tokio::select! {
                ready = ready => ready?,
                never = leave_out(pictures, sounds) => match never {},
            }
            let end = self.stream(pictures, sounds).await?;
            self.receivers.end_stream();
            if let End::NewFormat = end {
                pair = false;
                continue;
            }
            match self.receivers.finish_work().await {
                // The TV has forgotten this computer, or had not said that it wants a PIN.
                Err(TvError::Unpaired) if !pair => pair = true,
                ended => return ended,
            }
        }
    }

    /// Pairs this computer with the TV by the PIN it shows.
    async fn pair(&mut self) -> Result<(), TvError> {
        let (asks, mut asked) = mpsc::unbounded_channel();
        let options = self.receivers.options();
        let name = self.receiver.0.name.clone();
        self.receivers.work = Some(spawn_blocking(move || pair_beside(&name, &options, &asks)));
        // Without a question it has ended already.
        if let Some(enter) = asked.recv().await {
            let pin = timeout(PIN_TIMEOUT, self.report.ask_pin()).await;
            let pin = pin.map_err(|_| TvError::PinExpired)?;
            // It may have ended meanwhile, which it tells itself.
            enter.send(pin.ok_or(TvError::OtherPin)?).ok();
        }
        self.receivers.finish_work().await?;
        let kept = self.receivers.has_pairings();
        self.report.change(|status| status.has_pairings = kept);
        Ok(())
    }

    /// Sends the pictures and the sound for as long as the pictures keep their format.
    async fn stream<P>(
        &mut self,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Result<End, TvError> {
        let is_cast = self.receiver.cast().is_some();
        let rate = if is_cast { CAST_RATE } else { AIRPLAY_RATE };
        let options = self.receiver.play_on(self.receivers.options());
        // The size and rate the pictures really have come from their parameter sets.
        let options = options.audio(rate, 2).h264(1920, 1080, 60);
        let started = std::time::Instant::now();
        let stream = tvpipe::Stream::start(options).map_err(|err| TvError::new(&err))?;
        let stream = self.receivers.stream.insert(stream);
        let refresh = &mut self.refresh;
        refresh.lose();

        // When the TV was ready for the first picture
        let mut connected: Option<Instant> = None;
        // The parameter set of the first picture, once that is on its way
        let mut format: Option<Vec<u8>> = None;
        // Whether the pictures are what the TV takes
        let mut is_h264 = false;
        let mut looks = tokio::time::interval(LOOK);
        loop {
            tokio::select! {
                unit = pictures.next() => {
                    let Unit { picture, slices, after_drop } = unit;
                    refresh.note_gaps(picture.contiguous, after_drop);
                    let slices = slices.and_then(|start| picture.data.get(start..));
                    let (Some(_), Some(slices)) = (connected, slices) else {
                        continue;
                    };
                    is_h264 = picture.codec == Codec::H264;
                    if !is_h264 {
                        // Asked for only now, as it interrupts what the user sees on the
                        // computer.
                        self.report.change(|status| {
                            if let Some(playing) = &mut status.playing {
                                playing.needs_h264 = true;
                            }
                        });
                        refresh.lose();
                        continue;
                    }
                    let mut keyframe = None;
                    if picture.keyframe && let Some(now) = pictures.h264_format() {
                        if format.get_or_insert_with(|| now.to_vec()) != now {
                            return Ok(End::NewFormat);
                        }
                        // Whatever asked for one before is answered by this one.
                        stream.take_keyframe_request();
                        refresh.start();
                        keyframe = Some(pictures.keyframe(slices));
                    }
                    if !refresh.is_current() {
                        continue;
                    }
                    let at = picture.received.saturating_duration_since(started);
                    let unit = H264::new(at, picture.keyframe, true);
                    let data = keyframe.as_deref().unwrap_or(&picture.data);
                    let written = stream.write_h264(data, unit);
                    if let Written::Dropped = written.map_err(|err| TvError::new(&err))? {
                        refresh.lose();
                    }
                }
                packet = sounds.fed() => {
                    // The TV starts with a picture, and would keep all the sound until then.
                    if format.is_none() {
                        continue;
                    }
                    let Sound { samples, .. } = sounds.decode(packet, Some(rate));
                    let stereo: Vec<_> = samples.iter().flat_map(|&sample| [sample; 2]).collect();
                    let written = stream.write_audio_f32(&stereo, started.elapsed());
                    written.map_err(|err| TvError::new(&err))?;
                }
                _ = looks.tick() => {
                    if stream.state() == SessionState::Ended {
                        return Ok(End::Ended);
                    }
                    for event in stream.poll_events() {
                        tracing::debug!(?event, "the TV's stream");
                        if let Event::Connected(_) = event {
                            connected = Some(Instant::now());
                        }
                    }
                    let Some(connected) = connected else {
                        continue;
                    };
                    if format.is_none() && connected.elapsed() > PICTURE_WAIT {
                        return Err(TvError::NoPicture);
                    }
                    let plays = is_h264 && stream.started().is_some();
                    self.report.change(|status| {
                        if let Some(playing) = &mut status.playing {
                            playing.stage = if plays { Stage::Streaming } else { Stage::Connecting };
                        }
                    });
                    if stream.take_keyframe_request() {
                        refresh.lose();
                    }
                    if refresh.is_due() {
                        self.report.want_keyframe();
                    }
                }
            }
        }
    }
}

/// Pairs this computer with the TV `name`, and blocks until that is done or failed.
///
/// When the TV shows a PIN, it asks for that through `asks`, and gives up when nobody is left to
/// enter it.
fn pair_beside(
    name: &str,
    options: &tvpipe::Options,
    asks: &mpsc::UnboundedSender<oneshot::Sender<String>>,
) -> Result<(), TvError> {
    let (mut has_password, mut is_entered) = (false, false);
    let paired = tvpipe::pair_with(name, options, |request| {
        has_password = request.password;
        if has_password {
            return None;
        }
        let (enter, entered) = oneshot::channel();
        asks.send(enter).ok()?;
        let pin = entered.blocking_recv().ok()?;
        is_entered = true;
        Some(pin)
    });
    paired.map(|_| ()).map_err(|err| match err.kind() {
        _ if has_password => TvError::Password,
        ErrorKind::Auth | ErrorKind::Crypto if is_entered => TvError::WrongPin,
        // The TV closes the connection when it has shown the PIN for long enough.
        ErrorKind::Io | ErrorKind::Closed | ErrorKind::Timeout if is_entered => TvError::PinExpired,
        _ => TvError::new(&err),
    })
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

impl TvError {
    fn new(err: &tvpipe::Error) -> Self {
        tracing::debug!(%err, code = err.code(), "tvpipe failed");
        match err.code() {
            Some("pairing-required") => Self::Unpaired,
            Some("fairplay-required") => Self::FairPlay,
            Some("home-only" | "forbidden") => Self::NotAllowed,
            Some("password-unsupported") => Self::Password,
            Some("no-receiver" | "no-receivers") => Self::Gone,
            _ => match err.kind() {
                ErrorKind::Io | ErrorKind::Closed | ErrorKind::Timeout => Self::Gone,
                _ => Self::Other(err.to_string()),
            },
        }
    }
}
