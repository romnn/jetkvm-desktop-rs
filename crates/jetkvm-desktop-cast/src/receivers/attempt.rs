//! One attempt to play the stream on a TV, from the user's choice to the end.

use std::convert::Infallible;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use tvpipe::{ErrorKind, Event, H264, SessionState, Written};

use crate::pictures::{Pictures, Unit};
use crate::receivers::{Found, Receiver, Receivers, options};
use crate::refresh::Refresh;
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{Codec, Fed, PIN_TIMEOUT, Sound, Stage, TvError};

/// How long a TV that is ready may wait for a picture it can start at.
///
/// The JetKVM may have to be connected to anew for the first one, as it has to be H.264.
const PICTURE_WAIT: Duration = Duration::from_secs(20);

/// How long a TV that plays may wait for a picture before that is told, as a loss on the network
/// is made up for sooner.
const HICCUP: Duration = Duration::from_secs(1);

/// How often to look at how tvpipe is doing.
const LOOK: Duration = Duration::from_millis(100);

/// Why a stream has to end.
enum End {
    /// It has ended: tvpipe knows how.
    Ended,
    /// The pictures have another format from here on, which needs a new stream.
    NewFormat,
}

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
            tell(self.report, Stage::Connecting, false);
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
        let options = options(&self.receivers.pairings);
        let name = self.receiver.tv.name.clone();
        self.receivers.work = Some(spawn_blocking(move || pair_beside(&name, &options, &asks)));
        // Without a question it has ended already.
        if let Some(enter) = asked.recv().await {
            let pin = timeout(PIN_TIMEOUT, self.report.ask_pin()).await;
            let pin = pin.map_err(|_| TvError::PinExpired)?;
            // It may have ended meanwhile, which it tells itself.
            enter.send(pin.ok_or(TvError::OtherPin)?).ok();
        }
        self.receivers.finish_work().await
    }

    /// Starts a stream on the TV, and sends the pictures and the sound for as long as the
    /// pictures keep their format.
    ///
    /// It goes through three phases, one after the other: the TV connects, it waits for a
    /// picture it can start at, and it plays.
    /// From playing it goes back to waiting whenever it misses a picture.
    async fn stream<P>(
        &mut self,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Result<End, TvError> {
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
        let started = std::time::Instant::now();
        let stream = tvpipe::Stream::start(options).map_err(|err| TvError::new(&err))?;
        let stream = self.receivers.stream.insert(stream);
        if !accepted(stream, pictures, sounds).await {
            return Ok(End::Ended);
        }

        self.refresh.begin();
        let mut sent = Sent {
            stream,
            refresh: &mut self.refresh,
            report: self.report,
            started,
            rate: *rate,
            format: None,
        };
        let mut looks = tokio::time::interval(LOOK);
        loop {
            let end = tokio::select! {
                unit = pictures.next() => sent.picture(&unit, pictures)?,
                packet = sounds.fed() => {
                    sent.sound(packet, sounds)?;
                    None
                }
                _ = looks.tick() => sent.look(*pictures.codec.borrow())?,
            };
            if let Some(end) = end {
                return Ok(end);
            }
        }
    }
}

/// Tells how far the TV that is to play is, and whether it turned out to need H.264.
fn tell(report: &Report<'_>, stage: Stage, needs_h264: bool) {
    report.change(|status| {
        if let Some(playing) = &mut status.playing {
            playing.stage = stage;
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

/// One stream on a TV that has accepted the connection, which keeps the format of its pictures.
///
/// The TV waits for a picture it can start at, or plays: `refresh` knows which, and since when.
struct Sent<'a> {
    stream: &'a mut tvpipe::Stream,
    refresh: &'a mut Refresh,
    report: &'a Report<'a>,
    /// When the stream started, which its pictures and its sound count their time from.
    started: std::time::Instant,
    /// The rate of the sound.
    rate: u32,
    /// The parameter set of the first picture, once that is on its way.
    format: Option<Vec<u8>>,
}

impl Sent<'_> {
    /// Sends the next picture if the TV can use it; returns why the stream has to end with it,
    /// if it has.
    fn picture(&mut self, unit: &Unit, pictures: &Pictures) -> Result<Option<End>, TvError> {
        let Unit {
            picture,
            slices,
            after_drop,
        } = unit;
        self.refresh.note_gaps(picture.contiguous, *after_drop);
        let slices = slices.and_then(|start| picture.data.get(start..));
        let Some(slices) = slices else {
            return Ok(None);
        };
        if picture.codec != Codec::H264 {
            // The TV takes none of these, so the next one it takes has nothing to build on.
            self.refresh.lose();
            return Ok(None);
        }
        let mut keyframe = None;
        if picture.keyframe
            && let Some(format) = pictures.h264_format()
        {
            if self.format.get_or_insert_with(|| format.to_vec()) != format {
                return Ok(Some(End::NewFormat));
            }
            // Whatever asked for one before is answered by this one.
            self.stream.take_keyframe_request();
            keyframe = Some(pictures.keyframe(slices));
        }
        if keyframe.is_none() && !self.refresh.is_current() {
            return Ok(None);
        }
        let at = picture.received.saturating_duration_since(self.started);
        let unit = H264::new(at, picture.keyframe, true);
        let data = keyframe.as_deref().unwrap_or(&picture.data);
        let written = self.stream.write_h264(data, unit);
        match written.map_err(|err| TvError::new(&err))? {
            Written::Dropped => self.refresh.lose(),
            _ if keyframe.is_some() => self.refresh.start(),
            _ => {}
        }
        Ok(None)
    }

    /// Sends the next packet of sound, once the first picture is on its way.
    fn sound<P>(&mut self, packet: Fed<P>, sounds: &mut Sounds<P>) -> Result<(), TvError> {
        // The TV starts with a picture, and would keep all the sound until then.
        if self.format.is_none() {
            return Ok(());
        }
        let Sound {
            samples, received, ..
        } = sounds.decode(packet, Some(self.rate));
        let stereo: Vec<_> = samples.iter().flat_map(|&sample| [sample; 2]).collect();
        let at = received.saturating_duration_since(self.started);
        let written = self.stream.write_audio_f32(&stereo, at);
        written.map_err(|err| TvError::new(&err))
    }

    /// Looks at how the stream is doing and tells it, with the `codec` of the newest picture;
    /// returns why the stream has to end, if it has.
    ///
    /// Every wait for a picture the TV can start at is the same one, the first as any later,
    /// and fails when it lasts too long.
    /// A TV that plays waits for none, however few pictures a still screen sends.
    fn look(&mut self, codec: Option<Codec>) -> Result<Option<End>, TvError> {
        for event in self.stream.poll_events() {
            tracing::debug!(?event, "the TV's stream");
        }
        if self.stream.state() == SessionState::Ended {
            return Ok(Some(End::Ended));
        }
        if self.stream.take_keyframe_request() {
            self.refresh.lose();
        }
        let waited = self.refresh.lost_since();
        let waited = waited.map(|since| since.elapsed());
        if waited.is_some_and(|waited| waited > PICTURE_WAIT) {
            return Err(TvError::NoPicture);
        }
        let plays = waited.is_none_or(|waited| waited < HICCUP) && self.stream.started().is_some();
        let stage = if plays {
            Stage::Streaming
        } else {
            Stage::Connecting
        };
        tell(self.report, stage, codec == Some(Codec::H265));
        // A keyframe interrupts what the user sees on the computer, and is of use only once the
        // pictures are what the TV takes.
        if codec == Some(Codec::H264) && self.refresh.is_due() {
            self.report.want_keyframe();
        }
        Ok(None)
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
