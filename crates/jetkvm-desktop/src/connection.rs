//! Keeps a session on each way to the target: connects, reconnects after network failures, logs
//! in when the device asks for its password, and stops when another client takes over.
//!
//! Only the session of the way in use reaches the window; the other is ready to take its place.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::audio::{self, UsbIdentity};
use jetkvm_desktop_client::auth::{self, Login, LoginError};
use jetkvm_desktop_client::guest;
use jetkvm_desktop_client::power::{Power, Reading};
use jetkvm_desktop_client::session::{
    Cipher, CloseReason, ConnectError, EncodedFrame, Session, SessionEvent, SessionOptions,
    VideoCodecs,
};
use jetkvm_desktop_client::system_state::{self, Broker, Feed};
use jetkvm_desktop_video::VideoContext;
use tokio::sync::{mpsc, oneshot, watch};

use crate::audio::{AudioControl, Control, DeviceSettings};
use crate::pipeline::{DecoderAttempt, DecoderOutput, DecoderWorker, VIDEO_QUEUE};
use crate::tv::{Outlet, SessionTap};
use crate::ways::{self, ByWay, Preference, Way};
use crate::{Hardware, UserEvent, Window, WindowGone};

const FIRST_RETRY: Duration = Duration::from_millis(500);
const LAST_RETRY: Duration = Duration::from_secs(10);

/// How long a session must stay connected before a disconnect resets the reconnect backoff.
///
/// It is longer beside a JetKVM, so that OS Services that keeps failing does not keep changing
/// the way.
const fn stable_session(way: Way) -> Duration {
    match way {
        Way::Direct => Duration::from_secs(60),
        Way::JetKvm => Duration::from_secs(5),
    }
}

/// What the connection is doing, for the status display.
#[derive(Debug)]
pub enum Status {
    /// Connecting for the first time or after a failure.
    Connecting,
    /// Connected and streaming.
    Connected,
    /// Waiting before the next attempt.
    Retrying { after: Duration, reason: String },
    /// Not reconnecting until the user answers `reconnect`.
    Stopped {
        reason: String,
        reconnect: Answer<()>,
    },
    /// Waiting for the device's password as the answer to `password`; `reason` says why the
    /// last login did not do.
    ///
    /// Without `password`, the device refuses logins for now, and the connection asks again
    /// once it accepts them.
    PasswordRequired {
        reason: Option<String>,
        password: Answer<String>,
    },
}

/// The user's answer to what a [`Status`] asks, which the window takes once.
///
/// Each prompt has its own, so an answer can never reach a later prompt.
pub type Answer<T> = Option<oneshot::Sender<T>>;

/// What follows a connection attempt.
enum Next {
    /// Connect again after the backoff.
    Retry(String),
    /// Wait for the user to ask for a reconnect.
    Stop(String),
    /// Wait for the user's password.
    LogIn(Option<String>),
}

/// What the connections are to do.
pub struct Options {
    /// The address of the JetKVM, or of OS Services on a target without one.
    pub address: DeviceAddress,
    /// The address of OS Services on a target that has a JetKVM too.
    pub direct: Option<DeviceAddress>,
    /// Which of the two the user wants.
    pub preference: watch::Receiver<Preference>,
    /// The cipher every session asks the device to encrypt its media with first.
    pub cipher: Cipher,
    /// Where the JetKVM's own state comes from.
    pub broker: Broker,
    /// Whether to ask for the target's audio and play it.
    pub audio: bool,
    /// What streaming to TVs needs of the sessions.
    pub tv: crate::tv::Link,
}

/// Runs the connections on the current tokio runtime until the event loop goes away.
pub async fn run(options: Options, video_context: VideoContext, window: Window) {
    let Options {
        address,
        direct,
        preference,
        cipher,
        broker,
        audio,
        tv,
    } = options;
    // One decoder thread serves every attempt, so a decoder stuck in a driver call never
    // keeps the connection from reconnecting.
    let decoder = match DecoderWorker::spawn(video_context, window.clone()) {
        Ok(decoder) => decoder,
        Err(err) => {
            tracing::error!(%err, "failed to start the decoder thread");
            let status = Status::Stopped {
                reason: format!("the decoder thread did not start: {err}"),
                reconnect: None,
            };
            if window
                .send_event(UserEvent::Status(Way::JetKvm, status))
                .is_err()
            {
                tracing::debug!("the window closed before the decoder failed");
            }
            return;
        }
    };
    let shared = Shared {
        cipher,
        decoder,
        window,
        device_state_waiting: Arc::default(),
        broker,
        audio,
        outlet: tv.outlet,
        up: watch::Sender::default(),
        // The only way there is needs no switching.
        in_use: watch::Sender::new(direct.is_none().then_some(Way::JetKvm)),
    };
    let link = |way, address| Link {
        way,
        address,
        preference: preference.clone(),
        needs_h264: tv.needs_h264.clone(),
        shared: &shared,
    };
    let jetkvm = link(Way::JetKvm, address);
    let Some(direct) = direct else {
        return jetkvm.run().await;
    };
    // Whichever ends first does because the window is gone.
    tokio::select! {
        () = link(Way::Direct, direct).run() => {}
        () = jetkvm.run() => {}
        () = ways::switch(shared.up.subscribe(), preference.clone(), &shared.in_use) => {}
    }
}

/// What the connections of both ways share.
struct Shared {
    cipher: Cipher,
    decoder: DecoderWorker,
    window: Window,
    /// Whether a [`UserEvent::DeviceState`] waits for the window, of which every session
    /// together queues one at most.
    device_state_waiting: Arc<AtomicBool>,
    broker: Broker,
    audio: bool,
    outlet: Arc<Outlet>,
    /// Which ways can be used.
    up: watch::Sender<ByWay<bool>>,
    /// The way in use.
    in_use: watch::Sender<Option<Way>>,
}

impl Shared {
    /// Sends `event` to the window; once that is gone, the app ends anyway.
    fn tell(&self, event: UserEvent) {
        if self.window.send_event(event).is_err() {
            tracing::debug!("the window closed before the session");
        }
    }
}

/// The connection on one way.
struct Link<'a> {
    way: Way,
    address: DeviceAddress,
    preference: watch::Receiver<Preference>,
    needs_h264: watch::Receiver<bool>,
    shared: &'a Shared,
}

impl Link<'_> {
    /// Keeps a session on this way until the event loop goes away.
    ///
    /// The login lives only here, in memory, and is used again for every reconnect until the
    /// device refuses it.
    async fn run(mut self) {
        let mut retry = FIRST_RETRY;
        let mut login: Option<Login> = None;
        loop {
            // OS Services does no work for a user who chose the JetKVM.
            let way = self.way;
            let wanted = |preference: &Preference| {
                way == Way::JetKvm || *preference == Preference::Automatic
            };
            if self.preference.wait_for(wanted).await.is_err()
                || self.show(Status::Connecting).is_err()
            {
                return;
            }
            let (next, stable) = match self.attempt(login.clone()).await {
                // Not a failure, so the next one starts at once.
                Attempt::Closed(Why::OutOfUse | Why::NeedsH264) => continue,
                Attempt::Closed(Why::NoInput) => (
                    Next::Stop("OS Services does not take the keyboard and mouse there".into()),
                    false,
                ),
                Attempt::Ended { stable, reason } => (next_after(reason), stable),
                // A login the device refuses expired, or a login elsewhere replaced it; either
                // way only a new password helps.
                Attempt::Failed(ConnectError::PasswordRequired) => (
                    Next::LogIn(
                        login
                            .take()
                            .map(|_| "the device no longer accepts the login".to_owned()),
                    ),
                    false,
                ),
                Attempt::Failed(err) => {
                    let reason = error_chain(&err);
                    tracing::warn!(?way, %reason, "connecting failed");
                    (Next::Retry(reason), false)
                }
            };
            match next {
                Next::Retry(reason) => {
                    // A session that held long enough starts the backoff over.
                    if stable {
                        retry = FIRST_RETRY;
                    }
                    let status = Status::Retrying {
                        after: retry,
                        reason,
                    };
                    if self.show(status).is_err() {
                        return;
                    }
                    // Whatever the user chooses meanwhile takes effect at once.
                    let chosen = tokio::time::timeout(retry, self.preference.changed()).await;
                    if matches!(chosen, Ok(Err(_))) {
                        return;
                    }
                    retry = (retry * 2).min(LAST_RETRY);
                }
                Next::Stop(reason) => {
                    let (reconnect, answer) = oneshot::channel();
                    let status = Status::Stopped {
                        reason,
                        reconnect: Some(reconnect),
                    };
                    if self.show(status).is_err() || answer.await.is_err() {
                        return;
                    }
                    retry = FIRST_RETRY;
                }
                Next::LogIn(reason) => {
                    if self.log_in(reason, &mut login).await.is_err() {
                        return;
                    }
                    retry = FIRST_RETRY;
                }
            }
        }
    }

    /// Shows `status` in the window.
    fn show(&self, status: Status) -> Result<(), WindowGone> {
        let event = UserEvent::Status(self.way, status);
        self.shared.window.send_event(event)
    }

    /// Asks for the device's password until a login succeeds, and puts the new login in
    /// `login`.
    ///
    /// It stays empty when the device turns out to have no password any more.
    async fn log_in(
        &self,
        mut reason: Option<String>,
        login: &mut Option<Login>,
    ) -> Result<(), WindowGone> {
        // The device refused the old login, so it goes before the prompt waits for the user.
        *login = None;
        loop {
            let (password, answer) = oneshot::channel();
            let status = Status::PasswordRequired {
                reason: reason.take(),
                password: Some(password),
            };
            self.show(status)?;
            // The password lives only for its one login, not through the waits that follow.
            let outcome = {
                let password = answer.await.map_err(|_| WindowGone)?;
                self.show(Status::Connecting)?;
                auth::login(&self.address, &password).await
            };
            let refused = match outcome {
                Ok(new) => {
                    *login = Some(new);
                    return Ok(());
                }
                // A device whose password was removed needs no login.
                Err(LoginError::NoPassword) => return Ok(()),
                Err(LoginError::LockedOut {
                    retry_after: Some(after),
                }) => {
                    // The device refuses every login until then, so none is asked for.
                    let status = Status::PasswordRequired {
                        reason: Some(format!(
                            "too many failed attempts; the device accepts logins again in {} s",
                            after.as_secs()
                        )),
                        password: None,
                    };
                    self.show(status)?;
                    tokio::time::sleep(after).await;
                    "too many failed attempts".to_owned()
                }
                Err(err) => error_chain(&err),
            };
            reason = Some(refused);
        }
    }

    /// Runs one session, from connecting until it ends.
    async fn attempt(&mut self, login: Option<Login>) -> Attempt {
        let Shared {
            window,
            decoder,
            audio,
            outlet,
            up,
            ..
        } = self.shared;
        let way = self.way;
        let (video_sender, video) = std::sync::mpsc::sync_channel(VIDEO_QUEUE);
        // OS Services has no sound, for which the JetKVM lends its own.
        let (audio_sender, audio_queues) = (*audio && way == Way::JetKvm)
            .then(crate::audio::queues)
            .unzip();
        let only_h264 = *self.needs_h264.borrow_and_update();
        let tap = Arc::new(SessionTap::new(Arc::clone(outlet)));
        let options = self.options(login, only_h264, Arc::clone(&tap));
        let connected = Session::connect(options, video_sender, audio_sender).await;
        let (session, events) = match connected {
            Ok(connected) => connected,
            Err(err) => return Attempt::Failed(err),
        };
        // Each attempt has its own player, which starts after the window knows its controls, so
        // its reports follow them, and no audio of one session plays in another.
        let player = audio_queues.and_then(|queues| {
            let sound = UserEvent::Sound(Some(queues.control.clone()));
            window.send_event(sound).ok()?;
            queues.spawn(window.clone())
        });
        let running = Running {
            session,
            events,
            video,
            // Each attempt has its own, so no picture of one session can reach another's window.
            output: Arc::default(),
            tap,
            sound: player.as_ref().map(|player| player.control.clone()),
            only_h264,
        };
        let output = Arc::clone(&running.output);
        let ended = self.follow(running).await;
        // The window knows of the end, so the other way can take over.
        up.send_modify(|up| *up.of_mut(way) = false);
        // The decoder stops this attempt's work at its next step, or never starts it.
        decoder.end(&output);
        if way == Way::JetKvm {
            self.shared.tell(UserEvent::Hardware(None));
            self.shared.tell(UserEvent::Sound(None));
        }
        // Joining the player keeps two from overlapping across reconnects.
        if let Some(player) = player {
            player.join().await;
        }
        ended
    }

    /// What a session with this `login` asks the device for, which is H.265 too unless it may
    /// have `only_h264`.
    fn options(
        &self,
        login: Option<Login>,
        only_h264: bool,
        tap: Arc<SessionTap>,
    ) -> SessionOptions {
        SessionOptions {
            address: self.address.clone(),
            codecs: VideoCodecs {
                h265: !only_h264,
                h264: true,
            },
            cipher: self.shared.cipher,
            login,
            statistics: true,
            tap: Some(tap),
        }
    }

    /// Follows the session until it ends, and hands it to the window once its way is in use.
    async fn follow(&mut self, running: Running) -> Attempt {
        let Running {
            session,
            mut events,
            video,
            output,
            tap,
            sound,
            only_h264,
        } = running;
        let shared = self.shared;
        let way = self.way;
        let mut used = shared.in_use.subscribe();
        let mut video = Some(video);
        let mut connected_at: Option<Instant> = None;
        let mut input_ready = false;
        let mut in_use = false;
        let mut closed_for = None;
        // These run beside the events, so that what comes of them reaches the window before the
        // session's end.
        let mut news = Some(Box::pin(announce_news(shared, &session)));
        let mut service = None;
        let reason = loop {
            if in_use
                && let Some(connected) = connected_at
                && let Some(video) = video.take()
            {
                shared.decoder.attach(DecoderAttempt {
                    video,
                    session: session.clone(),
                    output: Arc::clone(&output),
                    connected,
                });
            }
            let step = tokio::select! {
                biased;
                Ok(_) = used.wait_for(|used| (*used == Some(way)) != in_use),
                    if closed_for.is_none() =>
                {
                    if in_use {
                        Err(Why::OutOfUse)
                    } else {
                        in_use = true;
                        tap.put_in_use();
                        let (session, output) = (session.clone(), Arc::clone(&output));
                        let event = UserEvent::Session { way, session, input_ready, output };
                        shared.tell(event);
                        continue;
                    }
                }
                event = events.recv() => Ok(event),
                () = finished(&mut news) => continue,
                why = finished(&mut service) => Err(why),
                Ok(_) = self.needs_h264.wait_for(|needed| *needed),
                    if !only_h264 && closed_for.is_none() => Err(Why::NeedsH264),
            };
            let event = match step {
                Ok(Some(event)) => event,
                Ok(None) => break CloseReason::Closed,
                Err(why) => {
                    tracing::info!(?way, ?why, "closing the session");
                    closed_for = Some(why);
                    session.close();
                    continue;
                }
            };
            let mut ended = None;
            match &event {
                SessionEvent::Connected => {
                    connected_at.get_or_insert_with(Instant::now);
                    shared.tell(UserEvent::Status(way, Status::Connected));
                }
                SessionEvent::InputReady => {
                    input_ready = true;
                    let served = serve(shared, way, &session, sound.clone());
                    service.get_or_insert_with(|| Box::pin(served));
                }
                SessionEvent::Closed(reason) => ended = Some(reason.clone()),
            }
            if in_use {
                shared.tell(UserEvent::SessionEvent(way, event));
            }
            if let Some(reason) = ended {
                break reason;
            }
        };
        match (closed_for, reason) {
            (Some(why), CloseReason::Closed) => Attempt::Closed(why),
            // Another client may have taken the device over first, which is not to be undone.
            (_, reason) => {
                let stable = connected_at.is_some_and(|at| at.elapsed() >= stable_session(way));
                Attempt::Ended { stable, reason }
            }
        }
    }
}

/// A session, and what goes with it.
struct Running {
    session: Session,
    events: mpsc::UnboundedReceiver<SessionEvent>,
    video: Receiver<EncodedFrame>,
    /// What its decoder hands over.
    output: Arc<DecoderOutput>,
    tap: Arc<SessionTap>,
    /// Its audio player, if it has one.
    sound: Option<AudioControl>,
    /// Whether it was asked for H.264 alone.
    only_h264: bool,
}

/// Decides from how a session ended whether to connect again on its own.
fn next_after(reason: CloseReason) -> Next {
    match reason {
        CloseReason::Disconnected(detail) => Next::Retry(detail),
        CloseReason::TakenOver => Next::Stop("another client took over the device".into()),
        CloseReason::SessionExpired => Next::LogIn(Some("the login expired".into())),
        CloseReason::Closed => Next::Stop("closed".into()),
    }
}

enum Attempt {
    /// The session ran and ended; `stable` says it stayed connected long enough to reset
    /// the backoff.
    Ended {
        stable: bool,
        reason: CloseReason,
    },
    Failed(ConnectError),
    /// This side closed the session.
    Closed(Why),
}

/// Why this side closed a session.
#[derive(Debug, Clone, Copy)]
enum Why {
    /// The other way is in use now, or none; closing released what the target held.
    OutOfUse,
    /// The next session has to have H.264.
    NeedsH264,
    /// OS Services takes no input, for which the JetKVM is there.
    NoInput,
}

/// Wakes the window for what the session has to tell besides its events.
async fn announce_news(shared: &Shared, session: &Session) {
    tokio::join!(
        announce_device_state(shared, session),
        announce_statistics(&shared.window, session)
    );
}

/// Wakes the window whenever the device reports something new, unless a wake-up it has not
/// handled yet already lets it find the newest state.
async fn announce_device_state(shared: &Shared, session: &Session) {
    let waiting = &shared.device_state_waiting;
    let mut states = session.device_state();
    while states.changed().await.is_ok() {
        if waiting.swap(true, Ordering::AcqRel) {
            continue;
        }
        let event = UserEvent::DeviceState(Arc::clone(waiting));
        if shared.window.send_event(event).is_err() {
            return;
        }
    }
}

/// Wakes the window for every new statistics of the session, about one a second.
async fn announce_statistics(window: &Window, session: &Session) {
    let mut statistics = session.statistics();
    while statistics.changed().await.is_ok() {
        if window.send_event(UserEvent::Statistics).is_err() {
            return;
        }
    }
}

/// Lets the way be used as soon as it can be, and does what its session needs from when that
/// takes input, for as long as it lasts; returns why the way is of no use, if that turns out.
async fn serve(shared: &Shared, way: Way, session: &Session, sound: Option<AudioControl>) -> Why {
    let can_be_used = || shared.up.send_modify(|up| *up.of_mut(way) = true);
    match way {
        Way::Direct => {
            if !shows_and_takes_input(session).await {
                return Why::NoInput;
            }
            can_be_used();
        }
        Way::JetKvm => {
            can_be_used();
            let device = watch::Sender::new(Feed::Waiting);
            tokio::join!(
                read_settings(session, &shared.window, sound, device.subscribe()),
                system_state::follow(session, shared.broker.clone(), &device),
                rest_beside_direct(session, shared.in_use.subscribe())
            );
        }
    }
    std::future::pending().await
}

/// Waits until OS Services shows a picture, and returns whether it takes the keyboard and the
/// mouse too.
async fn shows_and_takes_input(session: &Session) -> bool {
    let mut states = session.device_state();
    let shows = states.wait_for(|state| state.video.ready).await;
    shows.is_ok_and(|state| {
        let input = state.video.guest_input;
        input.is_none_or(|input| input.keyboard && input.mouse)
    })
}

/// Keeps the JetKVM from capturing and encoding video that nobody sees while the direct way is
/// in use.
///
/// A device that fails to stop its video only wastes it, and it is asked to go on in any case.
async fn rest_beside_direct(session: &Session, mut in_use: watch::Receiver<Option<Way>>) {
    for paused in [true, false].into_iter().cycle() {
        let direct = |in_use: &Option<Way>| (*in_use == Some(Way::Direct)) == paused;
        if in_use.wait_for(direct).await.is_err() {
            return;
        }
        if let Err(err) = guest::set_video_paused(session, paused).await {
            tracing::debug!(reason = %error_chain(&err), paused, "pausing the video failed");
        }
    }
}

/// Reads what the device offers to power the target with, then the one reading the
/// window shows until the device pushes another, and sends each to the window.
async fn read_power(session: &Session, window: &Window, device: watch::Receiver<Feed>) {
    let power = match Power::fetch(session).await {
        Ok(power) => power,
        Err(err) => {
            tracing::warn!(reason = %error_chain(&err), "reading the power controls failed");
            return;
        }
    };
    tracing::debug!(?power, "read the power controls");
    let extension = power.extension;
    let hardware = Hardware {
        session: session.clone(),
        power,
        state: session.device_state(),
        device,
    };
    if window
        .send_event(UserEvent::Hardware(Some(hardware)))
        .is_err()
    {
        return;
    }
    let Some(extension) = extension else {
        return;
    };
    match Reading::fetch(session, extension).await {
        Ok(reading) => {
            if window.send_event(UserEvent::PowerReading(reading)).is_err() {
                tracing::debug!("power reading after the window closed");
            }
        }
        Err(err) => tracing::warn!(reason = %error_chain(&err), "reading the power state failed"),
    }
}

/// Reads the power controls and the rate of the target's video for the window, and the audio
/// settings for the player, if there is one, side by side.
async fn read_settings(
    session: &Session,
    window: &Window,
    audio: Option<AudioControl>,
    device: watch::Receiver<Feed>,
) {
    let audio = async {
        if let Some(control) = audio {
            read_audio_settings(session, control).await;
        }
    };
    let video_rate = async {
        // A device without OS Services has none, and the settings then offer no choice.
        if let Err(err) = guest::read_video_rate(session).await {
            tracing::debug!(
                reason = %error_chain(&err),
                "reading the rate of the target's video failed"
            );
        }
    };
    tokio::join!(read_power(session, window, device), audio, video_rate);
}

/// Reads the device's audio settings and hands them to the player.
///
/// A device that cannot answer leaves a setting unknown, which never fails the session.
async fn read_audio_settings(session: &Session, control: AudioControl) {
    let enabled = audio::playback_enabled(session)
        .await
        .inspect_err(
            |err| tracing::warn!(reason = %error_chain(err), "reading the audio setting failed"),
        )
        .ok();
    let identity = UsbIdentity::fetch(session)
        .await
        .inspect_err(
            |err| tracing::warn!(reason = %error_chain(err), "reading the USB identity failed"),
        )
        .ok();
    tracing::debug!(?enabled, ?identity, "read the audio settings");
    control.send(Control::Settings(DeviceSettings { enabled, identity }));
}

/// Completes with the output of `future` once it is running and has finished, which
/// empties `future`; never completes while it is empty.
async fn finished<F: Future>(future: &mut Option<Pin<Box<F>>>) -> F::Output {
    let Some(running) = future else {
        return std::future::pending().await;
    };
    let output = running.as_mut().await;
    *future = None;
    output
}

pub fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage};
    use jetkvm_desktop_device::{Device, DeviceOptions, Event, HidInput, Viewer};
    use serde_json::json;
    use std::net::SocketAddr;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
    use tokio::task::JoinSet;

    /// How long a step of a test may take before it counts as failed.
    const STEP_LIMIT: Duration = Duration::from_secs(10);

    /// What a stand-in for a device saw.
    #[derive(Debug, PartialEq)]
    enum Seen {
        Viewer,
        Key { key: u8, pressed: bool },
        VideoPaused(bool),
        PowerButton,
        Left,
    }

    /// A stand-in for a JetKVM, or for OS Services, until it is dropped.
    struct StandIn {
        address: SocketAddr,
        seen: UnboundedReceiver<Seen>,
        #[expect(
            dead_code,
            reason = "held, never read: dropping the set ends the stand-in"
        )]
        playing: JoinSet<()>,
    }

    impl StandIn {
        /// Starts one at `address` that reports `state` as its video state.
        async fn start(address: SocketAddr, state: serde_json::Value) -> googletest::Result<Self> {
            let options = DeviceOptions {
                address,
                password: None,
            };
            let mut device = Device::start(options).await?;
            let address = device.address();
            let (sender, seen) = unbounded_channel();
            let mut playing = JoinSet::new();
            playing.spawn(async move {
                let mut viewer = device.accept().await;
                while let Some(current) = viewer {
                    viewer = play(&mut device, current, &state, &sender).await;
                }
            });
            Ok(Self {
                address,
                seen,
                playing,
            })
        }

        async fn jetkvm() -> googletest::Result<Self> {
            let state = json!({"ready": true, "source": "physical"});
            Self::start(any_port(), state).await
        }

        async fn os_services(address: SocketAddr, mouse: bool) -> googletest::Result<Self> {
            let input = json!({"keyboard": true, "mouse": mouse});
            let state = json!({"ready": true, "source": "guest", "guestInput": input});
            Self::start(address, state).await
        }

        async fn next(&mut self) -> googletest::Result<Seen> {
            within(self.seen.recv()).await?.or_fail()
        }

        /// Ends it as a crash would, and returns the address it leaves free.
        fn stop(self) -> SocketAddr {
            self.address
        }
    }

    /// Plays the device for `viewer` until it leaves, and returns the one after it.
    async fn play(
        device: &mut Device,
        mut viewer: Viewer,
        state: &serde_json::Value,
        seen: &UnboundedSender<Seen>,
    ) -> Option<Viewer> {
        let tell = |what| seen.send(what).ok();
        tell(Seen::Viewer)?;
        while let Some(event) = viewer.next().await {
            match event {
                Event::Ready => viewer.notify("videoInputState", state),
                Event::Input(HidInput::Key { key, pressed }) => {
                    tell(Seen::Key { key, pressed })?;
                }
                Event::Call(call) => match call.method() {
                    "getActiveExtension" => call.succeed(&json!("atx-power")),
                    "getWakeOnLanDevices" => call.succeed(&json!([])),
                    "setVideoStreamPaused" => {
                        tell(Seen::VideoPaused(call.params()["paused"] == true))?;
                        call.succeed(&json!(null));
                    }
                    "setATXPowerAction" => {
                        tell(Seen::PowerButton)?;
                        call.succeed(&json!(null));
                    }
                    _ => {}
                },
                Event::Input(_) | Event::KeyframeRequest => {}
            }
        }
        tell(Seen::Left)?;
        device.accept().await
    }

    /// The app's connections, with the test in the place of the window.
    struct App {
        events: UnboundedReceiver<UserEvent>,
        preference: watch::Sender<Preference>,
        #[expect(
            dead_code,
            reason = "held, never read: dropping it ends the TV's wishes"
        )]
        needs_h264: watch::Sender<bool>,
        #[expect(
            dead_code,
            reason = "held, never read: dropping the set ends the connections"
        )]
        connections: JoinSet<()>,
    }

    impl App {
        fn connect(jetkvm: SocketAddr, direct: Option<SocketAddr>) -> googletest::Result<Self> {
            let (sender, events) = unbounded_channel();
            let preference = watch::Sender::default();
            let needs_h264 = watch::Sender::new(false);
            let options = Options {
                address: jetkvm.to_string().parse()?,
                direct: direct
                    .map(|direct| direct.to_string().parse())
                    .transpose()?,
                preference: preference.subscribe(),
                cipher: Cipher::default(),
                broker: Broker::Device,
                audio: false,
                tv: crate::tv::Link {
                    outlet: Arc::default(),
                    needs_h264: needs_h264.subscribe(),
                },
            };
            let window = Window::new(move |event| sender.send(event).map_err(|_| WindowGone));
            let mut connections = JoinSet::new();
            connections.spawn(run(options, VideoContext::software(), window));
            Ok(Self {
                events,
                preference,
                needs_h264,
                connections,
            })
        }

        /// Waits for an event that `pick` takes something from, and drops those before it.
        async fn next<T>(
            &mut self,
            mut pick: impl FnMut(UserEvent) -> Option<T>,
        ) -> googletest::Result<T> {
            within(async {
                loop {
                    if let Some(picked) = pick(self.events.recv().await.or_fail()?) {
                        return Ok(picked);
                    }
                }
            })
            .await?
        }

        /// Waits until a session is put in use, and returns it if that is on `wanted`.
        async fn session(&mut self, wanted: Way) -> googletest::Result<Session> {
            let (way, session) = self
                .next(|event| match event {
                    UserEvent::Session { way, session, .. } => Some((way, session)),
                    _ => None,
                })
                .await?;
            verify_that!(way, eq(wanted))?;
            Ok(session)
        }
    }

    async fn within<T>(step: impl Future<Output = T>) -> googletest::Result<T> {
        Ok(tokio::time::timeout(STEP_LIMIT, step).await?)
    }

    fn any_port() -> SocketAddr {
        ([127, 0, 0, 1], 0).into()
    }

    fn press(session: &Session, key: u8) {
        session.send_hid(ClientMessage::Keypress {
            key: KeyUsage(key),
            pressed: true,
        });
    }

    fn pressed(key: u8) -> Seen {
        Seen::Key { key, pressed: true }
    }

    /// The computer is controlled directly while it can be, with the JetKVM's video paused and its
    /// power controls at hand; the JetKVM takes over as OS Services goes, and gives way as it
    /// comes back.
    #[gtest]
    #[tokio::test]
    async fn the_jetkvm_stands_in_for_the_direct_way() -> googletest::Result<()> {
        let mut jetkvm = StandIn::jetkvm().await?;
        let mut direct = StandIn::os_services(any_port(), true).await?;
        let mut app = App::connect(jetkvm.address, Some(direct.address))?;

        let session = app.session(Way::Direct).await?;
        press(&session, 4);
        expect_that!(direct.next().await?, eq(&Seen::Viewer));
        expect_that!(direct.next().await?, eq(&pressed(4)));
        expect_that!(jetkvm.next().await?, eq(&Seen::Viewer));
        expect_that!(jetkvm.next().await?, eq(&Seen::VideoPaused(true)));

        // Power goes to the JetKVM meanwhile.
        let hardware = app
            .next(|event| match event {
                UserEvent::Hardware(hardware) => hardware,
                _ => None,
            })
            .await?;
        let offers = hardware.power.offers();
        within(offers.first().or_fail()?.take(&hardware.session)).await??;
        expect_that!(jetkvm.next().await?, eq(&Seen::PowerButton));

        // OS Services goes, with a key held.
        let address = direct.stop();
        let session = app.session(Way::JetKvm).await?;
        press(&session, 5);
        let after = [jetkvm.next().await?, jetkvm.next().await?];
        expect_that!(
            after,
            unordered_elements_are![eq(&Seen::VideoPaused(false)), eq(&pressed(5))]
        );

        // It comes back, and what the JetKVM still holds is released.
        let mut direct = StandIn::os_services(address, true).await?;
        let session = app.session(Way::Direct).await?;
        press(&session, 6);
        expect_that!(direct.next().await?, eq(&Seen::Viewer));
        expect_that!(direct.next().await?, eq(&pressed(6)));
        let mut left = Vec::new();
        while left.last() != Some(&Seen::VideoPaused(true)) {
            left.push(jetkvm.next().await?);
        }
        expect_that!(left, contains(eq(&Seen::Left)));
        Ok(())
    }

    /// The JetKVM stays in use while the user wants it, and OS Services is left alone.
    #[gtest]
    #[tokio::test]
    async fn the_user_chooses_the_jetkvm() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let mut direct = StandIn::os_services(any_port(), true).await?;
        let mut app = App::connect(jetkvm.address, Some(direct.address))?;
        app.session(Way::Direct).await?;

        app.preference.send_replace(Preference::JetKvm);
        app.session(Way::JetKvm).await?;
        expect_that!(direct.next().await?, eq(&Seen::Viewer));
        expect_that!(direct.next().await?, eq(&Seen::Left));
        let again = tokio::time::timeout(Duration::from_secs(1), direct.next()).await;
        expect_that!(again.is_err(), eq(true));

        app.preference.send_replace(Preference::Automatic);
        app.session(Way::Direct).await?;
        Ok(())
    }

    /// A computer whose mouse OS Services cannot move is controlled through the JetKVM, and the
    /// window learns why.
    #[gtest]
    #[tokio::test]
    async fn a_direct_way_without_input_is_not_used() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let direct = StandIn::os_services(any_port(), false).await?;
        let mut app = App::connect(jetkvm.address, Some(direct.address))?;

        // The window keeps the way to ask for another try.
        let (reason, _reconnect) = app
            .next(|event| match event {
                UserEvent::Status(Way::Direct, Status::Stopped { reason, reconnect }) => {
                    Some((reason, reconnect))
                }
                _ => None,
            })
            .await?;
        expect_that!(reason, contains_substring("keyboard and mouse"));
        app.session(Way::JetKvm).await?;
        Ok(())
    }

    /// With one address there is nothing to wait for or to switch: its session is in use from
    /// its start, and its video never pauses.
    #[gtest]
    #[tokio::test]
    async fn the_only_way_is_in_use_from_the_start() -> googletest::Result<()> {
        let mut jetkvm = StandIn::jetkvm().await?;
        let mut app = App::connect(jetkvm.address, None)?;

        let input_ready = app
            .next(|event| match event {
                UserEvent::Session { input_ready, .. } => Some(input_ready),
                _ => None,
            })
            .await?;
        expect_that!(input_ready, eq(false));
        app.next(|event| {
            matches!(
                event,
                UserEvent::SessionEvent(Way::JetKvm, SessionEvent::InputReady)
            )
            .then_some(())
        })
        .await?;
        expect_that!(jetkvm.next().await?, eq(&Seen::Viewer));
        let more = tokio::time::timeout(Duration::from_secs(1), jetkvm.next()).await;
        expect_that!(more.is_err(), eq(true));
        Ok(())
    }
}
