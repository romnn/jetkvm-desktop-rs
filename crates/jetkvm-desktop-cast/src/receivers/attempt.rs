//! One attempt to play the stream on a TV, from the user's choice to the end.

use std::convert::Infallible;
use std::time::{Duration, Instant};

use jetkvm_desktop_cast_calibration::{SoundLag, Test};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::spawn_blocking;
use tokio::time::{MissedTickBehavior, timeout};
use tvpipe::{ErrorKind, Event, H264, PixelFormat, SessionState, Started, Written};

use crate::pictures::{Pictures, Unit};
use crate::receivers::times::Times;
use crate::receivers::{Ended, Found, Receiver, Receivers, options};
use crate::refresh::Refresh;
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{Codec, Fed, PIN_TIMEOUT, Show, Sound, Stage, TvError};

/// How long a TV that is ready may wait for a picture it can start at.
///
/// The JetKVM may have to be connected to anew for the first one, as it has to be H.264.
const PICTURE_WAIT: Duration = Duration::from_secs(20);

/// How long a TV that plays may wait for a picture before that is told, as a loss on the network
/// is made up for sooner.
const HICCUP: Duration = Duration::from_secs(1);

/// How often to look at how tvpipe is doing.
const LOOK: Duration = Duration::from_millis(100);

/// The time from when the user picked a TV until it plays no more.
///
/// It can be dropped at any point: what is left then runs beside the thread, in
/// [`Receivers::work`].
pub(super) struct Attempt<'a> {
    pub(super) receivers: &'a mut Receivers,
    pub(super) receiver: &'a Receiver,
    pub(super) found: &'a Found,
    pub(super) report: &'a Report<'a>,
    pub(super) refresh: Refresh,
}

impl Attempt<'_> {
    /// Plays the stream until it ends on the TV or fails.
    pub(super) async fn run<P>(
        &mut self,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Result<(), TvError> {
        let mut pair = self.receiver.wants_pin;
        loop {
            tell(self.report, Stage::Connecting, None, false);
            let ready = async {
                self.receivers.finish_work().await.ok();
                if pair {
                    self.pair().await?;
                    self.found.note_paired(&self.receiver.tv);
                }
                Ok(())
            };
            tokio::select! {
                ready = ready => ready?,
                never = leave_out(pictures, sounds) => match never {},
            }
            match &self.receiver.show {
                Show::Stream { sound_lag } => self.stream(*sound_lag, pictures, sounds).await?,
                Show::Test { sound_lag } => {
                    self.test(sound_lag.clone(), pictures, sounds).await?;
                }
            }
            self.receivers.end_stream();
            match self.receivers.finish_work().await {
                Ok(Ended::Done) => return Ok(()),
                Ok(Ended::NewFormat) => pair = false,
                // The TV has forgotten this computer, or had not said that it wants a PIN.
                Err(TvError::Unpaired) if !pair => pair = true,
                Err(err) => return Err(err),
            }
        }
    }

    /// Pairs this computer with the TV by the PIN it shows.
    async fn pair(&mut self) -> Result<(), TvError> {
        let (asks, mut asked) = mpsc::unbounded_channel();
        let options = options(&self.receivers.pairings);
        let name = self.receiver.tv.name.clone();
        self.receivers.work = Some(spawn_blocking(move || {
            pair_beside(&name, &options, &asks).map(|()| Ended::Done)
        }));
        // Without a question it has ended already.
        if let Some(enter) = asked.recv().await {
            let pin = timeout(PIN_TIMEOUT, self.report.ask_pin()).await;
            let pin = pin.map_err(|_| TvError::PinExpired)?;
            // It may have ended meanwhile, which it tells itself.
            enter.send(pin.ok_or(TvError::OtherPin)?).ok();
        }
        self.receivers.finish_work().await.map(|_| ())
    }

    /// Starts a stream on the TV, and sends the pictures and the sound until it has ended, which
    /// [`Receivers::finish_work`] then tells more of.
    ///
    /// It goes through three phases, one after the other: the TV connects, it waits for a
    /// picture it can start at, and it plays.
    /// From playing it goes back to waiting whenever it misses a picture.
    async fn stream<P>(
        &mut self,
        sound_lag: SoundLag,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Result<(), TvError> {
        let Receiver {
            target,
            rate,
            delay,
            ..
        } = self.receiver;
        let options = options(&self.receivers.pairings).to(target);
        // The size and rate the pictures really have come from their parameter sets.
        // Google Cast is sent at most three times the bitrate stated here, and a target that is
        // connected to directly sends up to 50 Mbit/s.
        let options = options
            .audio(*rate, 2)
            .latency(*delay)
            .h264(1920, 1080, 60)
            .bitrate_kbps(20_000);
        let times = Times::new(Instant::now(), sound_lag);
        let stream = tvpipe::Stream::start(options).map_err(|err| TvError::new(&err))?;
        let stream = self.receivers.stream.insert(stream);
        if !accepted(stream, pictures, sounds).await {
            return Ok(());
        }

        self.refresh.begin();
        let mut sent = Sent {
            stream,
            refresh: &mut self.refresh,
            report: self.report,
            times,
            rate: *rate,
        };
        let mut looks = tokio::time::interval(LOOK);
        loop {
            tokio::select! {
                unit = pictures.next() => sent.picture(&unit, pictures)?,
                packet = sounds.fed() => sent.sound(packet, sounds)?,
                _ = looks.tick() => {
                    if !sent.look(*pictures.codec.borrow())? {
                        return Ok(());
                    }
                }
            }
        }
    }
}

impl Attempt<'_> {
    /// Plays the test on the TV until that ends it, with beeps that are sent sooner by `sound_lag`.
    ///
    /// It makes up for nothing that the TV does, so that the test shows the whole of it.
    async fn test<P>(
        &mut self,
        sound_lag: watch::Receiver<SoundLag>,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Result<(), TvError> {
        let Receiver {
            target,
            rate,
            delay,
            ..
        } = self.receiver;
        let options = options(&self.receivers.pairings)
            .to(target)
            .audio(*rate, 2)
            .latency(*delay)
            .video(Test::WIDTH, Test::HEIGHT, Test::RATE, PixelFormat::Yuv420p);
        let started = Instant::now();
        let stream = tvpipe::Stream::start(options).map_err(|err| TvError::new(&err))?;
        let stream = self.receivers.stream.insert(stream);
        if !accepted(stream, pictures, sounds).await {
            return Ok(());
        }
        let mut test = Test::new(*sound_lag.borrow());
        // The number of the next sample, once the TV has begun.
        let mut next = None;
        let mut looks = tokio::time::interval(LOOK);
        let mut ticks = tokio::time::interval(Duration::from_secs(1) / Test::RATE);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticks.tick() => {
                    test.sound_lag = *sound_lag.borrow();
                    let now = started.elapsed();
                    if let Some((picture, at)) = test.picture(now) {
                        let written = stream.write_video(picture, at);
                        if written.map_err(|err| TvError::new(&err))? == Written::Dropped {
                            tracing::debug!(?at, "the TV's stream left out a picture of the test");
                        }
                    }
                    if stream.state() == SessionState::Streaming {
                        let due = Test::sample_at(now, *rate);
                        let first = *next.get_or_insert(due);
                        let samples = test.sound(first, due - first, *rate);
                        let stereo: Vec<_> = samples.iter().flat_map(|&sample| [sample; 2]).collect();
                        let written = stream.write_audio_f32(&stereo, Test::time_of_sample(first, *rate));
                        written.map_err(|err| TvError::new(&err))?;
                        next = Some(due);
                    }
                }
                _ = looks.tick() => {
                    for event in stream.poll_events() {
                        tracing::debug!(?event, "the TV's stream");
                    }
                    if stream.state() == SessionState::Ended {
                        return Ok(());
                    }
                    if let Some(started) = stream.started() {
                        tell(self.report, Stage::Streaming, Some(&started), false);
                    }
                }
                never = leave_out(pictures, sounds) => match never {},
            }
        }
    }
}

/// Tells how far the TV that is to play is, what it has `started` to play, and whether it turned out to need H.264.
fn tell(report: &Report<'_>, stage: Stage, started: Option<&Started>, needs_h264: bool) {
    report.change(|status| {
        if let Some(playing) = &mut status.playing {
            playing.stage = stage;
            playing.has_sound = started.is_some_and(|started| !started.audio.is_empty());
            playing.needs_h264 |= needs_h264;
        }
    });
}

/// Waits until the TV has accepted the connection and is ready for pictures; returns `false`
/// when the stream ended instead.
async fn accepted<P>(
    stream: &mut tvpipe::Stream,
    pictures: &mut Pictures,
    sounds: &mut Sounds<P>,
) -> bool {
    let mut looks = tokio::time::interval(LOOK);
    loop {
        tokio::select! {
            _ = looks.tick() => {
                let events = stream.poll_events();
                for event in &events {
                    tracing::debug!(?event, "the TV's stream");
                }
                if events.iter().any(|event| matches!(event, Event::Connected(_))) {
                    return true;
                }
                if stream.state() == SessionState::Ended {
                    return false;
                }
            }
            never = leave_out(pictures, sounds) => match never {},
        }
    }
}

/// One stream on a TV that has accepted the connection.
///
/// The TV waits for a picture it can start at, or plays: `refresh` knows which, and since when.
struct Sent<'a> {
    stream: &'a mut tvpipe::Stream,
    refresh: &'a mut Refresh,
    report: &'a Report<'a>,
    times: Times,
    /// The rate of the sound.
    rate: u32,
}

impl Sent<'_> {
    /// Sends the next picture if the TV can use it.
    fn picture(&mut self, unit: &Unit, pictures: &Pictures) -> Result<(), TvError> {
        let Unit {
            picture,
            slices,
            after_drop,
        } = unit;
        self.refresh.note_gaps(picture.contiguous, *after_drop);
        let slices = slices.and_then(|start| picture.data.get(start..));
        let Some(slices) = slices else {
            return Ok(());
        };
        if picture.codec != Codec::H264 {
            // The TV takes none of these, so the next one it takes has nothing to build on.
            self.refresh.lose();
            return Ok(());
        }
        let mut keyframe = None;
        if picture.keyframe && pictures.has_h264_format() {
            // Whatever asked for one before is answered by this one.
            self.stream.take_keyframe_request();
            keyframe = Some(pictures.keyframe(slices));
        }
        if keyframe.is_none() && !self.refresh.is_current() {
            return Ok(());
        }
        let at = self.times.picture(picture.received, Instant::now());
        let unit = H264::new(at, picture.keyframe, true);
        let data = keyframe.as_deref().unwrap_or(&picture.data);
        let written = self.stream.write_h264(data, unit);
        match written.map_err(|err| TvError::new(&err))? {
            Written::Dropped => self.refresh.lose(),
            _ if keyframe.is_some() => self.refresh.start(),
            _ => {}
        }
        Ok(())
    }

    /// Sends the next packet of sound if the TV can play it in time, once the stream has begun.
    fn sound<P>(&mut self, packet: Fed<P>, sounds: &mut Sounds<P>) -> Result<(), TvError> {
        // The TV starts with a picture, and would keep all the sound until then.
        if self.stream.state() != SessionState::Streaming {
            return Ok(());
        }
        // Also what is left out, as the decoder may build on it.
        let Sound { samples, .. } = sounds.decode(packet, Some(self.rate));
        let length = length(&samples, self.rate);
        let Some(at) = self.times.sound(length, Instant::now()) else {
            return Ok(());
        };
        let stereo: Vec<_> = samples.iter().flat_map(|&sample| [sample; 2]).collect();
        let written = self.stream.write_audio_f32(&stereo, at);
        written.map_err(|err| TvError::new(&err))
    }

    /// Looks at how the stream is doing and tells it, with the `codec` of the newest picture;
    /// returns whether it goes on.
    ///
    /// Every wait for a picture the TV can start at is the same one, the first as any later,
    /// and fails when it lasts too long.
    /// A TV that plays waits for none, however few pictures a still screen sends.
    fn look(&mut self, codec: Option<Codec>) -> Result<bool, TvError> {
        for event in self.stream.poll_events() {
            tracing::debug!(?event, "the TV's stream");
        }
        if self.stream.state() == SessionState::Ended {
            return Ok(false);
        }
        if self.stream.take_keyframe_request() {
            self.refresh.lose();
        }
        let waited = self.refresh.lost_since();
        let waited = waited.map(|since| since.elapsed());
        if waited.is_some_and(|waited| waited > PICTURE_WAIT) {
            return Err(TvError::NoPicture);
        }
        let started = self.stream.started();
        let plays = waited.is_none_or(|waited| waited < HICCUP) && started.is_some();
        let stage = if plays {
            Stage::Streaming
        } else {
            Stage::Connecting
        };
        tell(
            self.report,
            stage,
            started.as_ref(),
            codec == Some(Codec::H265),
        );
        // A keyframe interrupts what the user sees on the computer, and is of use only once the
        // pictures are what the TV takes.
        if codec == Some(Codec::H264) && self.refresh.is_due() {
            self.report.want_keyframe();
        }
        Ok(true)
    }
}

/// Returns how long `samples` play at `rate`.
fn length(samples: &[f32], rate: u32) -> Duration {
    Duration::from_secs(u64::try_from(samples.len()).unwrap_or(0)) / rate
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
    pub(super) fn new(err: &tvpipe::Error) -> Self {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::pin::pin;
    use std::sync::Arc;

    use googletest::prelude::*;
    use tokio::time::sleep;

    use crate::receivers::{CAST_RATE, DELAY, Pairings};
    use crate::{Event, Picture, Playing, Queue, Status, Tv};

    /// Sequence parameter sets of NVIDIA's encoder for 1920x1080 at two bitrates, and for
    /// 2560x1440.
    const AT_14_MBITS: &str = "6764002aac2b200f0044fcb80b506060540000\
        0fa00007530380000035\
        67e00038f72ef2e0f8e15240";
    const AT_4_MBITS: &str = "6764002aac2b200f0044fcb80b506060540000\
        0fa00007530380000044\
        aa000124faef2e0f8e1524";
    const LARGER: &str = "67640033ac2b20050016b602d4181815000003\
        03e80001d4c0e000000d59f8000e3dcbbcb83e385490";

    /// Returns a keyframe with the sequence parameter set `set`.
    fn keyframe(set: &str) -> googletest::Result<Arc<[u8]>> {
        let (set, picture_set) = (hex::decode(set)?, [0x68, 0xee, 0x3c, 0xb0]);
        let units = [set.as_slice(), &picture_set, &[0x65, 0x88, 0x80]];
        Ok(units
            .map(|unit| [&[0, 0, 0, 1], unit].concat())
            .concat()
            .into())
    }

    /// Returns tvpipe's page for a browser, which plays without one, to play the `show`.
    fn page(show: Show) -> Receiver {
        Receiver {
            tv: Tv {
                id: "page".into(),
                name: "page".into(),
            },
            target: "browser".into(),
            rate: CAST_RATE,
            delay: DELAY,
            show,
            wants_pin: false,
        }
    }

    fn silent(fed: mpsc::Receiver<Fed<()>>) -> Sounds<()> {
        Sounds {
            fed,
            decode: Box::new(|(), _, _| Sound {
                samples: Vec::new(),
                rate: CAST_RATE,
            }),
            next: None,
        }
    }

    /// A TV plays the sound too, and plays on when the encoder only states another bitrate.
    /// It needs a new stream when the pictures have another size.
    ///
    /// The TV is tvpipe's page for a browser, which plays without one.
    #[tokio::test]
    async fn only_another_format_ends_the_stream() -> googletest::Result<()> {
        let plays = Cell::new(false);
        let events = |event| {
            if let Event::On(Status {
                playing: Some(Playing {
                    stage, has_sound, ..
                }),
                ..
            }) = event
            {
                plays.set(stage == Stage::Streaming && has_sound);
            }
        };
        let report = Report::new(&events);
        let directory = tempfile::tempdir()?;
        let receiver = page(Show::Stream {
            sound_lag: SoundLag::default(),
        });
        report.connect(&receiver.tv, false);
        let mut receivers = Receivers::new(Pairings::new(directory.path().join("tvs")));
        let mut attempt = Attempt {
            receivers: &mut receivers,
            receiver: &receiver,
            found: &Found::default(),
            report: &report,
            refresh: Refresh::new(),
        };
        let (queue, fed) = Queue::new(8);
        let (_silence, no_sound) = Queue::<()>::new(1);
        let mut pictures = Pictures::new(fed);
        let mut sounds = silent(no_sound);

        // Every picture is a keyframe, so that it does not matter when one is left out.
        let show = async |data: &Arc<[u8]>, enough: &dyn Fn() -> bool| {
            while !enough() {
                queue.put(Picture {
                    codec: Codec::H264,
                    data: Arc::clone(data),
                    keyframe: true,
                    contiguous: true,
                    received: Instant::now(),
                });
                sleep(Duration::from_millis(16)).await;
            }
        };
        let (before, after) = (keyframe(AT_14_MBITS)?, keyframe(AT_4_MBITS)?);
        let larger = keyframe(LARGER)?;
        let limit = Duration::from_secs(20);
        {
            let mut stream = pin!(attempt.stream(SoundLag::default(), &mut pictures, &mut sounds));
            let same_format = async {
                show(&before, &|| plays.get()).await;
                // tvpipe has judged the first of these long before they end.
                let changed = Instant::now();
                show(&after, &|| changed.elapsed() > Duration::from_millis(500)).await;
            };
            tokio::select! {
                shown = timeout(limit, same_format) => shown?,
                ended = &mut stream => return fail!("the stream ended: {ended:?}"),
            }
            tokio::select! {
                ended = timeout(limit, stream) => ended??,
                () = show(&larger, &|| false) => {}
            }
        }
        receivers.end_stream();
        assert_that!(receivers.finish_work().await, ok(eq(&Ended::NewFormat)));
        Ok(())
    }

    /// The test reaches a TV as a stream does, with no picture from the feed, and says that it is one.
    #[tokio::test]
    async fn the_test_plays_without_a_feed() -> googletest::Result<()> {
        let plays_test = Cell::new(false);
        let events = |event| {
            if let Event::On(Status {
                playing: Some(Playing { stage, is_test, .. }),
                ..
            }) = event
            {
                plays_test.set(is_test && stage == Stage::Streaming);
            }
        };
        let report = Report::new(&events);
        let directory = tempfile::tempdir()?;
        let (beep, sound_lag) = watch::channel(SoundLag::default());
        let receiver = page(Show::Test { sound_lag });
        report.connect(&receiver.tv, true);
        let mut receivers = Receivers::new(Pairings::new(directory.path().join("tvs")));
        let mut attempt = Attempt {
            receivers: &mut receivers,
            receiver: &receiver,
            found: &Found::default(),
            report: &report,
            refresh: Refresh::new(),
        };
        let (_no_picture, fed) = Queue::new(1);
        let (_silence, no_sound) = Queue::<()>::new(1);
        let mut pictures = Pictures::new(fed);
        let mut sounds = silent(no_sound);
        let plays = async {
            while !plays_test.get() {
                sleep(Duration::from_millis(16)).await;
            }
            // The user moves the beep while the test goes on.
            beep.send(SoundLag::from_millis(370).or_fail()?).or_fail()?;
            sleep(Duration::from_millis(300)).await;
            googletest::Result::<()>::Ok(())
        };
        tokio::select! {
            plays = timeout(Duration::from_secs(20), plays) => plays??,
            ended = attempt.run(&mut pictures, &mut sounds) => return fail!("the test ended: {ended:?}"),
        }
        assert_that!(plays_test.get(), eq(true));
        Ok(())
    }
}
