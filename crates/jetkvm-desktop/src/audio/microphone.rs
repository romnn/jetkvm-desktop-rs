//! The user's microphone, which the target's programs hear while the user has it on.
//!
//! The app has one [`Microphone`] for all its sessions and windows.
//! While it is not off, a [`job`] runs, which gives the target a microphone, opens the device, and
//! closes it again.
//! Only the end of that job turns it off, so windows that show whether it is off show all the time in
//! which the device can record.
//! See [ADR 31](../../../../adr/0031-the-microphone-is-on-for-one-session.md).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::microphone::{self, GAP, MOST_AGE, Voice, VoiceCodec, VoicePacket};
use jetkvm_desktop_client::rpc::RpcError;
use jetkvm_desktop_client::session::{CallError, Session};
use tokio::sync::watch;

use super::resample::Resampler;
use super::safety::{self, Endpoint, Guard};
use super::system::{self, System};
use super::{MicrophoneClaim, SessionAudio};
use crate::connection::error_chain;
use crate::tasks::Tasks;
use crate::{UserEvent, WindowProxy};

/// How long the job sleeps at most while the system records nothing.
const NAP: Duration = Duration::from_millis(20);

/// How long the system may take to hand over the first or the next bit of the recording.
///
/// A Bluetooth headset needs a second or two to turn its microphone on.
const STALLED: Duration = Duration::from_secs(5);

/// After how much of nothing but zeros the user hears of it: no working microphone is that quiet.
const SILENT: Duration = Duration::from_secs(2);

/// Why a JetKVM is offered no voice.
const OFF: &str = "The JetKVM's USB microphone is off. It can be turned on in its web interface, under \
                   Audio & Camera.";

/// The app's microphone, which the window's thread alone changes.
pub struct Microphone {
    state: State,
    /// The session whose switch the side window shows.
    offer: Option<Offer>,
    /// What the user has to know about it.
    note: Option<String>,
    window: WindowProxy,
}

enum State {
    Off,
    /// The user turned it on, and its job runs.
    On(#[expect(dead_code, reason = "held, never read: dropping it ends the job")] Stop),
    /// The job was told to end, and may still have to close the device.
    Stopping,
}

/// Ends the voice of a job when dropped, and with it the job.
struct Stop(Voice);

impl Drop for Stop {
    fn drop(&mut self) {
        let Self(voice) = self;
        voice.end();
    }
}

/// A session whose target may be able to have a microphone.
struct Offer {
    id: MicrophoneId,
    session: Session,
    audio: Arc<SessionAudio>,
    switch: Switch,
    /// Why there is no switch, or why the device may still refuse.
    reason: Option<String>,
}

/// Tells the switch of a session apart from those of every other one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MicrophoneId(pub u64);

/// The microphone as the windows show it.
#[derive(Debug, Clone, Copy, Default)]
pub struct MicrophoneView<'a> {
    pub light: Light,
    pub switch: Switch,
    pub note: Option<&'a str>,
}

/// What the side window offers for the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Switch {
    /// Nothing, as the target can have no microphone.
    #[default]
    Missing,
    /// Nothing yet, as the JetKVM has its USB microphone off.
    Blocked,
    Offered(MicrophoneId),
}

/// Whether the device may be recording, and whether the user wants it to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(test, derive(strum::EnumIter))]
pub enum Light {
    #[default]
    Off,
    On,
    Stopping,
}

impl Light {
    /// What the windows say of it.
    pub fn text(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::On => Some("Microphone is on"),
            Self::Stopping => Some("Microphone is turning off"),
        }
    }
}

/// What the job tells the window.
#[derive(Debug)]
pub enum News {
    /// The device answered whether the target of the session with this switch can have a microphone,
    /// or why that is unknown.
    Answered(MicrophoneId, Result<microphone::Offer, String>),
    /// The device of this `name` records, but has given nothing but zeros for a while if it is
    /// `silent`.
    Records { name: String, silent: bool },
    /// The device is closed and the job is over, because of this problem or because it was told to.
    Ended(Option<String>),
}

impl Microphone {
    pub fn new(window: WindowProxy) -> Self {
        Self {
            state: State::Off,
            offer: None,
            note: None,
            window,
        }
    }

    /// Asks the device of `session` whether its target can have a microphone, to offer it if so.
    pub fn offer(&mut self, session: Session, audio: Arc<SessionAudio>, tasks: &mut Tasks) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = MicrophoneId(NEXT.fetch_add(1, Ordering::Relaxed));
        tasks.spawn({
            let (session, window) = (session.clone(), self.window.clone());
            async move {
                let answer = microphone::offer(&session).await;
                let answer = answer.map_err(|err| error_chain(&err));
                window.tell(UserEvent::Microphone(News::Answered(id, answer)));
            }
        });
        self.offer = Some(Offer {
            id,
            session,
            audio,
            switch: Switch::Missing,
            reason: None,
        });
    }

    /// Ends the offer with its session.
    pub fn withdraw(&mut self) {
        self.turn_off();
        self.offer = None;
        self.note = None;
    }

    pub fn turn_on(&mut self, tasks: &mut Tasks) {
        self.start(tasks, system::permission(), open);
    }

    /// Starts the job, unless one still runs, for the device that `open` opens once there is
    /// `permission`.
    fn start<I: Input>(
        &mut self,
        tasks: &mut Tasks,
        permission: impl Future<Output = eyre::Result<()>> + Send + 'static,
        open: impl FnOnce(Sink, Guard) -> eyre::Result<Opened<I>> + Send + 'static,
    ) {
        let (State::Off, Some(Offer { session, audio, .. })) = (&self.state, &self.offer) else {
            return;
        };
        let session = session.clone();
        let audio = Arc::clone(audio);
        let Some(voice) = session.open_voice() else {
            return;
        };
        self.state = State::On(Stop(voice.clone()));
        self.note = None;
        let window = self.window.clone();
        // Give the recording job time to close the device when leaving.
        tasks.spawn_to_its_end(async move {
            let ended = job(&session, voice, audio, permission, open, window.clone()).await;
            let problem = ended.err().map(|err| format!("{err:#}"));
            tracing::info!(problem = problem.as_deref(), "the microphone is off");
            window.tell(UserEvent::Microphone(News::Ended(problem)));
        });
    }

    /// Lets nothing more go to the target, and tells the job to close the device.
    pub fn turn_off(&mut self) {
        if let State::On(_) = self.state {
            self.state = State::Stopping;
            self.note = None;
        }
    }

    /// Takes in what the job says, and returns whether the microphone stopped by itself.
    pub fn hear(&mut self, news: News) -> bool {
        match (news, &self.state) {
            (News::Records { name, silent }, State::On(_)) => {
                self.note = Some(if silent {
                    format!("{name} gives nothing but silence. It may be muted.")
                } else {
                    format!("This computer records {name} and sends it to the target.")
                });
                // What was missing as the session began is there now.
                if let Some(offer) = &mut self.offer {
                    offer.reason = None;
                }
            }
            (News::Ended(problem), state) => {
                let told = matches!(state, State::Stopping);
                let problem = problem.filter(|_| !told);
                self.note = problem.map(|problem| format!("The microphone is off: {problem}."));
                self.state = State::Off;
                return self.note.is_some();
            }
            (News::Answered(id, answer), _) => {
                if let Some(offer) = self.offer.as_mut().filter(|offer| offer.id == id) {
                    (offer.switch, offer.reason) = match answer {
                        // Turning it on asks again, as the target may have it by then.
                        Ok(microphone::Offer::Takes | microphone::Offer::Inactive) => {
                            (Switch::Offered(id), None)
                        }
                        Ok(microphone::Offer::Needs(remedy)) => {
                            (Switch::Offered(id), Some(format!("{remedy}.")))
                        }
                        Ok(microphone::Offer::Nothing) => (Switch::Missing, None),
                        // The web interface, which can change this, takes over the session.
                        Ok(microphone::Offer::Off) => (Switch::Blocked, Some(OFF.into())),
                        Err(problem) => (Switch::Offered(id), Some(problem)),
                    };
                }
            }
            (News::Records { .. }, _) => {}
        }
        false
    }

    /// Whether the device may be recording, and whether the user wants it to.
    pub fn light(&self) -> Light {
        match self.state {
            State::Off => Light::Off,
            State::On(_) => Light::On,
            State::Stopping => Light::Stopping,
        }
    }

    /// Returns the microphone as the side window shows it.
    pub fn view(&self) -> MicrophoneView<'_> {
        let offer = self.offer.as_ref();
        let reason = offer.and_then(|offer| offer.reason.as_deref());
        MicrophoneView {
            light: self.light(),
            switch: offer.map(|offer| offer.switch).unwrap_or_default(),
            note: self.note.as_deref().or(reason),
        }
    }
}

/// Gives the target of `session` a microphone and records for it, until the `voice` ends.
///
/// The device is closed and the target's microphone removed once this returns.
async fn job<I: Input>(
    session: &Session,
    voice: Voice,
    audio: Arc<SessionAudio>,
    permission: impl Future<Output = eyre::Result<()>>,
    open: impl FnOnce(Sink, Guard) -> eyre::Result<Opened<I>> + Send + 'static,
    window: WindowProxy,
) -> eyre::Result<()> {
    tokio::select! {
        () = voice.ended() => {}
        allowed = permission => allowed?,
    }
    if !voice.is_open() {
        return Ok(());
    }
    let guard = match session.kind() {
        Kind::Computer => Guard::Nothing,
        Kind::JetKvm => check_jetkvm(session).await?,
    };
    let mut claims = audio.microphone.subscribe();
    let (enabled, mut sending) = watch::channel(None);
    let mut requested = None;
    let recorded = {
        let enable = async {
            tokio::select! {
                biased;
                () = voice.ended() => Ok(()),
                result = enable_on_claims(session, claims.clone(), enabled, &mut requested) => result,
            }
        };
        tokio::pin!(enable);
        tokio::select! {
            biased;
            result = &mut enable => result,
            () = async { let _ = sending.wait_for(Option::is_some).await; } => {
                let recording = voice.clone();
                let claims = claims.clone();
                let mut device = tokio::task::spawn_blocking(move || {
                    record(&recording, &audio, |sink| open(sink, guard), &window, |packet| {
                        if *sending.borrow() == Some(*claims.borrow()) {
                            recording.send(packet);
                        }
                    })
                });
                let result = tokio::select! {
                    result = &mut enable => {
                        voice.end();
                        let _ = device.await;
                        result
                    }
                    result = &mut device => result.unwrap_or_else(|_| Err(eyre::eyre!("it crashed"))),
                };
                result.and_then(|()| {
                    voice.problem().map_or(Ok(()), |problem| Err(eyre::eyre!("{problem}")))
                })
            }
        }
    };
    let Some(claim) = requested else {
        return recorded;
    };
    // A failed enable can still have added the target's microphone.
    let disabled = tokio::select! {
        biased;
        _ = claims.wait_for(|current| *current != claim) => return recorded,
        answer = microphone::switch(session, false) => answer,
    };
    match disabled {
        // With the session, the target's microphone is gone too.
        Ok(()) | Err(CallError::SessionClosed) => {}
        Err(err) => {
            let reason = error_chain(&err);
            tracing::warn!(%reason, "the target may still show a microphone");
        }
    }
    recorded
}

/// Enables the target's microphone once per claim, dropping a request if its claim ends first.
async fn enable_on_claims(
    session: &Session,
    mut claims: watch::Receiver<MicrophoneClaim>,
    enabled: watch::Sender<Option<MicrophoneClaim>>,
    requested: &mut Option<MicrophoneClaim>,
) -> eyre::Result<()> {
    while let Ok(claim) = claims
        .wait_for(|claim| *claim != MicrophoneClaim::Pending)
        .await
        .map(|claim| *claim)
    {
        match claim {
            MicrophoneClaim::Ended => return Ok(()),
            MicrophoneClaim::Unavailable => {
                eyre::bail!("the other computer did not start a microphone session")
            }
            MicrophoneClaim::Independent | MicrophoneClaim::Ready(_) | MicrophoneClaim::Pending => {
            }
        }
        let changed = claims.wait_for(|current| *current != claim);
        tokio::pin!(changed);
        tokio::select! {
            biased;
            _ = &mut changed => continue,
            answer = async {
                *requested = Some(claim);
                microphone::switch(session, true).await
            } => match answer {
                Ok(()) => enabled.send_replace(Some(claim)),
                Err(CallError::Rpc(RpcError { code: microphone::NO_MICROPHONE, message, .. })) => {
                    eyre::bail!(message);
                }
                Err(err) => eyre::bail!("the target adds none: {}", error_chain(&err)),
            },
        };
        let _ = changed.await;
    }
    Ok(())
}

/// Asks the JetKVM of `session` whether the target has its USB microphone now, and returns what the
/// recording has to keep away from.
async fn check_jetkvm(session: &Session) -> eyre::Result<Guard> {
    let (offer, identity) = tokio::join!(microphone::offer(session), super::identity(session));
    match offer.wrap_err("the JetKVM does not say whether the target has its USB microphone")? {
        microphone::Offer::Takes => Guard::new(identity).map_err(eyre::Report::msg),
        microphone::Offer::Inactive => Err(eyre::eyre!(
            "the JetKVM's USB microphone is on in its settings, but the target does not have it"
        )),
        microphone::Offer::Needs(_) | microphone::Offer::Off | microphone::Offer::Nothing => Err(
            eyre::eyre!("the JetKVM's USB microphone is off in its settings"),
        ),
    }
}

/// A microphone of this computer that is open, but may not record yet; it closes when dropped.
pub trait Input {
    /// Starts to record it.
    fn start(&self) -> eyre::Result<()>;
}

/// What the job needs to know of an [`Input`].
struct Opened<I> {
    input: I,
    name: String,
    /// Its samples per second.
    rate: u32,
    physical: bool,
}

/// Opens the default microphone, which hands what it records to `sink`.
///
/// The `guard` keeps it away from the one of the JetKVM that the session is with.
fn open(sink: Sink, guard: Guard) -> eyre::Result<Opened<system::Recording>> {
    let system = System::connect()?;
    let microphone = safety::select_microphone(system.default_microphone()?, guard)
        .map_err(|reason| eyre::eyre!(reason))?;
    let Endpoint {
        name,
        rate,
        hardware,
        ..
    } = microphone.endpoint();
    Ok(Opened {
        input: system.record(&microphone, sink)?,
        name: name.clone(),
        rate: *rate,
        physical: hardware.is_physical(),
    })
}

/// Records from the microphone that `open` opens until the `voice` ends; fails once it gives nothing
/// more.
fn record<I: Input>(
    voice: &Voice,
    audio: &SessionAudio,
    open: impl FnOnce(Sink) -> eyre::Result<Opened<I>>,
    window: &WindowProxy,
    mut send: impl FnMut(VoicePacket),
) -> eyre::Result<()> {
    if !voice.is_open() {
        return Ok(());
    }
    let (ring, mut recorded) = rtrb::RingBuffer::new(BLOCKS);
    let signs = Arc::new(Signs::default());
    let Opened {
        input,
        name,
        rate,
        physical,
    } = open(Sink {
        ring,
        signs: Arc::clone(&signs),
        job: std::thread::current(),
    })?;
    let mut packets = Packets::new(voice.codec(), rate)?;
    if !voice.is_open() {
        return Ok(());
    }
    signs.delivered();
    input.start()?;
    let mut echo = (physical && audio.may_play())
        .then(|| audio.echo.listen(voice.codec().sample_rate()))
        .transpose()?;
    tracing::info!(microphone = %name, rate, "the microphone is on");

    let mut last_loud = Instant::now();
    let mut told = None;
    while voice.is_open() {
        if let Some(reason) = signs.failure.get() {
            eyre::bail!("{name} failed: {reason}");
        }
        let Ok(block) = recorded.pop() else {
            eyre::ensure!(!recorded.is_abandoned(), "the system ended the recording");
            eyre::ensure!(
                signs.since_delivery() < STALLED,
                "nothing comes from {name} any more"
            );
            std::thread::park_timeout(NAP);
            continue;
        };
        if block.recorded.elapsed() > MOST_AGE {
            continue;
        }
        if block.samples().iter().any(|&sample| sample != 0.0) {
            last_loud = Instant::now();
        }
        packets.take(&block, |mut packet| {
            if let Some(echo) = &mut echo {
                echo.cancel(&mut packet);
            }
            send(packet);
        });
        let silent = last_loud.elapsed() >= SILENT;
        if told != Some(silent) {
            told = Some(silent);
            let name = name.clone();
            window.tell(UserEvent::Microphone(News::Records { name, silent }));
        }
    }
    Ok(())
}

/// How many samples a block has at most, and how many blocks wait for the job at most: a tenth of a
/// second and more, whatever the microphone hands over at a time.
const BLOCK: usize = 256;
const BLOCKS: usize = 128;

/// A part of the recording.
struct Block {
    /// When its first sample was recorded.
    recorded: Instant,
    length: usize,
    samples: [f32; BLOCK],
}

impl Block {
    fn samples(&self) -> &[f32] {
        self.samples.get(..self.length).unwrap_or_default()
    }
}

/// Where the system puts what it records, on a thread that must not wait.
pub struct Sink {
    ring: rtrb::Producer<Block>,
    pub signs: Arc<Signs>,
    job: Thread,
}

impl Sink {
    /// Hands over `samples` that were recorded at this `rate`, the first of them so long `ago`, or all of
    /// them just now where the system does not say; what there is no room for is lost.
    pub fn write(
        &mut self,
        rate: u32,
        ago: Option<Duration>,
        mut samples: impl ExactSizeIterator<Item = f32>,
    ) {
        let now = Instant::now();
        let ago = ago.unwrap_or_else(|| length(samples.len(), rate));
        let mut recorded = now.checked_sub(ago).unwrap_or(now);
        if samples.len() > 0 {
            self.signs.delivered();
        }
        while samples.len() > 0 {
            let mut block = Block {
                recorded,
                length: samples.len().min(BLOCK),
                samples: [0.0; BLOCK],
            };
            for (place, sample) in block.samples.iter_mut().zip(&mut samples) {
                *place = sample;
            }
            recorded += length(block.length, rate);
            if self.ring.push(block).is_err() {
                break;
            }
        }
        self.job.unpark();
    }
}

/// What the system's thread tells beside the recording.
pub struct Signs {
    opened: Instant,
    /// When it last handed over something, in microseconds after `opened`.
    delivered: AtomicU64,
    /// Why the recording ended.
    failure: OnceLock<String>,
}

impl Default for Signs {
    fn default() -> Self {
        Self {
            opened: Instant::now(),
            delivered: AtomicU64::new(0),
            failure: OnceLock::new(),
        }
    }
}

impl Signs {
    /// Notes that the recording ended for this `reason`.
    #[cfg_attr(
        all(target_os = "linux", not(test)),
        expect(dead_code, reason = "a sound server only ends the recording")
    )]
    pub fn fail(&self, reason: impl std::fmt::Display) {
        self.failure.get_or_init(|| reason.to_string());
    }

    fn delivered(&self) {
        let now = u64::try_from(self.opened.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.delivered.store(now, Ordering::Relaxed);
    }

    fn since_delivery(&self) -> Duration {
        let delivered = Duration::from_micros(self.delivered.load(Ordering::Relaxed));
        self.opened.elapsed().saturating_sub(delivered)
    }
}

/// Returns how long so many `samples` last at this `rate`.
fn length(samples: usize, rate: u32) -> Duration {
    Duration::from_secs(samples as u64) / rate
}

/// The recording on its way to the target: converted to the codec's rate and cut into packets.
struct Packets {
    codec: VoiceCodec,
    /// The samples of one packet.
    length: usize,
    /// `None` while the microphone runs at the codec's rate.
    resampler: Option<Resampler<1>>,
    rate: u32,
    /// The samples that wait for the rest of their packet.
    waiting: Vec<f32>,
    /// How long what was taken in lasts beyond the packets made of it.
    held: Duration,
    /// When the oldest of that was recorded.
    oldest: Instant,
    /// When the last block ended.
    end: Option<Instant>,
}

impl Packets {
    /// Takes a recording at `rate`.
    fn new(codec: VoiceCodec, rate: u32) -> eyre::Result<Self> {
        let length = usize::try_from(codec.samples(codec.packet_time()))?;
        Ok(Self {
            codec,
            length,
            resampler: (rate != codec.sample_rate())
                .then(|| Resampler::for_packets(rate, codec.sample_rate(), length))
                .transpose()?,
            rate,
            waiting: Vec::new(),
            held: Duration::ZERO,
            oldest: Instant::now(),
            end: None,
        })
    }

    /// Takes in the next `block`, and hands each packet that it completes to `send`.
    fn take(&mut self, block: &Block, mut send: impl FnMut(VoicePacket)) {
        // Nothing from before a gap goes into a packet with what comes after it.
        let gap = self
            .end
            .map(|end| block.recorded.saturating_duration_since(end));
        if gap.is_some_and(|gap| gap > GAP) {
            self.waiting.clear();
            self.held = Duration::ZERO;
            if let Some(resampler) = &mut self.resampler {
                resampler.reset();
            }
        }
        if self.held.is_zero() {
            self.oldest = block.recorded;
        }
        let time = length(block.length, self.rate);
        let end = block.recorded + time;
        self.end = Some(end);
        self.held += time;

        if let Some(resampler) = &mut self.resampler {
            let (samples, _) = block.samples().as_chunks();
            resampler.process(samples, |[sample]| self.waiting.push(sample));
        } else {
            self.waiting.extend_from_slice(block.samples());
        }
        let packets = self.waiting.chunks_exact(self.length);
        let taken = self.waiting.len() - packets.remainder().len();
        for packet in packets {
            send(VoicePacket {
                samples: packet.to_vec(),
                recorded: self.oldest,
            });
            // The packet took all there was from before this block.
            self.held = self.held.saturating_sub(self.codec.packet_time());
            self.oldest = end.checked_sub(self.held).unwrap_or(end);
        }
        self.waiting.drain(..taken);
    }
}

#[cfg(test)]
mod tests {
    use color_eyre::eyre::OptionExt as _;
    use googletest::prelude::*;
    use jetkvm_desktop_client::pairing::KeyPair;
    use jetkvm_desktop_client::session::{
        Acquaintance, Audio, Cipher, Destination, SessionOptions, VideoCodecs,
    };
    use jetkvm_desktop_device::{Computer, Device, DeviceOptions, Event, Viewer};
    use serde_json::json;
    use tokio::sync::{mpsc, oneshot, watch};

    use super::*;

    const RATE: u32 = 48_000;

    /// How long a step of a test may take before it counts as failed.
    const STEP_LIMIT: Duration = Duration::from_secs(10);

    /// What the job does, in this order.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Step {
        Ask,
        AddToTarget,
        Open,
        Start,
        Close,
        RemoveFromTarget,
    }

    /// Tells the test of each step, which then waits until the test lets it go on.
    #[derive(Clone)]
    struct Steps(mpsc::UnboundedSender<(Step, oneshot::Sender<()>)>);

    impl Steps {
        fn reach(&self, step: Step) -> oneshot::Receiver<()> {
            let Self(steps) = self;
            let (go, gone) = oneshot::channel();
            steps.send((step, go)).ok();
            gone
        }
    }

    struct FakeInput(Steps);

    impl Input for FakeInput {
        fn start(&self) -> eyre::Result<()> {
            let Self(steps) = self;
            steps.reach(Step::Start).blocking_recv()?;
            Ok(())
        }
    }

    impl Drop for FakeInput {
        fn drop(&mut self) {
            let Self(steps) = self;
            steps.reach(Step::Close).blocking_recv().ok();
        }
    }

    /// The app's microphone in a session.
    struct Trial {
        tasks: Tasks,
        microphone: Microphone,
        news: mpsc::UnboundedReceiver<News>,
        steps: Steps,
        reached: mpsc::UnboundedReceiver<(Step, oneshot::Sender<()>)>,
        sinks: mpsc::UnboundedReceiver<Sink>,
        sink: mpsc::UnboundedSender<Sink>,
        /// The position of each packet.
        voice: mpsc::UnboundedReceiver<u64>,
        /// What the device answers to `getMicrophoneState` from now on, or why it has no microphone.
        answer: watch::Sender<Result<serde_json::Value, &'static str>>,
        /// Ends the voice, for the reason that the computer gives.
        lose: mpsc::UnboundedSender<&'static str>,
        /// Kept, as the session ends with it.
        #[expect(dead_code, reason = "held, never read: dropping it ends the session")]
        device: Device,
    }

    impl Trial {
        /// Starts a session with a computer, or with a JetKVM.
        async fn new(computer: bool) -> eyre::Result<Self> {
            let computer = computer.then(Computer::default);
            let acquaintance = Acquaintance {
                own: Some(Arc::new(KeyPair::generate())),
                known: computer
                    .iter()
                    .map(|computer| computer.key.public())
                    .collect(),
                ..Acquaintance::default()
            };
            let mut device = Device::start(DeviceOptions {
                computer,
                ..DeviceOptions::default()
            })
            .await?;
            let (answer, answers) = watch::channel(Ok(json!({"enabled": true})));
            let mut options = SessionOptions {
                destination: Destination::any(device.address().to_string().parse()?),
                acquaintance,
                codecs: VideoCodecs {
                    h265: true,
                    h264: true,
                },
                video_from_computer: true,
                cipher: Cipher::default(),
                login: None,
                statistics: false,
                tap: None,
            };
            let (frames, _) = std::sync::mpsc::sync_channel(1);
            let (session, _) =
                Session::connect(&mut options, frames, Some(Audio::Microphone)).await?;
            let viewer = device.accept().await.ok_or_eyre("nobody came")?;

            let (steps, reached) = mpsc::unbounded_channel();
            let steps = Steps(steps);
            let (heard, voice) = mpsc::unbounded_channel();
            let (lose, reasons) = mpsc::unbounded_channel();
            tokio::spawn(stand_in(viewer, steps.clone(), answers, reasons, heard));
            let (tell, news) = mpsc::unbounded_channel();
            let window = WindowProxy::new(move |event| {
                if let UserEvent::Microphone(news) = event {
                    tell.send(news).ok();
                }
                Ok(())
            });
            let mut microphone = Microphone::new(window);
            let mut tasks = Tasks::new(tokio::runtime::Handle::current());
            microphone.offer(session, Arc::default(), &mut tasks);
            let (sink, sinks) = mpsc::unbounded_channel();
            let mut trial = Self {
                tasks,
                microphone,
                news,
                steps,
                reached,
                sinks,
                sink,
                voice,
                answer,
                lose,
                device,
            };
            trial.hear().await?;
            let switch = trial.microphone.view().switch;
            assert_that!(switch, matches_pattern!(Switch::Offered(anything())));
            Ok(trial)
        }

        fn turn_on(&mut self) {
            self.turn_on_as(false);
        }

        fn turn_on_as(&mut self, physical: bool) {
            let (steps, sink) = (self.steps.clone(), self.sink.clone());
            let permission = steps.reach_later(Step::Ask);
            self.microphone
                .start(&mut self.tasks, permission, move |recorded, _| {
                    sink.send(recorded).ok();
                    steps.reach(Step::Open).blocking_recv()?;
                    Ok(Opened {
                        input: FakeInput(steps),
                        name: "Test".into(),
                        rate: RATE,
                        physical,
                    })
                });
        }

        /// Waits until the job reaches its next step.
        async fn next_step(&mut self) -> eyre::Result<(Step, oneshot::Sender<()>)> {
            let next = tokio::time::timeout(STEP_LIMIT, self.reached.recv()).await?;
            next.ok_or_eyre("no more steps")
        }

        /// Lets the job go on up to this step, and returns what holds it there.
        async fn go_on_to(&mut self, step: Step) -> eyre::Result<oneshot::Sender<()>> {
            loop {
                let (reached, go) = self.next_step().await?;
                if reached == step {
                    return Ok(go);
                }
                go.send(()).ok();
            }
        }

        /// Hands the microphone the next that its job tells the window, and returns whether it
        /// stopped by itself.
        async fn hear(&mut self) -> eyre::Result<bool> {
            let news = tokio::time::timeout(STEP_LIMIT, self.news.recv()).await?;
            Ok(self.microphone.hear(news.ok_or_eyre("no more news")?))
        }
    }

    /// Stands in for the device of a [`Trial`], until the session ends.
    async fn stand_in(
        mut viewer: Viewer,
        steps: Steps,
        answers: watch::Receiver<Result<serde_json::Value, &'static str>>,
        mut reasons: mpsc::UnboundedReceiver<&'static str>,
        heard: mpsc::UnboundedSender<u64>,
    ) {
        loop {
            let event = tokio::select! {
                event = viewer.next() => event,
                Some(reason) = reasons.recv() => {
                    let reason = json!({"reason": reason});
                    viewer.notify("guestMicrophoneEnded", &reason);
                    continue;
                }
            };
            let Some(event) = event else { break };
            match event {
                Event::Call(call) if call.method() == "guestMicrophoneSet" => {
                    let on = call.params()["enabled"] == json!(true);
                    let step = if on {
                        Step::AddToTarget
                    } else {
                        Step::RemoveFromTarget
                    };
                    steps.reach(step).await.ok();
                    match *answers.borrow() {
                        Ok(_) => call.succeed(&json!(null)),
                        Err(reason) => call.fail(microphone::NO_MICROPHONE, reason),
                    }
                }
                Event::Call(call) if call.method() == "getUsbConfig" => {
                    call.succeed(&json!({"vendor_id": "0x1d6b", "product_id": "0x0104"}));
                }
                Event::Call(call) => match &*answers.borrow() {
                    Ok(state) => call.succeed(state),
                    Err(reason) => call.fail(microphone::NO_MICROPHONE, reason),
                },
                Event::Voice(packet) => {
                    heard.send(packet.position).ok();
                }
                _ => {}
            }
        }
    }

    impl Steps {
        fn reach_later(
            &self,
            step: Step,
        ) -> impl Future<Output = eyre::Result<()>> + Send + 'static {
            let steps = self.clone();
            async move { Ok(steps.reach(step).await?) }
        }
    }

    /// Turned off at any step, it never starts to record afterwards.
    /// The light stays on until the device is closed and the target's microphone gone, and until then
    /// no other job begins.
    #[tokio::test(flavor = "multi_thread")]
    async fn it_can_be_turned_off_at_any_step() -> eyre::Result<()> {
        use Step::{AddToTarget, Ask, Close, Open, RemoveFromTarget, Start};
        for (step, then) in [
            (Ask, vec![]),
            (AddToTarget, vec![RemoveFromTarget]),
            (Open, vec![Close, RemoveFromTarget]),
            (Start, vec![Close, RemoveFromTarget]),
        ] {
            let mut trial = Trial::new(true).await?;
            trial.turn_on();
            let held = trial.go_on_to(step).await?;
            assert_that!(trial.microphone.light(), eq(Light::On));
            trial.microphone.turn_off();
            trial.turn_on();
            held.send(()).ok();
            for next in then {
                let (reached, go) = trial.next_step().await?;
                assert_that!(reached, eq(next), "after {step:?}");
                assert_that!(trial.microphone.light(), eq(Light::Stopping));
                assert_that!(trial.news.try_recv(), err(anything()), "at {next:?}");
                go.send(()).ok();
            }
            assert_that!(trial.hear().await?, eq(false), "after {step:?}");
            assert_that!(trial.microphone.light(), eq(Light::Off), "after {step:?}");
            assert_that!(trial.microphone.view().note, none());

            trial.turn_on();
            trial.go_on_to(Start).await?.send(()).ok();
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_expired_claim_cancels_the_pending_microphone_request() -> eyre::Result<()> {
        let mut trial = Trial::new(true).await?;
        let audio = Arc::clone(
            &trial
                .microphone
                .offer
                .as_ref()
                .ok_or_eyre("no microphone offer")?
                .audio,
        );
        audio.awaits_claim();
        trial.turn_on();
        trial.go_on_to(Step::Ask).await?.send(()).ok();

        audio.microphone.send_replace(MicrophoneClaim::Ready(0));
        let first = trial.go_on_to(Step::AddToTarget).await?;
        audio.awaits_claim();
        audio.microphone.send_replace(MicrophoneClaim::Ready(1));
        first.send(()).ok();

        let (step, proceed) = trial.next_step().await?;
        assert_that!(step, eq(Step::AddToTarget));
        proceed.send(()).ok();
        trial.go_on_to(Step::Start).await?.send(()).ok();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_expired_claim_does_not_hold_the_switch_in_turning_off() -> eyre::Result<()> {
        let mut trial = Trial::new(true).await?;
        let audio = Arc::clone(
            &trial
                .microphone
                .offer
                .as_ref()
                .ok_or_eyre("no offer")?
                .audio,
        );
        audio.microphone.send_replace(MicrophoneClaim::Ready(0));
        trial.turn_on();
        trial.go_on_to(Step::Start).await?.send(()).ok();

        trial.microphone.turn_off();
        let disable = trial.go_on_to(Step::RemoveFromTarget).await?;
        audio.awaits_claim();
        // The service drops its reply when the claim expires.
        assert_that!(trial.hear().await?, eq(false));
        assert_that!(trial.microphone.light(), eq(Light::Off));
        disable.send(()).ok();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn turning_off_ends_the_request_before_the_device_closes() -> eyre::Result<()> {
        let mut trial = Trial::new(true).await?;
        let audio = Arc::clone(
            &trial
                .microphone
                .offer
                .as_ref()
                .ok_or_eyre("no offer")?
                .audio,
        );
        audio.microphone.send_replace(MicrophoneClaim::Ready(0));
        trial.turn_on();
        trial.go_on_to(Step::Start).await?.send(()).ok();

        audio.awaits_claim();
        trial.microphone.turn_off();
        let close = trial.go_on_to(Step::Close).await?;
        audio.microphone.send_replace(MicrophoneClaim::Ready(1));
        // The new claim starts with the microphone off and needs no request from this job.
        let next = tokio::time::timeout(Duration::from_millis(200), trial.next_step()).await;
        close.send(()).ok();
        assert_that!(next.is_err(), eq(true));
        assert_that!(trial.hear().await?, eq(false));
        assert_that!(trial.microphone.light(), eq(Light::Off));
        Ok(())
    }

    /// The target hears what is fresh, and a device that fails is closed before the window says why.
    #[tokio::test(flavor = "multi_thread")]
    async fn it_records_until_the_device_fails() -> eyre::Result<()> {
        let mut trial = Trial::new(true).await?;
        trial.turn_on();
        trial.go_on_to(Step::Start).await?.send(()).ok();
        let mut sink = trial.sinks.recv().await.ok_or_eyre("it was opened")?;
        let old = Block {
            recorded: Instant::now()
                .checked_sub(2 * MOST_AGE)
                .ok_or_eyre("the computer runs for longer")?,
            length: BLOCK,
            samples: [0.5; BLOCK],
        };
        sink.ring.push(old)?;
        sink.write(RATE, None, std::iter::repeat_n(0.5, 480));
        trial.hear().await?;
        let note = trial.microphone.view().note;
        assert_that!(note, some(contains_substring("records Test")));
        tokio::time::timeout(STEP_LIMIT, trial.voice.recv()).await?;

        sink.signs.fail("it was unplugged");
        let close = trial.go_on_to(Step::Close).await?;
        assert_that!(trial.microphone.light(), eq(Light::On));
        close.send(()).ok();
        trial.go_on_to(Step::RemoveFromTarget).await?.send(()).ok();
        assert_that!(trial.hear().await?, eq(true));
        assert_that!(trial.microphone.light(), eq(Light::Off));
        let note = trial.microphone.view().note;
        assert_that!(note, some(contains_substring("it was unplugged")));
        assert_that!(trial.voice.try_recv(), err(anything()));
        Ok(())
    }

    /// A computer says in its own words what is missing, until it has a microphone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_computer_says_what_its_microphone_needs() -> eyre::Result<()> {
        let mut trial = Trial::new(true).await?;
        trial.answer.send(Err("Install the driver"))?;
        let offer = trial.microphone.offer.as_ref();
        let session = offer.ok_or_eyre("there is a session")?.session.clone();
        trial
            .microphone
            .offer(session, Arc::default(), &mut trial.tasks);
        trial.hear().await?;
        let MicrophoneView { switch, note, .. } = trial.microphone.view();
        assert_that!(switch, matches_pattern!(Switch::Offered(anything())));
        assert_that!(note, some(eq("Install the driver.")));

        trial.turn_on();
        trial.go_on_to(Step::RemoveFromTarget).await?.send(()).ok();
        assert_that!(trial.hear().await?, eq(true));
        let note = trial.microphone.view().note;
        assert_that!(note, some(eq("The microphone is off: Install the driver.")));

        trial.answer.send(Ok(json!({"enabled": true})))?;
        trial.turn_on();
        trial.go_on_to(Step::Start).await?.send(()).ok();
        let mut sink = trial.sinks.recv().await.ok_or_eyre("it was opened")?;
        sink.write(RATE, None, std::iter::repeat_n(0.5, 480));
        trial.hear().await?;
        trial.microphone.turn_off();
        trial.go_on_to(Step::RemoveFromTarget).await?.send(()).ok();
        trial.hear().await?;
        assert_that!(trial.microphone.view().note, none());

        trial.turn_on();
        trial.go_on_to(Step::Start).await?.send(()).ok();
        trial.lose.send("The driver is gone")?;
        trial.go_on_to(Step::RemoveFromTarget).await?.send(()).ok();
        assert_that!(trial.hear().await?, eq(true));
        let note = trial.microphone.view().note;
        assert_that!(note, some(eq("The microphone is off: The driver is gone.")));
        Ok(())
    }

    /// Whatever a JetKVM said as the session began, it is asked again before anything is opened, and the
    /// window says why the target would hear nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_records_for_a_jetkvm_without_a_microphone() -> eyre::Result<()> {
        let mut trial = Trial::new(false).await?;
        for (answer, problem) in [
            (json!({"enabled": false}), "off in its settings"),
            (json!({"enabled": true, "active": false}), "does not have"),
            (json!("later"), "does not say"),
        ] {
            trial.answer.send(Ok(answer))?;
            trial.turn_on();
            trial.go_on_to(Step::Ask).await?.send(()).ok();
            trial.hear().await?;
            assert_that!(trial.microphone.light(), eq(Light::Off));
            let MicrophoneView { switch, note, .. } = trial.microphone.view();
            assert_that!(note, some(contains_substring(problem)));
            assert_that!(switch, matches_pattern!(Switch::Offered(anything())));
            assert_that!(trial.reached.try_recv(), err(anything()), "{problem}");
        }

        let active = json!({"enabled": true, "active": true});
        trial.answer.send(Ok(active))?;
        trial.turn_on();
        trial.go_on_to(Step::Start).await?.send(()).ok();
        Ok(())
    }

    /// A packet is as old as its oldest sample, also where the recording was interrupted for a moment.
    #[test]
    fn a_packet_is_as_old_as_its_oldest_sample() -> eyre::Result<()> {
        let start = Instant::now();
        let mut packets = Packets::new(VoiceCodec::Opus, RATE)?;
        let mut times = Vec::new();
        for time in [0, 45, 50, 55] {
            let block = Block {
                recorded: start + Duration::from_millis(time),
                length: 240,
                samples: [0.1; BLOCK],
            };
            packets.take(&block, |packet| times.push(packet.recorded - start));
        }
        assert_that!(
            times,
            elements_are![eq(&Duration::ZERO), eq(&Duration::from_millis(50))]
        );
        Ok(())
    }

    /// At any rate, a recording becomes packets that follow on each other, each with the time of its
    /// oldest sample, the first of them as soon as there is sound for it.
    /// Nothing from before a gap is in a packet after it.
    #[test]
    fn a_recording_becomes_even_packets() -> eyre::Result<()> {
        let start = Instant::now();
        let opus = [16_000, 44_100, 48_000, 96_000].map(|rate| (VoiceCodec::Opus, rate));
        let g722 = [16_000, 48_000].map(|rate| (VoiceCodec::G722, rate));
        for (codec, rate) in opus.into_iter().chain(g722) {
            let mut packets = Packets::new(codec, rate)?;
            let packet = codec.packet_time();
            let packet_ms = u64::try_from(packet.as_millis())?;
            let count = usize::try_from(rate)? / 1_000;
            let mut times = Vec::new();
            // 995 ms, a millisecond at a time, and after a pause of a second 25 ms more
            for time in (0..995).chain(1_995..2_020) {
                let block = Block {
                    recorded: start + Duration::from_millis(time),
                    length: count,
                    samples: [0.1; BLOCK],
                };
                packets.take(&block, |packet| times.push(packet.recorded - start));
            }
            let time = |index: usize| times.get(index).copied().unwrap_or_default();
            let after = times.iter().position(|time| time.as_millis() >= 1_995);
            let after = after.ok_or_eyre("no packet came after the pause")?;
            // The filter looks 2 ms ahead at 16 kHz.
            let most = usize::try_from(995 / packet_ms)?;
            assert_that!(after, ge(most - 1), "{codec:?} from {rate} Hz");
            assert_that!(
                time(after).as_millis(),
                eq(1_995),
                "{codec:?} from {rate} Hz"
            );
            for index in 0..after {
                let expected = packet * u32::try_from(index)?;
                let off = time(index).abs_diff(expected);
                // 44.1 samples do not fit into a millisecond.
                assert_that!(off, le(Duration::from_millis(3)), "{rate} Hz, {index}");
            }
        }
        Ok(())
    }

    /// Speaks as a microphone does, without a pause, until a packet arrives.
    ///
    /// The recording drops what is too old or may not be sent yet, so a single block may never arrive.
    async fn speak_until_heard<T>(
        sink: &mut Sink,
        heard: &mut mpsc::UnboundedReceiver<T>,
    ) -> eyre::Result<T> {
        let mut block = tokio::time::interval(Duration::from_millis(10));
        tokio::time::timeout(STEP_LIMIT, async {
            loop {
                tokio::select! {
                    packet = heard.recv() => return packet.ok_or_eyre("the recording ended"),
                    _ = block.tick() => sink.write(RATE, None, std::iter::repeat_n(0.5, 480)),
                }
            }
        })
        .await?
    }

    /// A physical microphone in a session that plays no sound opens no echo canceller and sends
    /// the first packet unmodified with no framing delay.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_recording_without_playback_skips_echo_cancellation() -> eyre::Result<()> {
        struct PlainInput;
        impl Input for PlainInput {
            fn start(&self) -> eyre::Result<()> {
                Ok(())
            }
        }
        let trial = Trial::new(true).await?;
        let offer = trial
            .microphone
            .offer
            .as_ref()
            .ok_or_eyre("no microphone offer")?;
        let voice = offer.session.open_voice().ok_or_eyre("no voice")?;
        let audio = Arc::new(SessionAudio::default());
        let stream = super::super::echo::RenderStream {
            rate: RATE,
            opened: Instant::now(),
        };
        let (sent_tx, mut sent_rx) = mpsc::unbounded_channel();
        let (sink_tx, mut sink_rx) = mpsc::unbounded_channel();
        let recording_voice = voice.clone();
        let recording_audio = Arc::clone(&audio);
        let window = WindowProxy::new(|_| Ok(()));
        let handle = tokio::task::spawn_blocking(move || {
            record(
                &recording_voice,
                &recording_audio,
                move |sink| {
                    sink_tx.send(sink).ok();
                    Ok(Opened {
                        input: PlainInput,
                        name: "Test".into(),
                        rate: RATE,
                        physical: true,
                    })
                },
                &window,
                |packet| {
                    sent_tx.send(packet).ok();
                },
            )
        });
        let mut sink = tokio::time::timeout(STEP_LIMIT, sink_rx.recv())
            .await?
            .ok_or_eyre("no sink")?;
        let first = speak_until_heard(&mut sink, &mut sent_rx).await?;
        // Without playback, no reference queue exists and the very first packet has zero delay.
        assert_that!(audio.echo.writer(stream, 0), none());
        assert_that!(first.samples, eq(&vec![0.5; 480]));
        voice.end();
        tokio::time::timeout(STEP_LIMIT, handle).await???;
        Ok(())
    }

    /// With playback enabled, a physical microphone attaches echo cancellation while the claim
    /// still gates packet delivery and blocks recording when unavailable.
    #[tokio::test(flavor = "multi_thread")]
    async fn echo_cancellation_and_claims_hold_together() -> eyre::Result<()> {
        // An unavailable claim ends the job before the microphone device is ever opened.
        let mut blocked = Trial::new(true).await?;
        let blocked_audio = Arc::clone(
            &blocked
                .microphone
                .offer
                .as_ref()
                .ok_or_eyre("no offer")?
                .audio,
        );
        blocked_audio
            .microphone
            .send_replace(MicrophoneClaim::Unavailable);
        blocked.turn_on_as(true);
        blocked.go_on_to(Step::Ask).await?.send(()).ok();
        assert_that!(blocked.hear().await?, eq(true));
        assert_that!(blocked.microphone.light(), eq(Light::Off));
        assert_that!(blocked.reached.try_recv(), err(anything()));

        // With playback enabled and an active claim, the reference tap is live and claim expiry
        // stops packets from going out until a renewed claim succeeds.
        let mut trial = Trial::new(true).await?;
        let audio = Arc::clone(
            &trial
                .microphone
                .offer
                .as_ref()
                .ok_or_eyre("no offer")?
                .audio,
        );
        audio.enable_playback();
        audio.microphone.send_replace(MicrophoneClaim::Ready(0));
        trial.turn_on_as(true);
        trial.go_on_to(Step::Start).await?.send(()).ok();
        let mut sink = trial.sinks.recv().await.ok_or_eyre("it was opened")?;
        // The first packet comes once the recording thread has attached the echo tap.
        speak_until_heard(&mut sink, &mut trial.voice).await?;
        let stream = super::super::echo::RenderStream {
            rate: RATE,
            opened: Instant::now(),
        };
        assert_that!(audio.echo.writer(stream, 0), some(anything()));

        // While the claim is pending renewal, nothing is sent to the target.
        audio.awaits_claim();
        while trial.voice.try_recv().is_ok() {}
        for _ in 0..5 {
            sink.write(RATE, None, std::iter::repeat_n(0.5, 480));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let sent = std::iter::from_fn(|| trial.voice.try_recv().ok()).count();
        // The recording thread may have been sending one when the claim ended.
        assert_that!(sent, le(1));

        // Once renewed, packets flow again.
        audio.microphone.send_replace(MicrophoneClaim::Ready(1));
        trial.go_on_to(Step::AddToTarget).await?.send(()).ok();
        speak_until_heard(&mut sink, &mut trial.voice).await?;
        Ok(())
    }
}
