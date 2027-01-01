//! Keeps a session on each way to the target: connects, reconnects after network failures, logs
//! in when the device asks for its password, and stops when another client takes over.
//!
//! The [`Switch`] puts one of the sessions in use; the other is ready to take its place.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use futures_util::future::OptionFuture;
use jetkvm_desktop_client::address::Endpoint;
use jetkvm_desktop_client::audio;
use jetkvm_desktop_client::auth::{self, Login, LoginError, Refusal};
use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::guest;
use jetkvm_desktop_client::numbers;
use jetkvm_desktop_client::pairing::viewer::Occupied;
use jetkvm_desktop_client::pairing::{Name, Password, PublicKey};
use jetkvm_desktop_client::pointer;
use jetkvm_desktop_client::power::{Power, Reading};
use jetkvm_desktop_client::session::{
    Acquaintance, Audio, CallError, Cipher, CloseReason, ConnectError, EncodedFrame, Expected,
    Session, SessionEvent, SessionOptions, VideoCodecs,
};
use jetkvm_desktop_client::state::DeviceState;
use jetkvm_desktop_client::system_state::{self, Broker, Feed};
use jetkvm_desktop_client::video;
use jetkvm_desktop_video::VideoContext;
use tokio::sync::{mpsc, oneshot, watch};
use zeroize::Zeroizing;

use crate::audio::{AudioWorker, DeviceSettings, Sound};
use crate::config::VideoChoices;
use crate::displays::{Displays, Remembered, Requests};
use crate::pairing::{Before, Failure, Keyring, KnownKey, Partner};
use crate::password_file::PasswordFile;
use crate::pipeline::{DecoderAttempt, DecoderEnd, DecoderOutput, DecoderWorker, VIDEO_QUEUE};
use crate::route::{Goal, Route, Whom};
use crate::tv::{Outlet, SessionTap};
use crate::ways::{News, Preference, Standby, Switch, Way};
use crate::{Hardware, UserEvent, WindowGone, WindowProxy};

pub const FIRST_RETRY: Duration = Duration::from_millis(500);
const LAST_RETRY: Duration = Duration::from_secs(10);

/// How long a way that has stopped waits before it tries again by itself.
const ASKS_AGAIN: Duration = if cfg!(test) { FIRST_RETRY } else { LAST_RETRY };

/// How long OS Services may say that it takes no input before the JetKVM takes over.
///
/// It says so for a moment when a monitor changes, while it does not know where that is, or when
/// somebody at the computer answers at once what Windows asks.
const INPUT_LOSS_LIMIT: Duration = Duration::from_secs(2);

/// How long a session must have been of use before its end resets the reconnect backoff.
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
    /// Connecting, or waiting to do so again after `failure`.
    Connecting { failure: Option<Setback> },
    /// Connected, after `failure` until a picture shows that this time it works.
    Connected { failure: Option<Setback> },
    /// Waits for the user before it goes on.
    Asking(Pending),
    /// Not reconnecting until the user asks for it.
    Stopped { why: Why, reconnect: Answer<()> },
    /// Waiting for the device's password as the answer to `password`; `reason` says why the
    /// last login did not do.
    ///
    /// Without `password`, the device refuses logins for now, and the connection asks again
    /// once it accepts them.
    PasswordRequired {
        reason: Option<String>,
        password: Answer<Zeroizing<String>>,
    },
}

/// Why an attempt to connect failed, after which the connection tries again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setback {
    pub reason: String,
    /// Whether nothing answered at the address, or that leads nowhere.
    pub is_unanswered: bool,
}

impl From<String> for Setback {
    fn from(reason: String) -> Self {
        Self {
            reason,
            is_unanswered: false,
        }
    }
}

/// What a connection asks the user, until they answer or the connection ends it with its next status.
#[derive(Debug)]
pub struct Pending {
    pub request: Request,
    pub answer: Answer<Decision>,
}

/// What there is to ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// For the code of a computer that this viewer does not know, or that has `forgotten` it.
    Code { partner: Partner, forgotten: bool },
    /// Whether to pair with what answers, which does not have the `known` key.
    AnotherKey { known: KnownKey, partner: Partner },
    /// Whether to take the one place at the computer from the viewer named `by`.
    Place { by: Name },
    /// For the password of the computer, after one that `was_wrong` or none.
    Password { was_wrong: bool },
    /// Whether to wait `until` the computer looks at another password, as there were too many wrong ones.
    Wait { until: Instant },
}

/// What the user answered to a [`Request`].
#[derive(Debug, Clone)]
pub enum Decision {
    /// A code paired the computer with this key.
    Paired(PublicKey),
    /// The one in the question has to leave, and nobody else.
    TakeOver,
    /// The computer asks for this one.
    Password(Password),
    Cancelled,
}

/// Why a connection stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// For this reason.
    Failed(String),
    /// The viewer and the computer do not know each other.
    NotPaired,
    /// What answers does not have the key that the viewer knows.
    AnotherKey,
    /// The viewer named `by` had the place at the computer.
    Occupied { by: Name },
    /// The computer asks for its password, and one that this viewer had `was_wrong`.
    Password { was_wrong: bool },
    /// Another client took the place of this one, whose name only a computer tells.
    TakenOver { by: Option<Name> },
}

/// The user's answer to what a [`Status`] asks, which the window takes once.
///
/// Each prompt has its own, so an answer can never reach a later prompt.
pub type Answer<T> = Option<oneshot::Sender<T>>;

/// What follows a connection attempt, once the user has decided what there was to decide.
enum Next {
    /// Connect again after the backoff.
    Retry(Setback),
    /// Connect again only when the user wants it.
    Stop(Why),
    /// Stay stopped until the user asks for it, keeping any reason already shown.
    StayStopped(Why),
    /// Connect again at once, as this side closed the session.
    Again,
    /// Connect again at once, as the user has answered, and may have agreed to replace this one.
    Answered(Option<Occupied>),
}

/// What an attempt found out that the user has to decide on.
#[derive(Debug, Clone)]
enum Finding {
    NotPaired {
        forgotten: bool,
    },
    AnotherKey(KnownKey),
    /// This one has the place at the computer.
    Occupied(Occupied),
    /// The computer asks for its password, and one that this viewer had `was_wrong`.
    Password {
        was_wrong: bool,
    },
    /// The computer looks at no password before this `wait` is over.
    TooEarly {
        wait: Duration,
    },
}

impl Finding {
    /// Returns what stopped the connection when the user leaves it at that.
    fn why(&self) -> Why {
        match self {
            Self::NotPaired { .. } => Why::NotPaired,
            Self::AnotherKey(_) => Why::AnotherKey,
            Self::Occupied(by) => Why::Occupied {
                by: by.name().clone(),
            },
            Self::Password { was_wrong } => Why::Password {
                was_wrong: *was_wrong,
            },
            Self::TooEarly { .. } => Why::Password { was_wrong: false },
        }
    }
}

/// What made a connection begin its next attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// The viewer opened.
    Start,
    /// The user asked for this connection.
    User,
    /// It goes on by itself.
    Itself,
}

/// What the connections are to do.
pub struct Options {
    pub route: Route,
    /// Which of the two the user wants, until they leave the computer, which drops the sender.
    pub preference: watch::Receiver<Preference>,
    /// The video settings requested on either way.
    pub video: watch::Receiver<VideoChoices>,
    /// The weakest encryption that a session takes.
    pub cipher: Cipher,
    /// How long a computer may say nothing before it counts as gone.
    pub silence_limit: Duration,
    /// Where the JetKVM's own state comes from.
    pub broker: Broker,
    /// Whether the user muted the target's audio, or `None` not to ask for any.
    pub audio: Option<Arc<AtomicBool>>,
    pub microphone: bool,
    /// What streaming to TVs needs of the sessions.
    pub tv: crate::tv::Link,
}

/// Runs the connections on the current tokio runtime until the user leaves the computer.
///
/// By its end, the target has let go of every key and button, and nothing decodes any more.
pub async fn run(options: Options, video_context: VideoContext, window: WindowProxy) {
    let Options {
        route,
        preference,
        video,
        cipher,
        silence_limit,
        broker,
        audio,
        microphone,
        tv,
    } = options;
    // One decoder thread serves every attempt on a way, so a decoder stuck in a driver call never
    // keeps the connection from reconnecting.
    let decoder = |way| {
        DecoderWorker::spawn(video_context.clone(), window.clone())
            .map(|(worker, end)| (Arc::new(worker), end))
            .inspect_err(|err| {
                tracing::error!(?way, %err, "failed to start the decoder thread");
                let status = Status::Stopped {
                    why: Why::Failed(format!("the decoder thread did not start: {err}")),
                    reconnect: None,
                };
                window.tell(UserEvent::Status(way, status));
            })
            .ok()
    };
    let Some((jetkvm, jetkvm_end)) = decoder(Way::JetKvm) else {
        return;
    };
    let Route {
        main,
        password_file,
        direct,
        keyring,
        ..
    } = route;
    let direct = direct.and_then(|direct| Some((direct, decoder(Way::Direct)?)));
    let (direct, direct_end) = direct
        .map(|(goal, (worker, end))| ((goal, worker), end))
        .unzip();
    let player = audio.and_then(|muted| {
        AudioWorker::spawn(muted, window.clone())
            .inspect_err(|err| tracing::error!(%err, "failed to start the audio thread"))
            .ok()
    });
    let in_use = watch::Sender::new(None);
    let (reports, news) = mpsc::unbounded_channel();
    let shared = Shared {
        cipher,
        silence_limit,
        window: window.clone(),
        device_state_waiting: Arc::default(),
        broker,
        audio: player.is_some(),
        microphone,
        outlet: tv.outlet,
        reports,
        in_use: in_use.subscribe(),
        video,
        keyring,
    };
    let link = |way, goal, password_file, decoder| Link {
        way,
        goal,
        displays: HashMap::new(),
        cause: Cause::Start,
        only_if_free: false,
        decoder,
        preference: preference.clone(),
        needs_h264: tv.needs_h264.clone(),
        failure: None,
        stopped: None,
        password_file,
        password: None,
        shared: &shared,
    };
    let switch =
        Switch::new(player, window.clone(), in_use).run(news, preference.clone(), direct.is_some());
    let jetkvm = link(Way::JetKvm, main, password_file, jetkvm);
    let direct = direct.map(|(direct, decoder)| link(Way::Direct, direct, None, decoder));
    let direct = OptionFuture::from(direct.map(Link::run));
    // Each ends as the user leaves, and none of them before.
    tokio::join!(jetkvm.run(), direct, switch);
    tokio::join!(
        jetkvm_end.wait(),
        OptionFuture::from(direct_end.map(DecoderEnd::wait))
    );
}

/// What the connections of both ways share.
struct Shared {
    cipher: Cipher,
    silence_limit: Duration,
    window: WindowProxy,
    /// Whether a [`UserEvent::DeviceState`] waits for the window, of which every session
    /// together queues one at most.
    device_state_waiting: Arc<AtomicBool>,
    broker: Broker,
    audio: bool,
    microphone: bool,
    outlet: Arc<Outlet>,
    /// Where the [`Switch`] hears of the sessions.
    reports: mpsc::UnboundedSender<News>,
    /// The way in use, as the [`Switch`] says.
    in_use: watch::Receiver<Option<Way>>,
    /// The video settings requested on either way.
    video: watch::Receiver<VideoChoices>,
    keyring: Keyring,
}

impl Shared {
    /// Tells the [`Switch`] of a session.
    fn report(&self, news: News) {
        if self.reports.send(news).is_err() {
            tracing::debug!("the switch ended before the session");
        }
    }
}

/// The connection on one way.
struct Link<'a> {
    way: Way,
    /// Where it goes and whom it is for, also when an attempt found that out.
    goal: Goal,
    displays: HashMap<PublicKey, Remembered>,
    cause: Cause,
    /// Whether the next attempt asks a computer only for a free place, even across retries.
    only_if_free: bool,
    decoder: Arc<DecoderWorker>,
    preference: watch::Receiver<Preference>,
    needs_h264: watch::Receiver<bool>,
    /// Why the last attempt failed, which the window shows until there is something better.
    failure: Option<Setback>,
    /// Why it stopped and the button to go on, both of which the window shows while this way tries again by itself.
    stopped: Option<(Why, oneshot::Receiver<()>)>,
    /// The file with the device's password, until the device refuses that.
    password_file: Option<PasswordFile>,
    /// The password that the user entered for the computer of the `goal`, for as long as they go on using that.
    password: Option<Password>,
    shared: &'a Shared,
}

impl Link<'_> {
    /// Keeps a session on this way until the user leaves the computer.
    ///
    /// The login lives only here, in memory, and is used again for every reconnect until the
    /// device refuses it.
    async fn run(mut self) {
        let way = self.way;
        if let Whom::Unclear(reason) = &self.goal.whom {
            self.shared.report(News::Ended(way));
            // Another try would find the same, so there is nothing to ask for.
            let stopped = Status::Stopped {
                why: Why::Failed(reason.clone()),
                reconnect: None,
            };
            if self.show(stopped).is_ok() {
                Self::left(self.preference).await;
            }
            return;
        }
        let mut retry = FIRST_RETRY;
        let mut login: Option<Login> = None;
        // Whom the next attempt replaces, as the user agreed to.
        let mut consent = None;
        loop {
            let wanted = |preference: &Preference| way.is_wanted(*preference);
            // Where this has to wait, it goes on because the user asks for this way, and for no more.
            if !wanted(&self.preference.borrow()) {
                self.turned_down();
                consent = None;
            }
            if self.has_left()
                || self.preference.wait_for(wanted).await.is_err()
                || (self.stopped.is_none() && self.show_connecting().is_err())
            {
                return;
            }
            let Ended { stable, next } = self.attempt(&mut login, consent.take()).await;
            self.failure = None;
            let cause = std::mem::replace(&mut self.cause, Cause::Itself);
            let next = match next {
                Ok(next) => next,
                Err(finding) if self.is_to_ask(cause, &finding) => {
                    self.shared.report(News::Asking(way));
                    match self.ask(finding).await {
                        Ok(next) => next,
                        Err(WindowGone) => return,
                    }
                }
                Err(Finding::TooEarly { wait }) => {
                    retry = wait;
                    let seconds = wait.as_secs();
                    let reason =
                        format!("too many wrong passwords. The viewer tries again in {seconds} s");
                    Next::Retry(reason.into())
                }
                Err(finding) => Next::Stop(finding.why()),
            };
            self.shared.report(match next {
                Next::Answered(_) => News::Answered(way),
                Next::Retry(_) | Next::Stop(_) | Next::StayStopped(_) | Next::Again => {
                    News::Ended(way)
                }
            });
            match next {
                Next::Again => {
                    self.cause = cause;
                    self.consume_press();
                }
                Next::Answered(given) => {
                    self.cause = Cause::User;
                    self.only_if_free = false;
                    consent = given;
                    retry = FIRST_RETRY;
                }
                Next::Retry(reason) => {
                    self.consume_press();
                    // A session that held long enough starts the backoff over.
                    if stable {
                        retry = FIRST_RETRY;
                    }
                    self.failure = Some(reason);
                    if self.show_connecting().is_err() {
                        return;
                    }
                    // Whatever the user chooses meanwhile takes effect at once.
                    let chosen = tokio::time::timeout(retry, self.preference.changed()).await;
                    if matches!(chosen, Ok(Err(_))) {
                        return;
                    }
                    retry = (retry * 2).min(LAST_RETRY);
                }
                Next::Stop(why) => {
                    if self.stop(why, true).await.is_err() {
                        return;
                    }
                    // Whoever took the device over has logged in, which ended this login.
                    login = None;
                    retry = FIRST_RETRY;
                }
                Next::StayStopped(why) => {
                    if self.stop(why, false).await.is_err() {
                        return;
                    }
                    login = None;
                    retry = FIRST_RETRY;
                }
            }
        }
    }

    /// Notes that the user chose the JetKVM instead, wherever that is seen first.
    ///
    /// They can want this way again before the next attempt, which then begins as if they had just come.
    fn turned_down(&mut self) {
        self.cause = Cause::User;
        self.only_if_free = false;
        self.stopped = None;
        self.password = None;
    }

    /// Takes any stopped button and notes if the user pressed it while an attempt was under way.
    fn consume_press(&mut self) {
        if self
            .stopped
            .take()
            .is_some_and(|(_, mut button)| button.try_recv().is_ok())
        {
            self.cause = Cause::User;
            self.only_if_free = false;
        }
    }

    /// Waits until the user presses the button to go on or wants this way no more, or until it tries again by
    /// itself when `may_come_back` is set.
    ///
    /// Without `may_come_back`, any stopped state already on screen stays untouched.
    /// Fails once the user has left.
    async fn stop(&mut self, why: Why, may_come_back: bool) -> Result<(), WindowGone> {
        let mut kept = None;
        if let Some((before, mut button)) = self.stopped.take() {
            // The user pressed the button while an attempt was under way.
            if button.try_recv().is_ok() {
                self.cause = Cause::User;
                self.only_if_free = false;
                return Ok(());
            }
            // The same stop, or staying stopped after one, whose button is still there.
            if !may_come_back || before == why {
                kept = Some(button);
            }
        }
        let mut button = if let Some(button) = kept {
            button
        } else {
            let (reconnect, button) = oneshot::channel();
            self.show(Status::Stopped {
                why: why.clone(),
                reconnect: Some(reconnect),
            })?;
            button
        };
        let comes_back = may_come_back && self.comes_back_after(&why);
        let way = self.way;
        tokio::select! {
            pressed = &mut button => {
                pressed.map_err(|_| WindowGone)?;
                self.cause = Cause::User;
                self.only_if_free = false;
            }
            // Once the user leaves, this fails, while the window may never hear of the question, nor drop it.
            unwanted = Self::unwanted(way, &mut self.preference) => {
                unwanted?;
                self.turned_down();
            }
            // By itself it asks nothing, and takes nobody's place.
            () = tokio::time::sleep(ASKS_AGAIN), if comes_back => {
                self.cause = Cause::Itself;
                self.only_if_free = true;
                self.stopped = Some((why, button));
            }
        }
        Ok(())
    }

    /// Whether it goes on by itself after it stopped for this reason.
    ///
    /// The direct way does, as it is in use whenever it can be, and it asks the computer only for a free place.
    /// But whoever took a JetKVM over keeps it, as another attempt would end their session.
    fn comes_back_after(&self, why: &Why) -> bool {
        match why {
            Why::TakenOver { .. } => matches!(self.goal.whom, Whom::Computer(_)),
            Why::Occupied { .. } => true,
            Why::Failed(_) | Why::NotPaired | Why::AnotherKey => self.way == Way::Direct,
            // Another attempt would hear the same.
            Why::Password { .. } => false,
        }
    }

    /// Whether the user has left the computer.
    fn has_left(&self) -> bool {
        self.preference.has_changed().is_err()
    }

    /// Waits until the user has left the computer.
    async fn left(mut preference: watch::Receiver<Preference>) {
        while preference.changed().await.is_ok() {}
    }

    /// Waits until the user chooses the JetKVM instead of this `way`, and fails once they have left.
    async fn unwanted(
        way: Way,
        preference: &mut watch::Receiver<Preference>,
    ) -> Result<(), WindowGone> {
        let unwanted = preference.wait_for(|preference| !way.is_wanted(*preference));
        unwanted.await.map(|_| ()).map_err(|_| WindowGone)
    }

    /// Does `step` unless the user leaves the computer first, or wants this way no more.
    ///
    /// It is dropped then, so it must be none that has a session.
    async fn while_wanted<T>(
        way: Way,
        mut preference: watch::Receiver<Preference>,
        step: impl Future<Output = T>,
    ) -> Option<T> {
        tokio::select! {
            done = step => Some(done),
            _ = Self::unwanted(way, &mut preference) => None,
        }
    }

    /// Whether somebody waits for this connection who can decide on `finding`.
    ///
    /// When the viewer opens, a JetKVM leads to a computer that is not paired yet, and shows the picture.
    fn is_to_ask(&self, cause: Cause, finding: &Finding) -> bool {
        match cause {
            Cause::User => true,
            Cause::Start => {
                let is_paired =
                    !matches!(finding, Finding::NotPaired { .. } | Finding::AnotherKey(_));
                self.way == Way::JetKvm || is_paired
            }
            Cause::Itself => false,
        }
    }

    /// Has the user decide on `finding`, and returns what follows from that.
    async fn ask(&mut self, finding: Finding) -> Result<Next, WindowGone> {
        let partner = |before| Partner {
            addresses: self.goal.addresses.clone(),
            before,
        };
        let request = match &finding {
            Finding::NotPaired { forgotten } => Request::Code {
                partner: partner(match self.goal.whom.key() {
                    Some(known) => Before::Same(known.key),
                    None => Before::Nothing,
                }),
                forgotten: *forgotten,
            },
            Finding::AnotherKey(known) => Request::AnotherKey {
                known: known.clone(),
                partner: partner(Before::Replaced(known.key)),
            },
            Finding::Occupied(by) => Request::Place {
                by: by.name().clone(),
            },
            Finding::Password { was_wrong } => Request::Password {
                was_wrong: *was_wrong,
            },
            Finding::TooEarly { wait } => Request::Wait {
                until: Instant::now() + *wait,
            },
        };
        let wait_is_over = async {
            match &finding {
                Finding::TooEarly { wait } => tokio::time::sleep(*wait).await,
                _ => std::future::pending().await,
            }
        };
        let way = self.way;
        let (answer, decision) = oneshot::channel();
        self.show(Status::Asking(Pending {
            request,
            answer: Some(answer),
        }))?;
        let decision = tokio::select! {
            biased;
            // The user chose the JetKVM instead, which counts also when both come at once, or left.
            _ = Self::unwanted(way, &mut self.preference) => {
                self.turned_down();
                Decision::Cancelled
            }
            decision = decision => decision.map_err(|_| WindowGone)?,
            // The password that came too early gets its try.
            () = wait_is_over => return Ok(Next::Answered(None)),
        };
        Ok(match (finding, decision) {
            (Finding::NotPaired { .. } | Finding::AnotherKey(_), Decision::Paired(key)) => {
                self.expect(key);
                Next::Answered(None)
            }
            (Finding::Occupied(by), Decision::TakeOver) => Next::Answered(Some(by)),
            (Finding::Password { .. }, Decision::Password(password)) => {
                self.password = Some(password);
                Next::Answered(None)
            }
            (finding, _) => {
                // Whoever does not wait for this password is asked for another one next time.
                if matches!(finding, Finding::TooEarly { .. }) {
                    self.password = None;
                }
                Next::Stop(finding.why())
            }
        })
    }

    /// Expects the computer with this key from now on.
    fn expect(&mut self, key: PublicKey) {
        // Another computer never gets the password of the one before.
        if self.goal.whom.key().is_some_and(|known| known.key != key) {
            self.password = None;
        }
        self.goal.whom = Whom::Computer(Some(self.shared.keyring.known(key)));
    }

    /// Makes one attempt to connect, until its session ends or there is none.
    ///
    /// The attempt is about one device: that which asks for a password gets it, and the session after
    /// the login.
    /// If it is gone by then, so is the attempt, and the next one finds out anew who answers.
    async fn attempt(&mut self, login: &mut Option<Login>, consent: Option<Occupied>) -> Ended {
        let mut session = self.session(self.goal.clone(), consent, login).await;
        if let Err(Failure::NoSession(ConnectError::PasswordRequired { device })) = &session {
            self.failure = None;
            let logs_in =
                Self::while_wanted(self.way, self.preference.clone(), self.log_in(device));
            match logs_in.await {
                None => {
                    self.turned_down();
                    return Ended::AGAIN;
                }
                Some(Ok(new)) => *login = new,
                Some(Err(err)) => {
                    let next = Next::Retry(error_chain(err.as_ref()).into());
                    return Ended {
                        stable: false,
                        next: Ok(next),
                    };
                }
            }
            // Only a JetKVM asks for a login.
            let goal = Goal {
                addresses: vec![device.clone().into()],
                whom: Whom::JetKvm,
            };
            session = self.session(goal, None, login).await;
        }
        session.unwrap_or_else(|failure| {
            let to = self.goal.addresses.iter().map(ToString::to_string);
            let to: Vec<_> = to.collect();
            tracing::warn!(?to, reason = error_chain(&failure), "connecting failed");
            Ended {
                stable: false,
                next: self.next_after_failure(failure),
            }
        })
    }

    /// Decides from why there is no session whether to try again, to stop or to ask the user.
    fn next_after_failure(&self, failure: Failure) -> Result<Next, Finding> {
        let text = error_chain(&failure);
        let Failure::NoSession(err) = failure else {
            return Ok(Next::Stop(Why::Failed(text)));
        };
        match err {
            // It ends for the same reasons as a session does.
            ConnectError::Ended(reason) => next_after(&reason, None),
            ConnectError::NotPaired => Err(Finding::NotPaired { forgotten: false }),
            ConnectError::AnotherKey => Err(match self.goal.whom.key() {
                Some(known) => Finding::AnotherKey(known.clone()),
                None => Finding::NotPaired { forgotten: false },
            }),
            ConnectError::Occupied(by) => Err(Finding::Occupied(by)),
            ConnectError::ComputerPasswordRequired => Err(Finding::Password { was_wrong: false }),
            ConnectError::WrongComputerPassword => Err(Finding::Password { was_wrong: true }),
            ConnectError::PasswordTooEarly { wait } => Err(Finding::TooEarly { wait }),
            ConnectError::CannotAskIfFree => Ok(Next::StayStopped(Why::Failed(text))),
            // Another try helps only once the user has changed something.
            ConnectError::OtherProtocol { .. }
            | ConnectError::NoVersion
            | ConnectError::NoComputer
            | ConnectError::NoJetKvm
            | ConnectError::NoKey
            | ConnectError::NoAddress => Ok(Next::Stop(Why::Failed(text))),
            err => Ok(Next::Retry(Setback {
                reason: text,
                is_unanswered: matches!(
                    err,
                    ConnectError::Connect(_) | ConnectError::Resolve(_) | ConnectError::NotFound(_)
                ),
            })),
        }
    }

    fn show_connecting(&self) -> Result<(), WindowGone> {
        let failure = self.failure.clone();
        self.show(Status::Connecting { failure })
    }

    /// Shows `status` in the window, or fails when that is gone.
    fn show(&self, status: Status) -> Result<(), WindowGone> {
        let event = UserEvent::Status(self.way, status);
        self.shared.window.send_event(event)
    }

    /// Logs in to `device` with the password from its file, or else asks the user until the device takes
    /// one.
    ///
    /// There is no login when the device turns out to have no password any more.
    ///
    /// # Errors
    ///
    /// Fails as soon as the device does not answer a password, or the window is gone.
    async fn log_in(&mut self, device: &Endpoint) -> eyre::Result<Option<Login>> {
        let mut reason = None;
        if let Some(file) = self.password_file.clone() {
            // The disk may take long, and this thread has the other connection too.
            match tokio::task::spawn_blocking(move || file.read()).await? {
                Ok(password) => {
                    self.show(Status::Connecting { failure: None })?;
                    match try_password(device, Zeroizing::new(password)).await {
                        // A device locks its logins after a few wrong ones, so the file has no other try.
                        Err(LoginError::Refused(refusal)) => {
                            self.password_file = None;
                            self.wait_out(&refusal).await?;
                            reason = Some(format!("the password file did not work: {refusal}."));
                        }
                        outcome => return Ok(outcome?),
                    }
                }
                Err(err) => reason = Some(format!("{}.", error_chain(err.as_ref()))),
            }
        }
        loop {
            let (password, answer) = oneshot::channel();
            self.show(Status::PasswordRequired {
                reason,
                password: Some(password),
            })?;
            let password = answer.await?;
            self.show(Status::Connecting { failure: None })?;
            match try_password(device, password).await {
                Err(LoginError::Refused(refusal)) => {
                    self.wait_out(&refusal).await?;
                    reason = match refusal {
                        Refusal::WrongPassword => Some(refusal.to_string()),
                        Refusal::LockedOut { retry_after: None } => {
                            Some(format!("{refusal}. Try again later."))
                        }
                        // The wait is over, and with it what was wrong.
                        Refusal::LockedOut {
                            retry_after: Some(_),
                        } => None,
                    };
                }
                outcome => return Ok(outcome?),
            }
        }
    }

    /// Waits as long as the device refuses every login, and shows how long that still is.
    async fn wait_out(&self, refusal: &Refusal) -> eyre::Result<()> {
        if let Refusal::LockedOut {
            retry_after: Some(after),
        } = refusal
        {
            for left in (1..=after.as_secs()).rev() {
                self.show(Status::PasswordRequired {
                    reason: Some(format!("{refusal}. Try again in {left} s.")),
                    password: None,
                })?;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        Ok(())
    }

    /// The first attempt starts the read as soon as the computer is known.
    fn display(&mut self, key: PublicKey) -> &Remembered {
        self.displays
            .entry(key)
            .or_insert_with(|| Remembered::load(self.shared.keyring.clone(), key))
    }

    /// Runs one session, from connecting until it ends, and drops a `login` that is refused.
    async fn session(
        &mut self,
        goal: Goal,
        consent: Option<Occupied>,
        login: &mut Option<Login>,
    ) -> Result<Ended, Failure> {
        let destination = goal.destination().map_err(Failure::Files)?;
        let (video_sender, video) = std::sync::mpsc::sync_channel(VIDEO_QUEUE);
        let (sound, packets) = self.shared.audio.then(crate::audio::packets).unzip();
        let audio = match (sound, self.shared.microphone) {
            (Some(sender), true) => Some(Audio::Both(sender)),
            (Some(sender), false) => Some(Audio::Sound(sender)),
            (None, true) => Some(Audio::Microphone),
            (None, false) => None,
        };
        let only_h264 = *self.needs_h264.borrow_and_update();
        let tap = Arc::new(SessionTap::new(Arc::clone(&self.shared.outlet)));
        let mut options = SessionOptions {
            destination,
            acquaintance: Acquaintance {
                take_over: consent,
                if_free: self.only_if_free,
                password: self.password.take(),
                ..Acquaintance::default()
            },
            codecs: VideoCodecs {
                h265: !only_h264,
                h264: true,
            },
            video_from_computer: Some(self.shared.silence_limit),
            cipher: self.shared.cipher,
            login: login.clone(),
            statistics: true,
            tap: Some(Arc::<SessionTap>::clone(&tap)),
        };
        if let Expected::Computer(Some(key)) = options.destination.expected {
            self.display(key);
        }
        let keyring = &self.shared.keyring;
        let connects = keyring.connect(&mut options, video_sender, audio);
        let connects = Self::while_wanted(self.way, self.preference.clone(), connects);
        let Some(connected) = connects.await else {
            self.turned_down();
            return Ok(Ended::AGAIN);
        };
        // It is gone from there if it did not work.
        self.password = options.acquaintance.password.take();
        if let Expected::Computer(Some(key)) = options.destination.expected {
            self.expect(key);
        }
        let (session, events) = connected.inspect_err(|failure| {
            if let Failure::NoSession(ConnectError::PasswordRequired { .. }) = failure {
                *login = None;
            }
        })?;
        // The user has what they started, and a session that ends later asks nobody.
        self.cause = Cause::Itself;
        if session.kind() == Kind::JetKvm {
            self.goal.whom = Whom::JetKvm;
        }
        // At these, somebody else answered before this computer proved its key.
        // Their answers would say nothing about it when it is gone for a while.
        let addresses = &mut self.goal.addresses;
        addresses.retain(|address| !session.passed_over().contains(address));
        let (audio_settings, sound) = packets
            .map(|packets| {
                let (sender, settings) = oneshot::channel();
                (
                    sender,
                    Sound {
                        packets,
                        settings,
                        shared: Arc::default(),
                    },
                )
            })
            .unzip();
        let output = Arc::new(DecoderOutput::default());
        let media = Media {
            video,
            output: Arc::clone(&output),
            sound,
            tap,
            displays: session
                .computer()
                .map(|key| self.display(key).session())
                .unwrap_or_default(),
        };
        let ended = self
            .follow(&session, events, media, audio_settings, only_h264)
            .await;
        self.decoder.end(&output);
        // What comes next here takes over from it, but another computer begins once nothing is left.
        if self.has_left() {
            session.closed().await;
        }
        if self.way == Way::JetKvm {
            self.shared.window.tell(UserEvent::Hardware(None));
        }
        Ok(ended)
    }

    /// Makes the session ready for the [`Switch`], with its `media`.
    ///
    /// The video of OS Services is decoded from now on, to show that it can be before it is in use.
    fn stand_by(&self, session: &Session, media: Media) -> Standby {
        let Media {
            video,
            output,
            sound,
            tap,
            displays,
        } = media;
        let video = DecoderAttempt {
            video,
            session: session.clone(),
            output: Arc::clone(&output),
            started: Instant::now(),
        };
        let video = match self.way {
            Way::Direct => {
                self.decoder.attach(video);
                None
            }
            Way::JetKvm => Some((Arc::clone(&self.decoder), video)),
        };
        Standby {
            session: session.clone(),
            output,
            video,
            sound,
            tap,
            displays,
            input_ready: false,
        }
    }

    /// Follows the session until it ends, and offers it to the [`Switch`] as soon as it is of
    /// use: a JetKVM's once it is connected, and that of OS Services once its picture is decoded and it
    /// takes input.
    async fn follow(
        &mut self,
        session: &Session,
        mut events: mpsc::UnboundedReceiver<SessionEvent>,
        media: Media,
        mut unread_audio_settings: Option<oneshot::Sender<DeviceSettings>>,
        only_h264: bool,
    ) -> Ended {
        let shared = self.shared;
        let way = self.way;
        let displays = media.displays.requests();
        let mut media = Some(media);
        let mut useful_since: Option<Instant> = None;
        let mut given_up = None;
        let mut closing = false;
        // These run beside the events, so that what comes of them reaches the window before the
        // session's end.
        let mut news = Some(Box::pin(announce_news(shared, session, displays)));
        let mut audio_settings = None;
        let mut jetkvm = None;
        let mut waiting = None;
        let mut works = None;
        let mut is_of_no_use = None;
        let reason = loop {
            let event = tokio::select! {
                biased;
                event = events.recv() => event,
                () = finished(&mut news) => continue,
                () = finished(&mut audio_settings) => continue,
                () = finished(&mut jetkvm) => continue,
                standby = finished(&mut works) => {
                    useful_since = Some(Instant::now());
                    shared.report(News::Ready(way, Box::new(standby)));
                    // Before, it only stands by, and may do so for as long as it is of no use.
                    is_of_no_use = Some(Box::pin(lasting(session.device_state(), uselessness)));
                    continue;
                }
                // The next session stands by until this is over.
                Some(reason) = finished(&mut is_of_no_use) => {
                    given_up = Some(Next::Retry(reason.into()));
                    session.close();
                    continue;
                }
                // A session has the codecs it began with, so the TV needs a new one.
                Ok(()) = needs_h264(&mut self.needs_h264), if !only_h264 && !closing => {
                    tracing::info!("connecting anew for H.264, which the TV needs");
                    closing = true;
                    session.close();
                    continue;
                }
                // This also tells that the user has left.
                _ = Self::unwanted(way, &mut self.preference), if !closing => {
                    self.turned_down();
                    closing = true;
                    session.close();
                    continue;
                }
            };
            match event {
                Some(SessionEvent::Connected) => {
                    self.stopped = None;
                    self.only_if_free = false;
                    let failure = self.failure.clone();
                    shared
                        .window
                        .tell(UserEvent::Status(way, Status::Connected { failure }));
                    if let Some(media) = media.take() {
                        let standby = self.stand_by(session, media);
                        match way {
                            Way::JetKvm => {
                                useful_since = Some(Instant::now());
                                shared.report(News::Ready(way, Box::new(standby)));
                            }
                            Way::Direct => waiting = Some(standby),
                        }
                    }
                }
                Some(SessionEvent::InputReady) => {
                    if let Some(settings) = unread_audio_settings.take() {
                        audio_settings = Some(Box::pin(read_audio_settings(session, settings)));
                    }
                    match way {
                        Way::JetKvm => {
                            shared.report(News::InputReady(way));
                            if session.kind() == Kind::JetKvm {
                                let served = serve_jetkvm(shared, session);
                                jetkvm.get_or_insert_with(|| Box::pin(served));
                            }
                        }
                        Way::Direct => {
                            if let Some(mut standby) = waiting.take() {
                                standby.input_ready = true;
                                works = Some(Box::pin(self::works(standby, &shared.window)));
                            }
                        }
                    }
                }
                Some(SessionEvent::Closed(reason)) => break reason,
                None => break CloseReason::Closed,
            }
        };
        let stable = useful_since.is_some_and(|since| since.elapsed() >= stable_session(way));
        let next = next_after(&reason, given_up);
        Ended { stable, next }
    }
}

/// Waits until a TV needs H.264.
async fn needs_h264(needed: &mut watch::Receiver<bool>) -> Result<(), watch::error::RecvError> {
    needed.wait_for(|needed| *needed).await.map(|_| ())
}

/// Logs in to `device` with a `password`, unless that was removed there and no login is needed any more.
async fn try_password(
    device: &Endpoint,
    password: Zeroizing<String>,
) -> Result<Option<Login>, LoginError> {
    match auth::login(device, &password).await {
        Err(LoginError::NoPassword) => Ok(None),
        outcome => outcome.map(Some),
    }
}

/// Where the media of a session comes out.
struct Media {
    video: Receiver<EncodedFrame>,
    /// Where its pictures go.
    output: Arc<DecoderOutput>,
    sound: Option<Sound>,
    tap: Arc<SessionTap>,
    /// Which display it shows.
    displays: Displays,
}

/// Decides from how a session ended what follows, or finds what the user has to decide on.
///
/// Why the other side closed it counts before why this side had just `given_up`: a client that took the
/// device over keeps it.
fn next_after(reason: &CloseReason, given_up: Option<Next>) -> Result<Next, Finding> {
    let text = reason.to_string();
    Ok(match reason {
        // Only the next attempt hears why the device ended a login, by which it logs in again or stops.
        CloseReason::Disconnected(_)
        | CloseReason::Failed(_)
        | CloseReason::SessionExpired
        | CloseReason::NoCode => Next::Retry(text.into()),
        CloseReason::TakenOver { by } => Next::Stop(Why::TakenOver { by: by.clone() }),
        CloseReason::NotKnown => return Err(Finding::NotPaired { forgotten: true }),
        CloseReason::Closed => given_up.unwrap_or(Next::Again),
    })
}

/// How an attempt to connect ended.
struct Ended {
    /// Whether its session was of use long enough to reset the backoff.
    stable: bool,
    /// What follows, or else what the user has to decide on.
    next: Result<Next, Finding>,
}

impl Ended {
    /// The user changed their mind before there was a session.
    const AGAIN: Self = Self {
        stable: false,
        next: Ok(Next::Again),
    };
}

/// Follows changes in the session and requests from the viewer.
async fn announce_news(shared: &Shared, session: &Session, displays: Requests) {
    tokio::join!(
        announce_device_state(shared, session),
        announce_statistics(&shared.window, session),
        draw_pointer(shared, session),
        announce_pointer(&shared.window, session),
        ask_for_numbers(session),
        set_direct_video(shared, session),
        displays.follow(session)
    );
}

/// Sends the viewer's direct video limits when the control channel opens and whenever they change.
async fn set_direct_video(shared: &Shared, session: &Session) {
    if session.kind() != Kind::Computer {
        return;
    }
    let mut wanted = shared.video.clone();
    loop {
        let video = wanted.borrow_and_update().direct();
        let different = |next: &VideoChoices| next.direct() != video;
        let changed = tokio::select! {
            changed = async { wanted.wait_for(different).await.is_ok() } => changed,
            result = video::set(session, video) => match result {
                Ok(false) => {
                    tracing::debug!("the computer does not take direct video limits");
                    return;
                }
                Err(CallError::SessionClosed) => return,
                Ok(true) => wanted.wait_for(different).await.is_ok(),
                Err(CallError::Rpc(err)) => {
                    tracing::warn!(%err, "the computer refused direct video limits");
                    wanted.wait_for(different).await.is_ok()
                }
                Err(err) => {
                    tracing::warn!(%err, "the computer did not take direct video limits");
                    tokio::time::sleep(FIRST_RETRY).await;
                    continue;
                }
            }
        };
        if !changed {
            return;
        }
    }
}

/// The window reads the load as it measures the session.
async fn ask_for_numbers(session: &Session) {
    match numbers::follow(session).await {
        Ok(()) | Err(CallError::SessionClosed) => {}
        Err(err) => tracing::warn!(%err, "could not read the computer's load"),
    }
}

/// Asks for the pointer in the picture while a TV plays the same video, or it is recorded.
/// Each picture says whether the capture did so.
async fn draw_pointer(shared: &Shared, session: &Session) {
    if session.kind() != Kind::Computer {
        return;
    }
    let mut state = session.device_state();
    if state.wait_for(|state| state.video.ready).await.is_err() {
        return;
    }
    let mut watched = shared.outlet.watched.subscribe();
    let mut recorded = shared.outlet.recorded.subscribe();
    loop {
        // Neither has a pointer of its own.
        let is_needed = *watched.borrow() || *recorded.borrow();
        match pointer::draw(session, !is_needed).await {
            Ok(true) => {}
            Ok(false) => return tracing::debug!("the computer's pointer stays in the picture"),
            Err(CallError::SessionClosed) => return,
            Err(err) => {
                tracing::warn!(%err, is_needed, "the computer did not say that its pointer changed");
                tokio::time::sleep(FIRST_RETRY).await;
                continue;
            }
        }
        // Other news of either changes nothing.
        while is_needed == (*watched.borrow_and_update() || *recorded.borrow_and_update()) {
            let changed = tokio::select! {
                changed = watched.changed() => changed,
                changed = recorded.changed() => changed,
            };
            if changed.is_err() {
                return;
            }
        }
    }
}

/// Wakes the window for each new look of the target's pointer.
async fn announce_pointer(window: &WindowProxy, session: &Session) {
    let mut pointer = session.pointer();
    while pointer.changed().await.is_ok() {
        if window.send_event(UserEvent::Pointer).is_err() {
            return;
        }
    }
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
async fn announce_statistics(window: &WindowProxy, session: &Session) {
    let mut statistics = session.statistics();
    while statistics.changed().await.is_ok() {
        if window.send_event(UserEvent::Statistics).is_err() {
            return;
        }
    }
}

/// Does what only a JetKVM needs, from when its session takes input until it ends: hands it to the
/// window, reads its settings, follows its own state, and rests its video beside the direct way.
async fn serve_jetkvm(shared: &Shared, session: &Session) {
    let device = watch::Sender::new(Feed::Waiting);
    shared.window.tell(UserEvent::Hardware(Some(Hardware {
        session: session.clone(),
        state: session.device_state(),
        device: device.subscribe(),
    })));
    tokio::join!(
        read_power(session, &shared.window),
        set_jetkvm_video(session, shared.video.clone()),
        system_state::follow(session, shared.broker.clone(), &device),
        rest_beside_direct(session, shared.in_use.clone())
    );
}

async fn set_jetkvm_video(session: &Session, mut wanted: watch::Receiver<VideoChoices>) {
    let mut initial = Some(guest::read_video_rate(session).await.inspect_err(|err| {
        tracing::debug!(reason = %error_chain(err), "reading the rate of the computer's video failed");
    }));
    loop {
        let video = wanted.borrow_and_update().jetkvm();
        let first = initial.take();
        let current = async {
            match first {
                Some(rate) => rate,
                None => guest::read_video_rate(session).await,
            }
        };
        match guest::set_video_rate(session, video, current).await {
            Ok(true) => {}
            Ok(false) => tracing::warn!("the JetKVM's video rate setting could not be inherited"),
            Err(CallError::SessionClosed) => return,
            Err(err) => {
                tracing::warn!(reason = %error_chain(&err), "setting the JetKVM's video rates failed");
            }
        }
        if wanted
            .wait_for(|next| next.jetkvm() != video)
            .await
            .is_err()
        {
            return;
        }
    }
}

/// Returns `standby` once a picture of what OS Services shows has been decoded and it takes input.
///
/// Meanwhile, the `window` learns why it is of no use.
async fn works(standby: Standby, window: &WindowProxy) -> Standby {
    let output = &standby.output;
    let mut states = standby.session.device_state();
    let mut told = None;
    loop {
        let handed_out = output.slot.peek(|picture| picture.handed_out);
        let (works, failure) = {
            let state = states.borrow_and_update();
            // One from before the last time without a picture may be of another screen.
            // The first of the new screen can overtake the state, and then does not count either.
            // More follow, as OS Services keeps sending a still picture.
            let is_current = |at| state.video_since.is_none_or(|since| at >= since);
            let refusal = input_refusal(&state);
            let works =
                handed_out.is_some_and(is_current) && state.video.ready && refusal.is_none();
            let failure = state.video.error.clone();
            (works, failure.or(refusal))
        };
        if works {
            return standby;
        }
        if failure.is_some() && failure != told {
            told.clone_from(&failure);
            let failure = failure.map(Setback::from);
            window.tell(UserEvent::Status(
                Way::Direct,
                Status::Connected { failure },
            ));
        }
        tokio::select! {
            _ = states.changed() => {}
            () = output.arrived.notified() => {}
        }
    }
}

/// Waits until a session's `states` have had a `refusal` for [`INPUT_LOSS_LIMIT`], and returns the
/// latest, or `None` when the session ends before.
async fn lasting(
    mut states: watch::Receiver<DeviceState>,
    refusal: impl Fn(&DeviceState) -> Option<String>,
) -> Option<String> {
    while states
        .wait_for(|state| refusal(state).is_some())
        .await
        .is_ok()
    {
        let recovers = states.wait_for(|state| refusal(state).is_none());
        let lasts = tokio::time::timeout(INPUT_LOSS_LIMIT, recovers)
            .await
            .is_err();
        if lasts && let Some(reason) = refusal(&states.borrow()) {
            return Some(reason);
        }
    }
    None
}

/// Returns why OS Services does not take both the keyboard and the mouse, which counts only while it
/// shows a picture: the desktop has no place for the mouse on a screen that sleeps.
fn input_refusal(state: &DeviceState) -> Option<String> {
    let video = &state.video;
    if !video.ready {
        return None;
    }
    // It takes none until it says so.
    let input = video.guest_input.unwrap_or_default();
    crate::guest::input_problem(input).map(|problem| problem.reason.into())
}

/// Returns why there is no picture where no key can change that, as while the computer is locked.
///
/// A screen that sleeps takes the keyboard, and wakes with it.
fn darkness(state: &DeviceState) -> Option<String> {
    let video = &state.video;
    if video.ready || video.guest_input?.keyboard {
        return None;
    }
    video.error.clone()
}

/// Returns why the way is of no use to the user while a JetKVM would be.
fn uselessness(state: &DeviceState) -> Option<String> {
    input_refusal(state).or_else(|| darkness(state))
}

/// Stops the JetKVM's video, which nobody sees, once the direct way is in use, and has it go on
/// once that is over.
async fn rest_beside_direct(session: &Session, mut in_use: watch::Receiver<Option<Way>>) {
    let direct = |in_use: &Option<Way>| *in_use == Some(Way::Direct);
    if in_use.wait_for(direct).await.is_err() {
        return;
    }
    // The device takes the calls in order, so its answer to the first need not come before the next.
    tokio::select! {
        // The device cannot do that, so its video goes on.
        Err(CallError::Rpc(err)) = guest::set_video_paused(session, true) => {
            tracing::debug!(%err, "the JetKVM does not pause the video");
            return;
        }
        needed = in_use.wait_for(|in_use| !direct(in_use)) => if needed.is_err() {
            return;
        },
    }
    match guest::set_video_paused(session, false).await {
        Ok(()) => session.request_keyframe(),
        Err(err) => {
            tracing::warn!(reason = %error_chain(&err), "the video does not go on; connecting anew");
            session.close();
        }
    }
}

/// Reads what the device offers to power the target with, then the one reading the
/// window shows until the device pushes another, and sends each to the window.
async fn read_power(session: &Session, window: &WindowProxy) {
    let power = match Power::fetch(session).await {
        Ok(power) => power,
        Err(err) => {
            tracing::warn!(reason = %error_chain(&err), "reading the power controls failed");
            return;
        }
    };
    tracing::debug!(?power, "read the power controls");
    let extension = power.extension;
    window.tell(UserEvent::Power(power));
    let Some(extension) = extension else {
        return;
    };
    match Reading::fetch(session, extension).await {
        Ok(reading) => window.tell(UserEvent::PowerReading(reading)),
        Err(err) => tracing::warn!(reason = %error_chain(&err), "reading the power state failed"),
    }
}

/// Reads the device's audio settings and hands them to the player.
///
/// A device that cannot answer leaves a setting unknown, which never fails the session.
async fn read_audio_settings(session: &Session, settings: oneshot::Sender<DeviceSettings>) {
    let (enabled, target) = tokio::join!(
        audio::playback_enabled(session),
        crate::audio::target(session)
    );
    let enabled = enabled
        .inspect_err(
            |err| tracing::warn!(reason = %error_chain(err), "reading the audio setting failed"),
        )
        .ok();
    tracing::debug!(?enabled, ?target, "read the audio settings");
    if settings.send(DeviceSettings { enabled, target }).is_err() {
        tracing::debug!("the player ended before the audio settings were read");
    }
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

/// Returns what went wrong and why, without the lines of a file that a parser shows below that.
pub fn brief(err: &eyre::Report) -> String {
    let causes = err.chain().map(ToString::to_string);
    let first_lines = causes.map(|text| text.lines().next().unwrap_or_default().to_owned());
    first_lines.collect::<Vec<_>>().join(": ")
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
    use crate::pairing::{ChosenDisplay, Folder, PairOptions, PairedComputer};
    use crate::picker::preview::{Pages, press as key};
    use crate::question::{Connections, Work};
    use crate::recording::tests::{Clip, LARGE, Movie, SMALL};
    use crate::recording::{self, Recorder};
    use crate::side::snapshot::WayState;
    use crate::tasks::Tasks;
    use egui::Key;
    use googletest::prelude::*;
    use jetkvm_desktop_client::address::DeviceAddress;
    use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage};
    use jetkvm_desktop_client::pairing::service::PasswordRegistration;
    use jetkvm_desktop_client::pairing::{Code, KeyPair};
    use jetkvm_desktop_client::power::Offer;
    use jetkvm_desktop_client::session::{Destination, SILENCE_LIMIT};
    use jetkvm_desktop_client::video::{Bitrate, Rates, Resolution};
    use jetkvm_desktop_device::{
        Call, Computer, Device, DeviceOptions, Event, HidInput, VideoFrame, Viewer,
    };
    use serde_json::json;
    use std::io::Write as _;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::LazyLock;
    use std::sync::atomic::AtomicU32;
    use tempfile::TempDir;
    use tokio::net::{TcpListener, TcpSocket};
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
    use tokio::task::JoinSet;

    /// How long a step of a test may take before it counts as failed.
    ///
    /// It only ends what would never end by itself: a busy computer can need many seconds.
    const STEP_LIMIT: Duration = Duration::from_secs(60);
    /// The key that freezes a [`StandIn`].
    const FREEZE: u8 = 0x48;

    /// The key that a test holds, as any but a modifier goes up unless a window says that it is down.
    const SHIFT: u8 = 0xe1;

    /// The key of every computer here, which a viewer still knows after it was started again.
    static KEY: LazyLock<Arc<KeyPair>> = LazyLock::new(|| Arc::new(KeyPair::generate()));

    fn os_services() -> Computer {
        Computer {
            key: Arc::clone(&KEY),
            ..Computer::default()
        }
    }

    /// OS Services that asks for this password.
    fn locked_computer(password: &str) -> googletest::Result<Computer> {
        let password = PasswordRegistration::new(&Password::new(password)?);
        Ok(Computer {
            password: Some(password),
            ..os_services()
        })
    }

    /// What a stand-in for a device saw.
    #[derive(Debug, PartialEq)]
    enum Seen {
        Viewer,
        Key(u8),
        /// It let go of every key.
        Released,
        VideoPaused(bool),
        PowerButton,
        Power(serde_json::Value),
        Left,
    }

    /// A stand-in for a JetKVM, or for OS Services, until it is dropped.
    struct StandIn {
        address: SocketAddr,
        seen: UnboundedReceiver<Seen>,
        /// Ends the task below, which then returns what it listened with.
        stop: oneshot::Sender<()>,
        /// Dropping it ends the stand-in.
        playing: JoinSet<std::io::Result<TcpListener>>,
    }

    impl StandIn {
        /// Starts one at this `place`, a `computer` or a JetKVM, that reports `state` as its video
        /// state.
        fn start(
            place: TcpListener,
            computer: bool,
            state: serde_json::Value,
        ) -> googletest::Result<Self> {
            let options = DeviceOptions {
                computer: computer.then(os_services),
                ..DeviceOptions::default()
            };
            Self::with_options(place, options, state)
        }

        /// Starts OS Services that asks for this password and shows a picture.
        fn locked(place: TcpListener, password: &str) -> googletest::Result<Self> {
            let options = DeviceOptions {
                computer: Some(locked_computer(password)?),
                ..DeviceOptions::default()
            };
            Self::with_options(place, options, report(true, true))
        }

        fn with_options(
            place: TcpListener,
            options: DeviceOptions,
            state: serde_json::Value,
        ) -> googletest::Result<Self> {
            let mut device = Device::listen(place, options)?;
            let address = device.address();
            let (stop, stopped) = oneshot::channel();
            let (sender, seen) = unbounded_channel();
            let mut playing = JoinSet::new();
            playing.spawn(async move {
                let plays = async {
                    let mut viewer = device.accept().await;
                    while let Some(current) = viewer {
                        viewer = play(&mut device, current, &state, &sender).await;
                    }
                };
                tokio::select! {
                    () = plays => {}
                    _ = stopped => {}
                }
                device.stop().await
            });
            Ok(Self {
                address,
                seen,
                stop,
                playing,
            })
        }

        async fn jetkvm() -> googletest::Result<Self> {
            let state = json!({"ready": true, "source": "physical"});
            Self::start(anywhere().await?, false, state)
        }

        /// Starts OS Services that shows a picture if it is `ready`, and moves the mouse if it
        /// has a `mouse`.
        fn os_services(place: TcpListener, ready: bool, mouse: bool) -> googletest::Result<Self> {
            Self::start(place, true, report(ready, mouse))
        }

        async fn next(&mut self) -> googletest::Result<Seen> {
            within(self.seen.recv()).await?.or_fail()
        }

        /// Waits until it sees `what`.
        async fn sees(&mut self, what: &Seen) -> googletest::Result<()> {
            within(async {
                while self.next().await? != *what {}
                Ok(())
            })
            .await?
        }

        /// Ends it as a crash would, and returns its place, where another one can start.
        async fn stop(mut self) -> googletest::Result<TcpListener> {
            self.stop.send(()).ok();
            Ok(within(self.playing.join_next()).await?.or_fail()???)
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
        let mut number = 0;
        while let Some(event) = viewer.next().await {
            let shows = matches!(event, Event::Ready | Event::KeyframeRequest);
            match event {
                Event::Ready => viewer.notify("videoInputState", state),
                Event::Input(HidInput::Key { key: FREEZE, .. }) => viewer.fall_silent(),
                Event::Input(HidInput::Key { key, .. }) => {
                    tell(Seen::Key(key))?;
                    // Else it is pressed again and again.
                    viewer.keys_down(0, &[key]);
                }
                Event::Input(HidInput::Keyboard { modifiers: 0, keys }) if keys.is_empty() => {
                    tell(Seen::Released)?;
                }
                Event::Call(call) => match call.method() {
                    "getActiveExtension" => call.succeed(&json!("atx-power")),
                    "getWakeOnLanDevices" => call.succeed(&json!([])),
                    "setVideoStreamPaused" => {
                        tell(Seen::VideoPaused(call.params()["paused"] == true))?;
                        call.succeed(&json!(null));
                    }
                    "guestPower" => {
                        tell(Seen::Power(call.params().clone()))?;
                        viewer.fail("restarting");
                    }
                    "setATXPowerAction" => {
                        tell(Seen::PowerButton)?;
                        call.succeed(&json!(null));
                    }
                    _ => {}
                },
                Event::Input(_)
                | Event::KeyframeRequest
                | Event::TerminalInput(_)
                | Event::TerminalText(_)
                | Event::FileData(_)
                | Event::Voice(_) => {}
            }
            if shows && state["ready"] == true {
                viewer.send_video(picture(number, &KEYFRAME, false));
                number += 1;
            }
        }
        tell(Seen::Left)?;
        device.accept().await
    }

    /// The app's connections, with the test in the place of the window.
    struct App {
        events: UnboundedReceiver<UserEvent>,
        /// What the events said of the JetKVM so far.
        hardware: Option<Hardware>,
        offers: Vec<Offer>,
        /// Where the pictures of the session in use go.
        output: Arc<DecoderOutput>,
        /// Where they go for a TV.
        outlet: Arc<Outlet>,
        /// Which display that session shows.
        displays: Displays,
        /// Whether that session takes input.
        input_ready: bool,
        /// Whether the JetKVM was in use before the direct way.
        jetkvm_stood_in: bool,
        preference: watch::Sender<Preference>,
        video: watch::Sender<VideoChoices>,
        /// What the TV wishes, until this is dropped.
        needs_h264: watch::Sender<bool>,
        /// Has the decoder thread panic as it hands over its next picture.
        decoder_panics: Arc<AtomicBool>,
        connections: JoinSet<()>,
        /// The viewer's files, which go with it.
        data: TempDir,
    }

    impl App {
        fn connect(jetkvm: SocketAddr, direct: Option<SocketAddr>) -> googletest::Result<Self> {
            Self::connect_to(jetkvm.to_string().parse()?, direct, None)
        }

        fn connect_to(
            address: DeviceAddress,
            direct: Option<SocketAddr>,
            password_file: Option<PasswordFile>,
        ) -> googletest::Result<Self> {
            let data = tempfile::tempdir()?;
            let route = Route {
                password_file,
                ..Self::route(address, direct, &data)
            };
            Ok(Self::follow(route, data))
        }

        /// Connects as the viewer whose own files are in `data`.
        fn with(
            address: impl Into<DeviceAddress>,
            direct: Option<SocketAddr>,
            data: TempDir,
        ) -> Self {
            let route = Self::route(address.into(), direct, &data);
            Self::follow(route, data)
        }

        /// Returns the way of a viewer that knows every computer here.
        fn route(address: DeviceAddress, direct: Option<SocketAddr>, data: &TempDir) -> Route {
            Route {
                name: "office".into(),
                main: Goal {
                    addresses: vec![address],
                    whom: direct.map_or(Whom::Anybody, |_| Whom::JetKvm),
                },
                password_file: None,
                direct: direct.map(|direct| Goal {
                    addresses: vec![Endpoint::from(direct).into()],
                    whom: Whom::Computer(None),
                }),
                keyring: Keyring::for_test(data.path(), vec![KEY.public()]),
            }
        }

        /// Connects by this route, for which `data` has the viewer's own files.
        ///
        /// A stand-in shares this process, so a computer that stands still for a moment silences it too, and
        /// it has as long as any other step.
        fn follow(route: Route, data: TempDir) -> Self {
            Self::set_up(route, data, Outlet::default(), STEP_LIMIT)
        }

        /// Connects as the app does, to see a computer that says nothing given up.
        fn impatient(jetkvm: SocketAddr, direct: Option<SocketAddr>) -> googletest::Result<Self> {
            let data = tempfile::tempdir()?;
            let route = Self::route(Endpoint::from(jetkvm).into(), direct, &data);
            Ok(Self::set_up(route, data, Outlet::default(), SILENCE_LIMIT))
        }

        /// Connects with the media of the sessions handed to this `outlet`, and gives up a computer that says
        /// nothing for the `silence_limit`.
        fn set_up(route: Route, data: TempDir, outlet: Outlet, silence_limit: Duration) -> Self {
            let (sender, events) = unbounded_channel();
            let preference = watch::Sender::default();
            let video = watch::Sender::default();
            let needs_h264 = watch::Sender::new(false);
            let outlet = Arc::new(outlet);
            let options = Options {
                route,
                preference: preference.subscribe(),
                video: video.subscribe(),
                cipher: Cipher::default(),
                silence_limit,
                broker: Broker::Device,
                audio: None,
                microphone: false,
                tv: crate::tv::Link {
                    outlet: Arc::clone(&outlet),
                    needs_h264: needs_h264.subscribe(),
                },
            };
            let decoder_panics = Arc::new(AtomicBool::new(false));
            let window = WindowProxy::new({
                let decoder_panics = Arc::clone(&decoder_panics);
                move |event| {
                    if matches!(event, UserEvent::FrameReady) {
                        assert!(!decoder_panics.swap(false, Ordering::Relaxed), "as asked");
                    }
                    sender.send(event).map_err(|_| WindowGone)
                }
            });
            let mut connections = JoinSet::new();
            connections.spawn(run(options, VideoContext::software(), window));
            Self {
                events,
                hardware: None,
                offers: Vec::new(),
                output: Arc::default(),
                outlet,
                displays: Displays::default(),
                input_ready: false,
                jetkvm_stood_in: false,
                preference,
                video,
                needs_h264,
                decoder_panics,
                connections,
                data,
            }
        }

        /// Leaves the computer as the user does, and waits until nothing acts for it any more.
        ///
        /// Returns what the window was told and has not taken by then.
        async fn leave(self) -> googletest::Result<UnboundedReceiver<UserEvent>> {
            let Self {
                preference,
                mut connections,
                events,
                needs_h264: _needs_h264,
                data: _data,
                ..
            } = self;
            // ast-grep-ignore: no-explicit-drop
            drop(preference);
            within(connections.join_next()).await?.or_fail()??;
            Ok(events)
        }

        /// Waits for an event, and keeps one that says something of the JetKVM.
        async fn event(&mut self) -> googletest::Result<Option<UserEvent>> {
            match self.events.recv().await.or_fail()? {
                UserEvent::Hardware(hardware) => self.hardware = hardware,
                UserEvent::Power(power) => self.offers = power.offers(),
                event => return Ok(Some(event)),
            }
            Ok(None)
        }

        /// Waits for an event that `pick` takes something from.
        async fn next<T>(
            &mut self,
            mut pick: impl FnMut(UserEvent) -> Option<T>,
        ) -> googletest::Result<T> {
            within(async {
                loop {
                    if let Some(picked) = self.event().await?.and_then(&mut pick) {
                        return Ok(picked);
                    }
                }
            })
            .await?
        }

        /// Waits until the window can power the target.
        async fn power(&mut self) -> googletest::Result<()> {
            within(async {
                while self.offers.is_empty() {
                    self.event().await?;
                }
                Ok(())
            })
            .await?
        }

        /// Waits until the direct way has given up and the JetKVM's is in use, whichever comes first,
        /// and returns why and what asks for another try.
        async fn fallback(&mut self) -> googletest::Result<(String, oneshot::Sender<()>)> {
            let (mut gave_up, mut in_use) = (None, None);
            self.next(|event| {
                match event {
                    UserEvent::Status(
                        Way::Direct,
                        Status::Stopped {
                            why: Why::Failed(reason),
                            reconnect,
                        },
                    ) => {
                        gave_up = Some(reason).zip(reconnect);
                    }
                    UserEvent::Session { way, .. } => in_use = Some(way),
                    _ => {}
                }
                (gave_up.is_some() && in_use.is_some()).then_some(())
            })
            .await?;
            verify_that!(in_use, some(eq(Way::JetKvm)))?;
            gave_up.or_fail()
        }

        /// Waits until the viewer has stopped before it gets in again, and returns what asks for another
        /// try.
        async fn stopped(&mut self) -> googletest::Result<oneshot::Sender<()>> {
            let reconnect = self.next(|event| match event {
                UserEvent::Session { .. } => Some(None),
                UserEvent::Status(_, Status::Stopped { reconnect, .. }) => Some(reconnect),
                _ => None,
            });
            reconnect.await?.or_fail()
        }

        /// Waits until a session is put in use, and returns it if that is on `wanted`.
        ///
        /// The JetKVM waits for the direct way only a while, so it may be in use before that.
        async fn session(&mut self, wanted: Way) -> googletest::Result<Session> {
            let mut stood_in = false;
            let (way, session, output, displays, input_ready) = self
                .next(|event| match event {
                    UserEvent::Session {
                        way: Way::JetKvm, ..
                    } if wanted == Way::Direct => {
                        stood_in = true;
                        None
                    }
                    UserEvent::Session {
                        way,
                        session,
                        output,
                        displays,
                        input_ready,
                        ..
                    } => Some((way, session, output, displays, input_ready)),
                    _ => None,
                })
                .await?;
            verify_that!(way, eq(wanted))?;
            self.output = output;
            self.displays = displays;
            self.input_ready = input_ready;
            self.jetkvm_stood_in = stood_in;
            Ok(session)
        }

        /// Waits until the session in use takes input, which it drops before that.
        async fn takes_input(&mut self) -> googletest::Result<()> {
            if !self.input_ready {
                self.next(|event| matches!(event, UserEvent::InputReady).then_some(()))
                    .await?;
                self.input_ready = true;
            }
            Ok(())
        }

        /// Waits until a decoder has handed over the first picture of its session.
        async fn decoded(&mut self) -> googletest::Result<()> {
            self.next(|event| matches!(event, UserEvent::FrameReady).then_some(()))
                .await
        }

        /// Waits for the next picture and returns its tag, which counts the pictures that arrived
        /// before it.
        async fn picture(&self) -> googletest::Result<u64> {
            within(async {
                loop {
                    if let Some(picture) = self.output.slot.take() {
                        return picture.frame.tag().or_fail();
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await?
        }
    }

    async fn within<T>(step: impl Future<Output = T>) -> googletest::Result<T> {
        Ok(tokio::time::timeout(STEP_LIMIT, step).await?)
    }

    /// A place for a stand-in that is there from the start.
    async fn anywhere() -> std::io::Result<TcpListener> {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await
    }

    /// A place that refuses connections until something listens there, and that no other test gets.
    fn vacant_place() -> std::io::Result<TcpSocket> {
        let place = TcpSocket::new_v4()?;
        place.bind((Ipv4Addr::LOCALHOST, 0).into())?;
        Ok(place)
    }

    /// Has the place of a stand-in that is gone refuse connections until something listens there again.
    ///
    /// Nothing is awaited while the port is free, so nobody gets it but by the rarest chance.
    fn refusing(place: TcpListener) -> std::io::Result<TcpSocket> {
        let address = place.local_addr()?;
        // ast-grep-ignore: no-explicit-drop
        drop(place);
        let place = TcpSocket::new_v4()?;
        // Unix keeps the port for connections that have just ended, and Windows would share it.
        place.set_reuseaddr(cfg!(unix))?;
        place.bind(address)?;
        Ok(place)
    }

    /// What OS Services reports while it shows a picture, if it is `ready`, and moves the mouse, if
    /// it has a `mouse`.
    fn report(ready: bool, mouse: bool) -> serde_json::Value {
        let input = json!({"keyboard": true, "mouse": mouse});
        json!({"ready": ready, "source": "guest", "guestInput": input})
    }

    /// What it reports while it has no picture for this `reason`, and takes the keyboard or not.
    fn dark(reason: &str, keyboard: bool) -> serde_json::Value {
        let input = json!({"keyboard": keyboard, "mouse": false});
        json!({"ready": false, "source": "guest", "error": reason, "guestInput": input})
    }

    fn press(session: &Session, key: u8) {
        session.send_hid(ClientMessage::Keypress {
            key: KeyUsage(key),
            pressed: true,
        });
    }

    /// The computer is controlled directly while it can be, with the JetKVM's video paused and its
    /// power controls at hand; the JetKVM takes over as OS Services goes, and gives way as it
    /// comes back.
    #[gtest]
    #[tokio::test]
    async fn the_jetkvm_stands_in_for_the_direct_way() -> googletest::Result<()> {
        let mut jetkvm = StandIn::jetkvm().await?;
        let mut direct = StandIn::os_services(anywhere().await?, true, true)?;
        let mut app = App::connect(jetkvm.address, Some(direct.address))?;

        let session = app.session(Way::Direct).await?;
        press(&session, SHIFT);
        expect_that!(direct.next().await?, eq(&Seen::Viewer));
        expect_that!(direct.next().await?, eq(&Seen::Key(SHIFT)));
        jetkvm.sees(&Seen::VideoPaused(true)).await?;

        // OS Services goes, with a key held.
        let place = direct.stop().await?;
        let session = app.session(Way::JetKvm).await?;
        press(&session, SHIFT);
        let after = [jetkvm.next().await?, jetkvm.next().await?];
        expect_that!(
            after,
            unordered_elements_are![eq(&Seen::VideoPaused(false)), eq(&Seen::Key(SHIFT))]
        );

        // Power goes to the JetKVM.
        app.power().await?;
        let hardware = app.hardware.as_ref().or_fail()?;
        within(app.offers.first().or_fail()?.take(&hardware.session)).await??;
        expect_that!(jetkvm.next().await?, eq(&Seen::PowerButton));

        // OS Services comes back, and is in use only once the JetKVM's session has ended, which
        // lets go of the key.
        let _direct = StandIn::os_services(place, true, true)?;
        app.next(|event| match event {
            UserEvent::SessionEnded => Some(()),
            UserEvent::Session { way, .. } => {
                expect_that!(way, eq(Way::JetKvm), "it took over too early");
                None
            }
            _ => None,
        })
        .await?;
        app.session(Way::Direct).await?;
        expect_that!(jetkvm.next().await?, eq(&Seen::Released));
        expect_that!(jetkvm.next().await?, eq(&Seen::Left));
        expect_that!(jetkvm.next().await?, eq(&Seen::Viewer));
        expect_that!(jetkvm.next().await?, eq(&Seen::VideoPaused(true)));
        Ok(())
    }

    /// A computer that the user leaves lets go of every key, and is left alone from then on, also where a
    /// peer only stands by, a TV shows the picture, and the window still has the session.
    #[gtest]
    #[tokio::test]
    async fn a_computer_is_left_with_all_its_peers() -> googletest::Result<()> {
        for (shows_picture, watched) in [(true, false), (false, false), (false, true)] {
            let mut jetkvm = StandIn::jetkvm().await?;
            let mut direct = StandIn::os_services(anywhere().await?, shows_picture, true)?;
            let mut app = App::connect(jetkvm.address, Some(direct.address))?;
            app.outlet.watched.send_replace(watched);
            // Without a picture, the direct one waits for that, and so does its decoder.
            for peer in [&mut jetkvm, &mut direct] {
                peer.sees(&Seen::Viewer).await?;
            }
            let (used, way) = if shows_picture {
                (&mut direct, Way::Direct)
            } else {
                (&mut jetkvm, Way::JetKvm)
            };
            let session = app.session(way).await?;
            app.takes_input().await?;
            press(&session, SHIFT);
            used.sees(&Seen::Key(SHIFT)).await?;
            if way == Way::Direct && app.jetkvm_stood_in {
                // It was left for the direct way, and then stands by anew.
                jetkvm.sees(&Seen::Left).await?;
                jetkvm.sees(&Seen::Viewer).await?;
            }
            let used = if shows_picture {
                &mut direct
            } else {
                &mut jetkvm
            };

            app.leave().await?;
            // What the user presses now is meant for the next computer.
            press(&session, FREEZE);
            used.sees(&Seen::Released).await?;
            for left in [&mut jetkvm, &mut direct] {
                left.sees(&Seen::Left).await?;
                let again = tokio::time::timeout(Duration::from_millis(700), left.next()).await;
                expect_that!(again.is_err(), eq(true), "{shows_picture} {watched}");
            }
        }
        Ok(())
    }

    /// The user can leave before there is a session, whatever the connection waits for.
    #[gtest]
    #[tokio::test]
    async fn a_computer_is_left_before_it_answers() -> googletest::Result<()> {
        // Somebody accepts and never answers, asks for a password, and does not listen at all.
        let silent = anywhere().await?;
        let app = App::connect(silent.local_addr()?, None)?;
        let _asked = within(silent.accept()).await??;
        let mut told = app.leave().await?;
        while let Ok(event) = told.try_recv() {
            let gave_up = matches!(
                event,
                UserEvent::Status(_, Status::Connecting { failure: Some(_) })
            );
            expect_that!(gave_up, eq(false), "it waited for the answer");
        }

        let (locked, _file) = locked_device("open sesame").await?;
        let mut app = App::connect(locked.address(), None)?;
        let _prompt = app.next(question).await?;
        app.leave().await?;

        let unused = vacant_place()?;
        let mut app = App::connect(unused.local_addr()?, None)?;
        app.next(|event| match event {
            UserEvent::Status(_, Status::Connecting { failure }) => failure,
            _ => None,
        })
        .await?;
        app.leave().await?;
        Ok(())
    }

    /// The user can leave while the connection asks something or has given up, also where the window never
    /// gets to hear of that, as when the system ends the app.
    #[gtest]
    #[tokio::test]
    async fn a_computer_is_left_with_a_question_unheard() -> googletest::Result<()> {
        for asks_again in [false, true] {
            let (device, _) = strict(["laptop", "tablet"], None).await?;
            let mut app = App::connect(device.address(), None)?;
            // Held until the end, as an event is that nobody takes any more.
            let mut unheard = vec![app.next(asked_or_stopped).await?];
            if asks_again {
                let Status::Asking(pending) = &mut unheard[0] else {
                    return fail!("expected a question and got {unheard:?}");
                };
                pending
                    .answer
                    .take()
                    .or_fail()?
                    .send(Decision::Cancelled)
                    .ok();
                unheard.push(app.next(asked_or_stopped).await?);
                expect_that!(unheard[1], matches_pattern!(Status::Stopped { .. }));
            }
            app.leave().await?;
        }
        Ok(())
    }

    fn asked_or_stopped(event: UserEvent) -> Option<Status> {
        match event {
            UserEvent::Status(_, status @ (Status::Asking(_) | Status::Stopped { .. })) => {
                Some(status)
            }
            _ => None,
        }
    }

    /// However often the user goes from one computer to another, nothing of those before is left.
    #[cfg(target_os = "linux")]
    #[gtest]
    #[tokio::test]
    async fn twenty_computers_leave_nothing() -> googletest::Result<()> {
        // The runtime keeps its own threads for the next blocking call.
        let open = || -> std::io::Result<_> {
            let threads = std::fs::read_dir("/proc/self/task")?
                .filter_map(|thread| std::fs::read_to_string(thread.ok()?.path().join("comm")).ok())
                .filter(|name| !name.starts_with("tokio"));
            Ok((
                std::fs::read_dir("/proc/self/fd")?.count(),
                threads.count(),
                tokio::runtime::Handle::current()
                    .metrics()
                    .num_alive_tasks(),
            ))
        };
        let mut jetkvm = StandIn::jetkvm().await?;
        let mut direct = StandIn::os_services(anywhere().await?, false, true)?;
        let before = open()?;
        for _ in 0..20 {
            let mut app = App::connect(jetkvm.address, Some(direct.address))?;
            for peer in [&mut jetkvm, &mut direct] {
                peer.sees(&Seen::Viewer).await?;
            }
            app.next(|event| match event {
                UserEvent::Status(Way::Direct, Status::Connected { .. }) => Some(()),
                _ => None,
            })
            .await?;
            app.leave().await?;
        }
        // The devices end their side a moment later.
        let settled = async {
            while open()? != before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            std::io::Result::Ok(())
        };
        if within(settled).await.is_err() {
            expect_that!(open()?, eq(before));
        }
        Ok(())
    }

    /// The JetKVM also takes over from a computer that freezes, which closes no connection.
    #[gtest]
    #[tokio::test]
    async fn the_jetkvm_stands_in_for_a_frozen_computer() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let direct = StandIn::os_services(anywhere().await?, true, true)?;
        let mut app = App::impatient(jetkvm.address, Some(direct.address))?;

        let session = app.session(Way::Direct).await?;
        press(&session, FREEZE);
        let (mut reason, mut in_use) = (None, None);
        app.next(|event| {
            match event {
                UserEvent::Status(Way::Direct, Status::Connecting { failure }) => {
                    reason = reason.take().or(failure.map(|failure| failure.reason));
                }
                UserEvent::Session { way, .. } => in_use = Some(way),
                _ => {}
            }
            (reason.is_some() && in_use.is_some()).then_some(())
        })
        .await?;
        expect_that!(reason, some(contains_substring("nothing arrives")));
        expect_that!(in_use, some(eq(Way::JetKvm)));
        Ok(())
    }

    /// The JetKVM stays in use while the user wants it, and OS Services is left alone, whether or
    /// not its session was in use.
    #[gtest]
    #[tokio::test]
    async fn the_user_chooses_the_jetkvm() -> googletest::Result<()> {
        for ready in [true, false] {
            let jetkvm = StandIn::jetkvm().await?;
            let mut direct = StandIn::os_services(anywhere().await?, ready, true)?;
            let mut app = App::connect(jetkvm.address, Some(direct.address))?;
            app.session(if ready { Way::Direct } else { Way::JetKvm })
                .await?;

            app.preference.send_replace(Preference::JetKvm);
            if ready {
                app.session(Way::JetKvm).await?;
            }
            expect_that!(direct.next().await?, eq(&Seen::Viewer));
            expect_that!(direct.next().await?, eq(&Seen::Left));
            let again = tokio::time::timeout(Duration::from_secs(1), direct.next()).await;
            expect_that!(again.is_err(), eq(true));

            app.preference.send_replace(Preference::Automatic);
            expect_that!(direct.next().await?, eq(&Seen::Viewer));
        }
        Ok(())
    }

    /// OS Services that takes no input stands by and says why, and is in use as soon as it takes some.
    #[gtest]
    #[tokio::test]
    async fn the_direct_way_stands_by_for_the_input() -> googletest::Result<()> {
        for (input, help) in [
            (
                json!({"keyboard": true, "mouse": false}),
                "one that is rotated",
            ),
            (json!(null), "--install-linux-input-access"),
        ] {
            let (_jetkvm, mut app, _direct, mut viewer) = beside_a_jetkvm().await?;
            let state = json!({"ready": true, "source": "guest", "guestInput": input});
            viewer.notify("videoInputState", &state);
            let (mut in_use, mut problem) = (None, None);
            let stands_by = app.next(|event| {
                match event {
                    UserEvent::Session { way, .. } => in_use = Some(way),
                    UserEvent::Status(Way::Direct, Status::Connected { failure }) => {
                        problem = failure.or(problem.take());
                    }
                    _ => {}
                }
                (in_use.is_some() && problem.is_some()).then_some(())
            });
            let mut sent = 0;
            answering(&mut viewer, &mut sent, stands_by).await?;
            expect_that!(in_use, some(eq(Way::JetKvm)));
            expect_that!(problem.or_fail()?.reason, contains_substring(help));

            viewer.notify("videoInputState", &report(true, true));
            answering(&mut viewer, &mut sent, app.session(Way::Direct)).await?;
        }
        Ok(())
    }

    /// The JetKVM only stands in: as soon as the direct way takes input again, it is in use again.
    #[gtest]
    #[tokio::test]
    async fn the_direct_way_comes_back_with_the_input() -> googletest::Result<()> {
        let (_jetkvm, mut app, mut direct, mut viewer) = beside_a_jetkvm().await?;
        viewer.notify("videoInputState", &report(true, true));
        answering(&mut viewer, &mut 0, app.session(Way::Direct)).await?;

        viewer.notify("videoInputState", &report(true, false));
        app.session(Way::JetKvm).await?;

        let mut viewer = within(direct.accept()).await?.or_fail()?;
        viewer.notify("videoInputState", &report(true, true));
        answering(&mut viewer, &mut 0, app.session(Way::Direct)).await?;
        Ok(())
    }

    /// A client that took the device over keeps it, also where this side gave the session up just then.
    #[gtest]
    fn giving_up_hides_no_other_end() {
        let given_up = || Some(Next::Retry("the computer is locked".to_owned().into()));
        let after = |reason| next_after(&reason, given_up());
        expect_that!(
            matches!(
                after(CloseReason::TakenOver { by: None }),
                Ok(Next::Stop(Why::TakenOver { by: None }))
            ),
            eq(true)
        );
        expect_that!(
            matches!(after(CloseReason::Closed), Ok(Next::Retry(_))),
            eq(true)
        );
    }

    /// OS Services with another major version is left alone, and the JetKVM is in use, until it is
    /// updated.
    #[gtest]
    #[tokio::test]
    async fn another_major_version_is_not_used() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let options = DeviceOptions {
            computer: Some(os_services()),
            version: "999.0.0".into(),
            ..DeviceOptions::default()
        };
        let direct = Device::start(options).await?;
        let address = direct.address();
        let mut app = App::connect(jetkvm.address, Some(address))?;

        let (reason, _reconnect) = app.fallback().await?;
        let expected = concat!(
            "OS Services on the computer is version 999.0.0 and this viewer is ",
            env!("CARGO_PKG_VERSION"),
            ". Update the viewer"
        );
        expect_that!(reason, eq(expected));

        let place = direct.stop().await?;
        let updated = DeviceOptions {
            computer: Some(os_services()),
            version: "1.1.0".into(),
            ..DeviceOptions::default()
        };
        let _updated = StandIn::with_options(place, updated, report(true, true))?;
        app.session(Way::Direct).await?;
        Ok(())
    }

    /// A viewer whose offer another one's overtook stops, as one that was sent away does.
    ///
    /// Otherwise the two would take the place from each other again and again.
    #[gtest]
    #[tokio::test]
    async fn an_overtaken_viewer_stops() -> googletest::Result<()> {
        let options = DeviceOptions {
            computer: Some(os_services()),
            overtakes: true,
            ..DeviceOptions::default()
        };
        let device = Device::start(options).await?;
        let mut app = App::connect(device.address(), None)?;
        let why = app.next(|event| match event {
            UserEvent::Status(_, Status::Stopped { why, .. }) => Some(why),
            _ => None,
        });
        expect_that!(why.await?, eq(&Why::TakenOver { by: None }));
        Ok(())
    }

    /// Starts OS Services that knows no viewer but those with these names and shows this `code`, and the
    /// key pairs of those viewers.
    async fn strict(
        names: [&str; 2],
        code: Option<Code>,
    ) -> googletest::Result<(Device, [Arc<KeyPair>; 2])> {
        // The first one that can be asked for only a free place.
        let computer = Computer {
            code,
            ..os_services()
        };
        strict_version(names, computer, "1.1.0").await
    }

    async fn strict_version(
        names: [&str; 2],
        computer: Computer,
        version: &str,
    ) -> googletest::Result<(Device, [Arc<KeyPair>; 2])> {
        let viewers = names.map(|_| Arc::new(KeyPair::generate()));
        let known = viewers
            .iter()
            .zip(names)
            .map(|(viewer, name)| googletest::Result::Ok((viewer.public(), Name::new(name)?)));
        let computer = Computer {
            viewers: Some(known.collect::<googletest::Result<_>>()?),
            ..computer
        };
        let options = DeviceOptions {
            computer: Some(computer),
            version: version.into(),
            ..DeviceOptions::default()
        };
        Ok((Device::start(options).await?, viewers))
    }

    /// Connects another viewer, which takes the place of `replaces`.
    async fn another_viewer(
        device: &Device,
        own: &Arc<KeyPair>,
        replaces: Option<Occupied>,
    ) -> Result<Session, ConnectError> {
        let (video, _) = std::sync::mpsc::sync_channel(1);
        let mut options = SessionOptions {
            destination: Destination::any(Endpoint::from(device.address()).into()),
            acquaintance: Acquaintance {
                own: Some(Arc::clone(own)),
                known: vec![KEY.public()],
                take_over: replaces,
                ..Acquaintance::default()
            },
            codecs: VideoCodecs {
                h265: true,
                h264: true,
            },
            video_from_computer: None,
            cipher: Cipher::default(),
            login: None,
            statistics: false,
            tap: None,
        };
        let (session, _) = Session::connect(&mut options, video, None).await?;
        Ok(session)
    }

    /// The files of a viewer that has this key pair.
    fn files_with(own: &KeyPair) -> googletest::Result<TempDir> {
        let data = tempfile::tempdir()?;
        Folder::for_test(data.path()).set_key(own).or_fail()?;
        Ok(data)
    }

    /// Whoever starts to connect is asked before they replace somebody, and until then the JetKVM does
    /// not stand in; by itself, the viewer asks nobody.
    #[gtest]
    #[tokio::test]
    async fn a_viewer_asks_before_it_takes_over() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let (mut device, [laptop, tablet]) = strict(["laptop", "tablet"], None).await?;
        let _laptop = another_viewer(&device, &laptop, None).await?;
        within(device.accept()).await?;
        let mut app = App::with(
            Endpoint::from(jetkvm.address),
            Some(device.address()),
            files_with(&tablet)?,
        );
        let occupied = |event| match event {
            UserEvent::Session { .. } => Some(Err(eyre::eyre!("a way is in use"))),
            UserEvent::Status(Way::Direct, Status::Asking(pending)) => Some(Ok(pending)),
            _ => None,
        };
        let Pending { request, answer } = app.next(occupied).await?.or_fail()?;
        let by = Name::new("laptop")?;
        expect_that!(request, eq(&Request::Place { by: by.clone() }));
        let in_use = app.next(|event| matches!(event, UserEvent::Session { .. }).then_some(()));
        let waited = tokio::time::timeout(Duration::from_secs(3), in_use).await;
        expect_that!(waited.is_err(), eq(true), "the JetKVM stood in");

        // The user takes over, and the computer goes away and is back with laptop on it.
        answer.or_fail()?.send(Decision::TakeOver).ok();
        let taken = within(device.accept()).await?.or_fail()?;
        taken.fail("restarting");
        let _laptop = another_viewer(&device, &laptop, None).await?;
        let (mut stopped, mut in_use) = (None, None);
        app.next(|event| {
            match event {
                UserEvent::Session { way, .. } => in_use = Some(way),
                UserEvent::Status(_, Status::Stopped { why, reconnect }) => {
                    stopped = Some((why, reconnect));
                }
                UserEvent::Status(_, Status::Asking(_)) => return Some(fail!("it asked")),
                _ => {}
            }
            (stopped.is_some() && in_use.is_some()).then_some(Ok(()))
        })
        .await??;
        let (why, _reconnect) = stopped.or_fail()?;
        expect_that!(why, eq(&Why::Occupied { by }));
        expect_that!(in_use, some(eq(Way::JetKvm)));
        Ok(())
    }

    /// However the user answers, the JetKVM stands in as soon as nothing better is to come: at once after
    /// Cancel, and a moment after a computer that was taken over shows no picture.
    #[gtest]
    #[tokio::test]
    async fn the_jetkvm_waits_only_for_the_answer() -> googletest::Result<()> {
        for decision in [Decision::Cancelled, Decision::TakeOver] {
            let jetkvm = StandIn::jetkvm().await?;
            let (mut device, [laptop, tablet]) = strict(["laptop", "tablet"], None).await?;
            let _laptop = another_viewer(&device, &laptop, None).await?;
            within(device.accept()).await?;
            let mut app = App::with(
                Endpoint::from(jetkvm.address),
                Some(device.address()),
                files_with(&tablet)?,
            );
            let Pending { answer, .. } = app.next(asked).await?;
            answer.or_fail()?.send(decision.clone()).ok();
            // A connection ends where nobody holds what brings it back.
            let mut kept = None;
            let in_use = app.next(|event| match event {
                UserEvent::Session { way, .. } => Some(way),
                UserEvent::Status(_, Status::Stopped { reconnect, .. }) => {
                    kept = reconnect;
                    None
                }
                _ => None,
            });
            expect_that!(in_use.await?, eq(Way::JetKvm), "{decision:?}");
        }
        Ok(())
    }

    /// An address belongs to the computer that proves its key there, also while somebody else has its place.
    #[gtest]
    #[tokio::test]
    async fn an_occupied_computer_has_its_address() -> googletest::Result<()> {
        let (mut device, [laptop, tablet]) = strict(["laptop", "tablet"], None).await?;
        let _laptop = another_viewer(&device, &laptop, None).await?;
        within(device.accept()).await?;
        let data = files_with(&tablet)?;
        let folder = Folder::for_test(data.path());
        let address = DeviceAddress::from(Endpoint::from(device.address()));
        let before = PairedComputer {
            name: Name::new("attic")?,
            key: KeyPair::generate().public(),
            addresses: vec![address],
        };
        folder.save(before, None).or_fail()?;

        let _app = App::with(Endpoint::from(device.address()), None, data);
        within(async {
            while folder
                .paired()
                .or_fail()?
                .iter()
                .any(|it| !it.addresses.is_empty())
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(())
        })
        .await?
    }

    /// Who chooses the JetKVM just as they agree to replace somebody replaces nobody, and is asked again.
    #[gtest]
    #[tokio::test]
    async fn a_consent_ends_with_its_attempt() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let (mut device, [laptop, tablet]) = strict(["laptop", "tablet"], None).await?;
        let laptop = another_viewer(&device, &laptop, None).await?;
        within(device.accept()).await?;
        let mut app = App::with(
            Endpoint::from(jetkvm.address),
            Some(device.address()),
            files_with(&tablet)?,
        );
        let Pending { answer, .. } = app.next(asked).await?;
        answer.or_fail()?.send(Decision::TakeOver).ok();
        app.preference.send_replace(Preference::JetKvm);
        let stopped = app.next(|event| match event {
            UserEvent::Status(Way::Direct, Status::Stopped { why, reconnect }) => {
                Some((why, reconnect))
            }
            _ => None,
        });
        let (why, reconnect) = stopped.await?;
        expect_that!(why, matches_pattern!(Why::Occupied { .. }));

        app.preference.send_replace(Preference::Automatic);
        reconnect.or_fail()?.send(()).ok();
        let Pending { request, .. } = app.next(asked).await?;
        expect_that!(request, matches_pattern!(Request::Place { .. }));
        let ended = tokio::time::timeout(Duration::from_millis(100), laptop.closed()).await;
        expect_that!(ended.is_err(), eq(true), "the laptop was replaced");
        Ok(())
    }

    /// While the paired computers cannot be read, no other known computer passes for one of them, and the
    /// JetKVM works as ever.
    #[gtest]
    #[tokio::test]
    async fn a_broken_list_opens_no_other_computer() -> googletest::Result<()> {
        let device = Device::start(DeviceOptions {
            computer: Some(os_services()),
            ..DeviceOptions::default()
        })
        .await?;
        let address = DeviceAddress::from(Endpoint::from(device.address()));
        let broken = || -> googletest::Result<TempDir> {
            let data = files_with(&KeyPair::generate())?;
            Folder::for_test(data.path()).break_list().or_fail()?;
            Ok(data)
        };
        let failed = |event| match event {
            UserEvent::Status(_, Status::Stopped { why, reconnect }) => Some((why, reconnect)),
            _ => None,
        };
        let names_the_file = || matches_pattern!(Why::Failed(contains_substring("paired.toml")));

        // Typed, any computer that this viewer knows would do.
        let mut app = App::with(address.clone(), None, broken()?);
        let (why, reconnect) = app.next(failed).await?;
        expect_that!(why, names_the_file());
        expect_that!(reconnect.is_some(), eq(true));

        let jetkvm = StandIn::jetkvm().await?;
        let data = broken()?;
        let mut route = App::route(
            Endpoint::from(jetkvm.address).into(),
            Some(device.address()),
            &data,
        );
        if let Some(direct) = &mut route.direct {
            direct.whom = Whom::Unclear("reading paired.toml failed".into());
        }
        let mut app = App::follow(route, data);
        let (mut stopped, mut in_use) = (None, None);
        app.next(|event| {
            match event {
                UserEvent::Session { way, .. } => in_use = Some(way),
                event => stopped = stopped.take().or(failed(event)),
            }
            (stopped.is_some() && in_use.is_some()).then_some(())
        })
        .await?;
        expect_that!(in_use, some(eq(Way::JetKvm)));
        let (why, reconnect) = stopped.or_fail()?;
        expect_that!(why, names_the_file());
        expect_that!(reconnect.is_none(), eq(true));
        Ok(())
    }

    /// A viewer that was replaced hears by whom, and is asked before it takes the place back from whoever
    /// has it by then.
    #[gtest]
    #[tokio::test]
    async fn a_viewer_takes_its_place_back() -> googletest::Result<()> {
        let (mut device, [laptop, tablet]) = strict(["laptop", "tablet"], None).await?;
        let mut app = App::with(Endpoint::from(device.address()), None, files_with(&tablet)?);
        within(device.accept()).await?;
        let refused = another_viewer(&device, &laptop, None).await;
        let Err(ConnectError::Occupied(by)) = refused else {
            return fail!("expected the place to be taken");
        };
        let _laptop = another_viewer(&device, &laptop, Some(by)).await?;
        within(device.accept()).await?;
        let (why, reconnect) = app
            .next(|event| match event {
                UserEvent::Status(_, Status::Stopped { why, reconnect }) => Some((why, reconnect)),
                _ => None,
            })
            .await?;
        let by = Name::new("laptop")?;
        let taken = Why::TakenOver {
            by: Some(by.clone()),
        };
        expect_that!(why, eq(&taken));

        let mut reconnect = reconnect.or_fail()?;
        // A slow host can already have polled and replaced the button with `Occupied`.
        while reconnect.send(()).is_err() {
            reconnect = app
                .next(|event| match event {
                    UserEvent::Status(_, Status::Stopped { reconnect, .. }) => reconnect,
                    _ => None,
                })
                .await?;
        }
        let Pending { request, answer } = app.next(asked).await?;
        expect_that!(request, eq(&Request::Place { by }));
        answer.or_fail()?.send(Decision::TakeOver).ok();
        within(device.accept()).await?.or_fail()?;
        Ok(())
    }

    /// Whoever takes the place keeps it, also another viewer of this computer, which has the same key.
    /// Once they have left, the first one is back without a click.
    #[gtest]
    #[tokio::test]
    async fn a_viewer_comes_back_once_the_place_is_free() -> googletest::Result<()> {
        for has_same_key in [false, true] {
            let (mut device, [laptop, tablet]) = strict(["laptop", "tablet"], None).await?;
            let other = if has_same_key { &tablet } else { &laptop };
            let address = Endpoint::from(device.address());
            let mut app = App::with(address, None, files_with(&tablet)?);
            within(device.accept()).await?;
            let mut by = None;
            if !has_same_key {
                let refused = another_viewer(&device, other, None).await;
                let Err(ConnectError::Occupied(viewer)) = refused else {
                    return fail!("expected the place to be taken");
                };
                by = Some(viewer);
            }
            let other = another_viewer(&device, other, by).await?;
            let mut seat = within(device.accept()).await?.or_fail()?;

            let stopped = app.next(|event| match event {
                UserEvent::Status(_, Status::Stopped { reconnect, .. }) => Some(reconnect),
                _ => None,
            });
            // The window keeps each button to press.
            let mut buttons = vec![stopped.await?];
            // It asks again, in vain, and nobody loses the place.
            let left = async { while seat.next().await.is_some() {} };
            let left = tokio::time::timeout(4 * ASKS_AGAIN, left).await;
            expect_that!(left.is_err(), eq(true), "the other one lost the place");

            other.close();
            let back = app.next(|event| match event {
                UserEvent::Status(_, Status::Asking(_)) => Some(false),
                UserEvent::Status(_, Status::Connected { .. }) => Some(true),
                UserEvent::Status(_, Status::Stopped { reconnect, .. }) => {
                    buttons.push(reconnect);
                    None
                }
                _ => None,
            });
            expect_that!(back.await?, eq(true));
        }
        Ok(())
    }

    /// OS Services 1.0.0 cannot be asked for a free place only, so a viewer that was replaced keeps its
    /// status untouched and waits for the user even after the place becomes free.
    #[gtest]
    #[tokio::test]
    async fn first_release_waits_for_the_user_after_takeover() -> googletest::Result<()> {
        let (mut device, [laptop, tablet]) =
            strict_version(["laptop", "tablet"], os_services(), "1.0.0").await?;
        let mut app = App::with(Endpoint::from(device.address()), None, files_with(&tablet)?);
        within(device.accept()).await?;
        let refused = another_viewer(&device, &laptop, None).await;
        let Err(ConnectError::Occupied(by)) = refused else {
            return fail!("expected the place to be taken");
        };
        let laptop_session = another_viewer(&device, &laptop, Some(by)).await?;
        within(device.accept()).await?;
        let (why, reconnect) = app
            .next(|event| match event {
                UserEvent::Status(_, Status::Stopped { why, reconnect }) => Some((why, reconnect)),
                _ => None,
            })
            .await?;
        let taken = Why::TakenOver {
            by: Some(Name::new("laptop")?),
        };
        expect_that!(why, eq(&taken));

        // Even once the other viewer leaves, the stopped state stays until the user asks to reconnect.
        laptop_session.close();
        laptop_session.closed().await;
        let changed = app.next(|event| match event {
            UserEvent::Status(_, _) | UserEvent::Session { .. } => Some(()),
            _ => None,
        });
        expect_that!(
            tokio::time::timeout(3 * ASKS_AGAIN, changed).await.is_err(),
            eq(true)
        );
        expect_that!(reconnect.or_fail()?.send(()), ok(eq(())));
        within(device.accept()).await?.or_fail()?;
        Ok(())
    }

    /// A transient error while polling does not let a replaced viewer kick out another viewer with the
    /// same key.
    #[gtest]
    #[tokio::test]
    async fn transient_error_keeps_asking_only_if_free() -> googletest::Result<()> {
        let (mut device, [_, tablet]) = strict(["laptop", "tablet"], None).await?;
        // Drop the first poll after takeover so `Link` hits `Next::Retry` and clears `stopped`.
        let relay = Relay::start(device.address(), Some(2)).await?;
        let mut app = App::with(Endpoint::from(relay.address), None, files_with(&tablet)?);
        within(device.accept()).await?;
        let other = another_viewer(&device, &tablet, None).await?;
        let mut seat = within(device.accept()).await?.or_fail()?;
        let _reconnect = app
            .next(|event| match event {
                UserEvent::Status(_, Status::Stopped { reconnect, .. }) => Some(reconnect),
                _ => None,
            })
            .await?;

        // The dropped poll drives `Link` through `Next::Retry`, then the next attempt must still ask `ifFree`.
        app.next(|event| match event {
            UserEvent::Status(_, Status::Connecting { failure: Some(_) }) => Some(()),
            _ => None,
        })
        .await?;
        let (why, _button) = app
            .next(|event| match event {
                UserEvent::Status(_, Status::Stopped { why, reconnect }) => Some((why, reconnect)),
                _ => None,
            })
            .await?;
        expect_that!(why, matches_pattern!(Why::Occupied { .. }));
        let left = async { while seat.next().await.is_some() {} };
        let left = tokio::time::timeout(2 * ASKS_AGAIN, left).await;
        expect_that!(left.is_err(), eq(true), "the other one lost the place");

        other.close();
        app.next(|event| match event {
            UserEvent::Status(_, Status::Connected { .. }) => Some(()),
            _ => None,
        })
        .await?;
        Ok(())
    }

    /// Passes connections on to a device, and counts them, until it is dropped.
    struct Relay {
        address: SocketAddr,
        seen: Arc<AtomicU32>,
        #[expect(
            dead_code,
            reason = "held, never read: dropping the set ends the relay"
        )]
        running: JoinSet<()>,
    }

    impl Relay {
        /// Passes on all to `target` but the connection of the number that it `drops`.
        async fn start(target: SocketAddr, drops: Option<u32>) -> googletest::Result<Self> {
            let listener = anywhere().await?;
            let address = listener.local_addr()?;
            let seen = Arc::<AtomicU32>::default();
            let mut running = JoinSet::new();
            let counter = Arc::clone(&seen);
            running.spawn(async move {
                let mut forwarders = JoinSet::new();
                while let Ok((mut client, _)) = listener.accept().await {
                    let number = counter.fetch_add(1, Ordering::Relaxed) + 1;
                    if drops == Some(number) {
                        continue;
                    }
                    forwarders.spawn(async move {
                        if let Ok(mut server) = tokio::net::TcpStream::connect(target).await
                            && let Err(err) =
                                tokio::io::copy_bidirectional(&mut client, &mut server).await
                        {
                            tracing::debug!(%err, "test proxy ended");
                        }
                    });
                }
            });
            Ok(Self {
                address,
                seen,
                running,
            })
        }

        fn seen(&self) -> u32 {
            self.seen.load(Ordering::Relaxed)
        }
    }

    /// Reads what a connection asks out of what the window is told.
    fn asked(event: UserEvent) -> Option<Pending> {
        match event {
            UserEvent::Status(_, Status::Asking(pending)) => Some(pending),
            _ => None,
        }
    }

    /// Enters this password when the connection asks for one next, and returns whether the last one was wrong.
    async fn enter(app: &mut App, password: &str) -> googletest::Result<bool> {
        let Pending { request, answer } = app.next(asked).await?;
        verify_that!(request, matches_pattern!(Request::Password { .. }))?;
        let decision = Decision::Password(Password::new(password)?);
        answer.or_fail()?.send(decision).ok();
        Ok(request == Request::Password { was_wrong: true })
    }

    /// Waits until a session on `wanted` is in use, and fails if the connection asks anything before.
    async fn unasked(app: &mut App, wanted: Way) -> googletest::Result<()> {
        let in_use = app.next(|event| match event {
            UserEvent::Session { way, .. } => (way == wanted).then_some(true),
            UserEvent::Status(_, Status::Asking(_)) => Some(false),
            _ => None,
        });
        verify_that!(in_use.await?, eq(true))
    }

    /// Whoever starts to connect enters the password before the JetKVM stands in, and once: it is kept while
    /// OS Services is gone, and forgotten as the user chooses the JetKVM.
    #[gtest]
    #[tokio::test]
    async fn a_password_lasts_until_the_user_wants_the_jetkvm() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let direct = StandIn::locked(anywhere().await?, "open sesame")?;
        let mut app = App::connect(jetkvm.address, Some(direct.address))?;
        expect_that!(enter(&mut app, "open says me").await?, eq(false));
        let Pending { request, answer } = app.next(asked).await?;
        expect_that!(request, eq(&Request::Password { was_wrong: true }));
        // The user takes longer to answer than the JetKVM waits at the start.
        let in_use = app.next(|event| matches!(event, UserEvent::Session { .. }).then_some(()));
        let waited = tokio::time::timeout(Duration::from_secs(3), in_use).await;
        expect_that!(waited.is_err(), eq(true), "the JetKVM stood in");
        let right = Decision::Password(Password::new("open sesame")?);
        answer.or_fail()?.send(right).ok();
        unasked(&mut app, Way::Direct).await?;

        let place = direct.stop().await?;
        unasked(&mut app, Way::JetKvm).await?;
        let _direct = StandIn::locked(place, "open sesame")?;
        unasked(&mut app, Way::Direct).await?;

        app.preference.send_replace(Preference::JetKvm);
        unasked(&mut app, Way::JetKvm).await?;
        app.preference.send_replace(Preference::Automatic);
        expect_that!(enter(&mut app, "open sesame").await?, eq(false));
        unasked(&mut app, Way::Direct).await?;

        // The user wants the direct way again while its session still closes: this task runs after the
        // connection has seen the first choice, and before the session has.
        let preference = app.preference.clone();
        app.preference.send_replace(Preference::JetKvm);
        tokio::spawn(async move { preference.send_replace(Preference::Automatic) });
        let asks = app.next(asked).await?;
        expect_that!(asks.request, eq(&Request::Password { was_wrong: false }));
        Ok(())
    }

    /// Where the password was changed meanwhile, a viewer that connects by itself says that the one it
    /// remembers did not work, and asks nothing.
    #[gtest]
    #[tokio::test]
    async fn a_changed_password_waits_for_the_user() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let direct = StandIn::locked(anywhere().await?, "open sesame")?;
        let mut app = App::connect(jetkvm.address, Some(direct.address))?;
        enter(&mut app, "open sesame").await?;
        unasked(&mut app, Way::Direct).await?;
        let place = direct.stop().await?;
        unasked(&mut app, Way::JetKvm).await?;
        let _direct = StandIn::locked(place, "open says me")?;
        let status = app.next(asked_or_stopped).await?;
        let Status::Stopped { why, reconnect } = status else {
            return fail!("expected it to stop, not {status:?}");
        };
        expect_that!(why, eq(&Why::Password { was_wrong: true }));
        reconnect.or_fail()?.send(()).ok();
        enter(&mut app, "open says me").await?;
        unasked(&mut app, Way::Direct).await
    }

    /// A viewer with what its connections ask, and a user who types.
    struct Screen {
        app: App,
        connections: Connections,
        pages: Pages,
        tasks: Tasks,
    }

    impl Screen {
        fn new(app: App) -> Self {
            Self {
                app,
                connections: Connections::new(),
                pages: Pages::new(),
                tasks: Tasks::new(tokio::runtime::Handle::current()),
            }
        }

        /// Follows the connections until they are as `wanted`.
        async fn until(&mut self, wanted: impl Fn(&Connections) -> bool) -> googletest::Result<()> {
            let Self {
                app, connections, ..
            } = self;
            app.next(|event| {
                match event {
                    UserEvent::Status(way, status) => connections.take(way, status, "office"),
                    UserEvent::Session { way, .. } => connections.in_use = Some(way),
                    UserEvent::SessionEnded => connections.in_use = None,
                    _ => {}
                }
                wanted(connections).then_some(())
            })
            .await?;
            // The question finds its place, and its field gets the keyboard.
            for _ in 0..3 {
                self.frame(vec![]);
            }
            Ok(())
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let Self {
                app,
                pages,
                connections,
                tasks,
            } = self;
            let reply = pages.show(events, |ui| {
                connections.show(ui.ctx(), |task| {
                    let keyring = Keyring::for_test(app.data.path(), Vec::new());
                    Work::begin(task, keyring, tasks, WindowProxy::new(|_| Ok(())))
                })
            });
            if let Some(reply) = reply {
                self.connections.answer(reply);
            }
        }

        fn type_in(&mut self, text: &str) {
            self.frame(vec![egui::Event::Text(text.into())]);
        }
    }

    /// The JetKVM and the computer both ask for a password, and each gets its own whole: the question that the
    /// user has begun to answer stays, and the other one comes after it.
    #[gtest]
    #[tokio::test]
    async fn no_question_interrupts_a_password() -> googletest::Result<()> {
        let locked_jetkvm = |place| {
            let options = DeviceOptions {
                password: Some("of the JetKVM".into()),
                ..DeviceOptions::default()
            };
            StandIn::with_options(place, options, json!({"ready": true, "source": "physical"}))
        };
        let direct = StandIn::locked(anywhere().await?, "open sesame")?;
        let direct_asks = |connections: &Connections| {
            matches!(connections.status(Way::Direct), Status::Asking(_))
        };

        // The user chose the JetKVM, has begun with its password, and wants the direct way after all.
        let jetkvm = locked_jetkvm(anywhere().await?)?;
        let app = App::connect(jetkvm.address, Some(direct.address))?;
        app.preference.send_replace(Preference::JetKvm);
        let mut screen = Screen::new(app);
        screen.until(Connections::asks_password).await?;
        screen.type_in("x");
        screen.frame(vec![key(Key::Backspace)]);
        screen.app.preference.send_replace(Preference::Automatic);
        screen.until(direct_asks).await?;
        expect_that!(screen.connections.asks_password(), eq(true));
        screen.type_in("of the JetKVM");
        screen.frame(vec![key(Key::Enter)]);
        expect_that!(screen.connections.asks_password(), eq(false));
        expect_that!(screen.connections.is_asking(), eq(true));
        for _ in 0..3 {
            screen.frame(vec![]);
        }
        screen.type_in("open sesame");
        screen.frame(vec![key(Key::Enter)]);
        let both = |connections: &Connections| {
            let jetkvm = connections.status(Way::JetKvm);
            connections.in_use == Some(Way::Direct) && matches!(jetkvm, Status::Connected { .. })
        };
        screen.until(both).await?;
        screen.app.leave().await?;

        // The JetKVM asks while the user enters the password of the computer.
        let place = vacant_place()?;
        let mut screen = Screen::new(App::connect(place.local_addr()?, Some(direct.address))?);
        screen.until(direct_asks).await?;
        screen.type_in("open ");
        let _jetkvm = locked_jetkvm(place.listen(16)?)?;
        let jetkvm_asks = |connections: &Connections| {
            matches!(
                connections.status(Way::JetKvm),
                Status::PasswordRequired { .. }
            )
        };
        screen.until(jetkvm_asks).await?;
        screen.type_in("sesame");
        screen.frame(vec![key(Key::Enter)]);
        screen
            .until(|connections| connections.in_use == Some(Way::Direct))
            .await
    }

    /// A viewer that finds the computer locked as it connects by itself asks nothing and does not try again,
    /// until the user presses the button or chooses the direct way anew.
    #[gtest]
    #[tokio::test]
    async fn a_locked_computer_waits_for_the_user() -> googletest::Result<()> {
        let jetkvm = StandIn::jetkvm().await?;
        let direct = StandIn::os_services(anywhere().await?, true, true)?;
        let relay = Relay::start(direct.address, None).await?;
        let mut app = App::connect(jetkvm.address, Some(relay.address))?;
        unasked(&mut app, Way::Direct).await?;
        let place = direct.stop().await?;
        unasked(&mut app, Way::JetKvm).await?;
        let _direct = StandIn::locked(place, "open sesame")?;
        let stopped = |event| match event {
            UserEvent::Status(
                Way::Direct,
                status @ (Status::Asking(_) | Status::Stopped { .. }),
            ) => Some(status),
            _ => None,
        };
        let locked = || {
            matches_pattern!(Status::Stopped {
                why: eq(&Why::Password { was_wrong: false }),
                ..
            })
        };
        let status = app.next(stopped).await?;
        expect_that!(status, locked());
        let seen = relay.seen();
        tokio::time::sleep(3 * ASKS_AGAIN).await;
        expect_that!(relay.seen(), eq(seen), "it tried again");

        let Status::Stopped { reconnect, .. } = status else {
            return fail!("expected it to stop");
        };
        reconnect.or_fail()?.send(()).ok();
        let Pending { request, answer } = app.next(asked).await?;
        expect_that!(request, eq(&Request::Password { was_wrong: false }));
        answer.or_fail()?.send(Decision::Cancelled).ok();
        let _status = app.next(stopped).await?;
        app.preference.send_replace(Preference::JetKvm);
        // The user changes their mind before the connection would have looked by itself.
        tokio::task::yield_now().await;
        app.preference.send_replace(Preference::Automatic);
        enter(&mut app, "open sesame").await?;
        unasked(&mut app, Way::Direct).await
    }

    /// Who is connected shows only after the password, which nobody has to enter again to take over.
    #[gtest]
    #[tokio::test]
    async fn the_question_to_take_over_follows_the_password() -> googletest::Result<()> {
        let names = ["laptop", "tablet"];
        let (device, viewers) =
            strict_version(names, locked_computer("open sesame")?, "1.1.0").await?;
        let connect = |viewer| -> googletest::Result<_> {
            Ok(App::with(
                Endpoint::from(device.address()),
                None,
                files_with(viewer)?,
            ))
        };
        let [laptop, tablet] = &viewers;
        let mut laptop = connect(laptop)?;
        enter(&mut laptop, "open sesame").await?;
        unasked(&mut laptop, Way::JetKvm).await?;

        let mut tablet = connect(tablet)?;
        enter(&mut tablet, "open sesame").await?;
        let Pending { request, answer } = tablet.next(asked).await?;
        expect_that!(
            request,
            eq(&Request::Place {
                by: Name::new("laptop")?
            })
        );
        answer.or_fail()?.send(Decision::TakeOver).ok();
        unasked(&mut tablet, Way::JetKvm).await
    }

    /// After too many wrong passwords, the next one waits for its try, with the user told how long, or
    /// without a question where the viewer connects by itself.
    #[gtest]
    #[tokio::test]
    async fn too_many_wrong_passwords_take_time() -> googletest::Result<()> {
        let names = ["laptop", "tablet"];
        let (mut device, [laptop, _]) =
            strict_version(names, locked_computer("open sesame")?, "1.1.0").await?;
        let address = Endpoint::from(device.address());
        let mut app = App::with(address.clone(), None, files_with(&laptop)?);
        for _ in 0..5 {
            enter(&mut app, "open says me").await?;
        }
        enter(&mut app, "open sesame").await?;
        let Pending {
            request,
            answer: _kept,
        } = app.next(asked).await?;
        let Request::Wait { until } = request else {
            return fail!("expected to have to wait, not {request:?}");
        };
        unasked(&mut app, Way::JetKvm).await?;
        expect_that!(Instant::now(), ge(until));

        // Another viewer with the same key uses up the tries.
        let connected = within(device.accept()).await?.or_fail()?;
        let mut other = App::with(address, None, files_with(&laptop)?);
        for _ in 0..5 {
            enter(&mut other, "open says me").await?;
        }
        connected.fail("the network is gone");
        let waits = app.next(|event| match event {
            UserEvent::Status(_, Status::Connecting { failure }) => {
                failure.filter(|failure| failure.reason.contains("too many wrong passwords"))
            }
            _ => None,
        });
        waits.await?;
        unasked(&mut app, Way::JetKvm).await
    }

    /// The question for the password follows the code, and another computer in the place of the first one
    /// never gets the password of that.
    #[gtest]
    #[tokio::test]
    async fn a_password_belongs_to_one_computer() -> googletest::Result<()> {
        let data = tempfile::tempdir()?;
        let keyring = Keyring::for_test(data.path(), Vec::new());
        let start = |place, key: Arc<KeyPair>| -> googletest::Result<_> {
            let code = Code::random();
            let computer = Computer {
                key,
                viewers: Some(HashMap::new()),
                code: Some(code.clone()),
                ..locked_computer("open sesame")?
            };
            let options = DeviceOptions {
                computer: Some(computer),
                ..DeviceOptions::default()
            };
            Ok((Device::listen(place, options)?, code))
        };
        let pair = async |app: &mut App, code: Code| -> googletest::Result<()> {
            let Pending { request, answer } = app.next(asked).await?;
            let (Request::Code { partner, .. } | Request::AnotherKey { partner, .. }) = request
            else {
                return fail!("expected it to ask for a code, not {request:?}");
            };
            let paired = keyring.pair(PairOptions { partner, code }).await?;
            answer.or_fail()?.send(Decision::Paired(paired.key)).ok();
            Ok(())
        };
        let (device, code) = start(anywhere().await?, Arc::clone(&KEY))?;
        let address = device.address();
        let route = Route {
            name: "office".into(),
            main: Goal {
                addresses: vec![Endpoint::from(address).into()],
                whom: Whom::Anybody,
            },
            password_file: None,
            direct: None,
            keyring: keyring.clone(),
        };
        let mut app = App::follow(route, data);
        pair(&mut app, code).await?;
        enter(&mut app, "open sesame").await?;
        unasked(&mut app, Way::JetKvm).await?;

        let place = device.stop().await?;
        let (_device, code) = start(place, Arc::new(KeyPair::generate()))?;
        let reconnect = app.next(|event| match event {
            UserEvent::Status(_, Status::Stopped { reconnect, .. }) => reconnect,
            _ => None,
        });
        reconnect.await?.send(()).ok();
        pair(&mut app, code).await?;
        // It was not sent the one of before, which would have been wrong or right.
        expect_that!(enter(&mut app, "open sesame").await?, eq(false));
        unasked(&mut app, Way::JetKvm).await
    }

    /// A computer that is not paired is left alone until a code has paired it, also when it only forgot
    /// the viewer, and then the connection goes on.
    #[gtest]
    #[tokio::test]
    async fn a_connection_waits_for_the_pairing() -> googletest::Result<()> {
        let code = Code::random();
        let (mut device, _) = strict(["laptop", "tablet"], Some(code.clone())).await?;
        let address = DeviceAddress::from(Endpoint::from(device.address()));
        let data = tempfile::tempdir()?;
        let keyring = Keyring::for_test(data.path(), Vec::new());
        let route = Route {
            name: "office".into(),
            main: Goal {
                addresses: vec![address],
                whom: Whom::Anybody,
            },
            password_file: None,
            direct: None,
            keyring: keyring.clone(),
        };
        let mut app = App::follow(route, data);
        let Pending { request, answer } = app.next(asked).await?;
        let Request::Code {
            partner,
            forgotten: false,
        } = request
        else {
            return fail!("expected it to ask for the first code, not {request:?}");
        };
        expect_that!(partner.before, eq(Before::Nothing));

        let paired = keyring.pair(PairOptions { partner, code }).await?;
        expect_that!(paired.key, eq(KEY.public()));
        within(device.accept()).await?;
        answer.or_fail()?.send(Decision::Paired(paired.key)).ok();
        within(device.accept()).await?.or_fail()?;

        // The same computer as before, whose owner has removed every viewer
        let place = device.stop().await?;
        let computer = Computer {
            viewers: Some(HashMap::new()),
            ..os_services()
        };
        let options = DeviceOptions {
            computer: Some(computer),
            ..DeviceOptions::default()
        };
        let _device = Device::listen(place, options)?;
        let (why, reconnect) = app
            .next(|event| match event {
                UserEvent::Status(_, Status::Stopped { why, reconnect }) => Some((why, reconnect)),
                _ => None,
            })
            .await?;
        expect_that!(why, eq(&Why::NotPaired));
        reconnect.or_fail()?.send(()).ok();
        let Pending { request, .. } = app.next(asked).await?;
        let Request::Code {
            partner,
            forgotten: true,
        } = request
        else {
            return fail!("expected it to say that it was forgotten, not {request:?}");
        };
        expect_that!(partner.before, eq(Before::Same(KEY.public())));
        Ok(())
    }

    /// A computer with another key gets no connection, and one that was paired anew does.
    #[gtest]
    #[tokio::test]
    async fn another_key_ends_the_attempt() -> googletest::Result<()> {
        let code = Code::random();
        let (mut device, _) = strict(["laptop", "tablet"], Some(code.clone())).await?;
        let address = DeviceAddress::from(Endpoint::from(device.address()));
        let data = tempfile::tempdir()?;
        let old = KeyPair::generate().public();
        let folder = Folder::for_test(data.path());
        let computer = PairedComputer {
            name: Name::new("office")?,
            key: old,
            addresses: vec![address.clone()],
        };
        folder.save(computer, None).or_fail()?;
        let keyring = Keyring::for_test(data.path(), Vec::new());
        let route = Route {
            name: "office".into(),
            main: Goal {
                addresses: vec![address],
                whom: Whom::Computer(Some(keyring.known(old))),
            },
            password_file: None,
            direct: None,
            keyring: keyring.clone(),
        };
        let mut app = App::follow(route, data);
        let Pending { request, answer } = app.next(asked).await?;
        let Request::AnotherKey { known, partner } = request else {
            return fail!("expected another key, not {request:?}");
        };
        expect_that!(known, eq(&keyring.known(old)));

        let paired = keyring.pair(PairOptions { partner, code }).await?;
        expect_that!(folder.paired().or_fail()?, len(eq(1)));
        within(device.accept()).await?;
        answer.or_fail()?.send(Decision::Paired(paired.key)).ok();
        within(device.accept()).await?.or_fail()?;
        Ok(())
    }

    /// A computer that is gone for a while comes back, also when another one has its old address.
    #[gtest]
    #[tokio::test]
    async fn another_computer_at_an_old_address_asks_nothing() -> googletest::Result<()> {
        let start = |place, key| {
            let options = DeviceOptions {
                computer: Some(Computer {
                    key,
                    ..Computer::default()
                }),
                ..DeviceOptions::default()
            };
            Device::listen(place, options)
        };
        let another = start(anywhere().await?, Arc::new(KeyPair::generate()))?;
        let mut device = start(anywhere().await?, Arc::clone(&KEY))?;
        let addresses = [&another, &device].map(|device| Endpoint::from(device.address()).into());
        let data = tempfile::tempdir()?;
        let keyring = Keyring::for_test(data.path(), vec![KEY.public()]);
        let route = Route {
            name: "office".into(),
            main: Goal {
                addresses: addresses.into(),
                whom: Whom::Computer(Some(keyring.known(KEY.public()))),
            },
            password_file: None,
            direct: None,
            keyring,
        };
        let mut app = App::follow(route, data);
        within(device.accept()).await?.or_fail()?;
        app.next(|event| matches!(event, UserEvent::Session { .. }).then_some(()))
            .await?;

        let place = refusing(device.stop().await?)?;
        // Each failure shows until the next attempt has ended, so the third is that of an attempt.
        let mut last = None;
        for _ in 0..3 {
            let failed = app.next(|event| match event {
                UserEvent::Status(_, Status::Asking(_) | Status::Stopped { .. }) => Some(None),
                UserEvent::Status(_, Status::Connecting { failure }) => failure.map(Some),
                _ => None,
            });
            last = failed.await?;
            expect_that!(last, some(anything()));
        }
        expect_true!(last.is_some_and(|setback| setback.is_unanswered));
        let mut device = start(place.listen(16)?, Arc::clone(&KEY))?;
        within(device.accept()).await?.or_fail()?;
        Ok(())
    }

    /// Reads the device's question for the password out of what the window is told.
    fn question(event: UserEvent) -> Option<(Option<String>, Answer<Zeroizing<String>>)> {
        match event {
            UserEvent::Status(_, Status::PasswordRequired { reason, password }) => {
                Some((reason, password))
            }
            _ => None,
        }
    }

    /// A device with the password "open sesame", and a file that says `password`.
    async fn locked_device(
        password: &str,
    ) -> googletest::Result<(Device, tempfile::NamedTempFile)> {
        let options = DeviceOptions {
            password: Some("open sesame".into()),
            ..DeviceOptions::default()
        };
        let mut file = tempfile::NamedTempFile::new()?;
        writeln!(file, "{password}")?;
        Ok((Device::start(options).await?, file))
    }

    /// With the password in a file, a JetKVM that times its logins out while the direct way has the
    /// picture still stands in for that, and nobody is asked for anything.
    #[gtest]
    #[tokio::test]
    async fn a_password_file_keeps_the_jetkvm_ready() -> googletest::Result<()> {
        let (mut jetkvm, file) = locked_device("open sesame").await?;
        let direct = StandIn::os_services(anywhere().await?, true, true)?;
        let mut app = App::connect_to(
            jetkvm.address().to_string().parse()?,
            Some(direct.address),
            Some(PasswordFile::named(file.path(), file.path())),
        )?;
        app.session(Way::Direct).await?;
        within(jetkvm.accept()).await?.or_fail()?.expire_login();
        let _standing_by = within(jetkvm.accept()).await?.or_fail()?;

        direct.stop().await?;
        app.session(Way::JetKvm).await?;
        Ok(())
    }

    /// Whoever logs in while the viewer is away keeps the device until its user wants it back.
    #[gtest]
    #[tokio::test]
    async fn somebody_elses_login_is_not_ended_by_itself() -> googletest::Result<()> {
        let (mut device, file) = locked_device("open sesame").await?;
        let mut app = App::connect_to(
            device.address().to_string().parse()?,
            None,
            Some(PasswordFile::named(file.path(), file.path())),
        )?;
        app.session(Way::JetKvm).await?;
        let viewer = within(device.accept()).await?.or_fail()?;
        auth::login(&device.address().into(), "open sesame").await?;
        viewer.fail("the network is gone");

        expect_that!(app.stopped().await?.send(()), ok(anything()));
        app.session(Way::JetKvm).await?;
        Ok(())
    }

    /// Of two viewers with the password in a file, the last one that its user starts or has reconnect
    /// keeps the device.
    #[gtest]
    #[tokio::test]
    async fn two_viewers_do_not_fight_for_a_device() -> googletest::Result<()> {
        let (device, file) = locked_device("open sesame").await?;
        let viewer = || {
            App::connect_to(
                device.address().to_string().parse()?,
                None,
                Some(PasswordFile::named(file.path(), file.path())),
            )
        };
        let mut first = viewer()?;
        first.session(Way::JetKvm).await?;
        let mut second = viewer()?;
        second.session(Way::JetKvm).await?;

        expect_that!(first.stopped().await?.send(()), ok(anything()));
        first.session(Way::JetKvm).await?;
        second.stopped().await?;
        Ok(())
    }

    /// A password file that the device refuses is not tried again, and the user hears why they are asked.
    #[gtest]
    #[tokio::test]
    async fn a_refused_password_file_has_no_other_try() -> googletest::Result<()> {
        let (mut device, file) = locked_device("open says me").await?;
        let mut app = App::connect_to(
            device.address().to_string().parse()?,
            None,
            Some(PasswordFile::named(file.path(), file.path())),
        )?;
        let (reason, password) = app.next(question).await?;
        let expected = "the password file did not work: wrong password.";
        expect_that!(reason.as_deref(), some(eq(expected)));
        expect_that!(
            password
                .or_fail()?
                .send(Zeroizing::new("open sesame".into())),
            ok(anything())
        );
        app.session(Way::JetKvm).await?;

        within(device.accept()).await?.or_fail()?.expire_login();
        let (reason, _) = app.next(question).await?;
        expect_that!(reason, none());
        Ok(())
    }

    /// When the device that asked for the password is gone before the user has typed it, the viewer finds
    /// what answers at the other port by then, instead of asking again.
    #[gtest]
    #[tokio::test]
    async fn a_password_prompt_ends_with_its_device() -> googletest::Result<()> {
        let options = DeviceOptions {
            password: Some("open sesame".into()),
            ..DeviceOptions::default()
        };
        let device = Device::start(options).await?;
        let other = vacant_place()?;
        let ports = [device.address().port(), other.local_addr()?.port()];
        let address = DeviceAddress::for_test(Ipv4Addr::LOCALHOST, ports);
        let mut app = App::connect_to(address, None, None)?;
        let (_, password) = app.next(question).await?;

        device.stop().await?;
        let mut computer = StandIn::os_services(other.listen(16)?, true, true)?;
        expect_that!(
            password
                .or_fail()?
                .send(Zeroizing::new("open sesame".into())),
            ok(anything())
        );
        let connected = app.next(|event| match event {
            UserEvent::Session { .. } => Some(true),
            UserEvent::Status(_, Status::PasswordRequired { .. }) => Some(false),
            _ => None,
        });
        expect_that!(connected.await?, eq(true));
        expect_that!(computer.next().await?, eq(&Seen::Viewer));
        Ok(())
    }

    /// Losing the reply to a restart brings back the connection without repeating the call.
    #[gtest]
    #[tokio::test]
    async fn direct_power_reconnects_without_repeating_the_request() -> googletest::Result<()> {
        use jetkvm_desktop_client::power::DirectAction;
        let mut state = report(false, false);
        state["guestPower"] = json!({"mac": null});
        state["guestCreditTerminal"] = json!(true);
        let mut computer = StandIn::start(anywhere().await?, true, state)?;
        let mut app = App::connect(computer.address, None)?;
        let session = app.session(Way::JetKvm).await?;
        let mut states = session.device_state();
        let offered = states.wait_for(|state| state.video.guest_power.is_some());
        assert!(within(offered).await??.video.guest_credit_terminal);
        assert_that!(DirectAction::Restart.take(&session).await, err(anything()));
        computer
            .sees(&Seen::Power(json!({"action": "restart"})))
            .await?;
        let next = app.session(Way::JetKvm).await?;
        computer.sees(&Seen::Viewer).await?;
        app.takes_input().await?;
        press(&next, SHIFT);
        expect_that!(computer.next().await?, eq(&Seen::Key(SHIFT)));
        Ok(())
    }

    /// A computer without a JetKVM is not asked for the extension, the temperature or anything else that only a JetKVM has.
    #[gtest]
    #[tokio::test]
    async fn a_computer_alone_has_no_hardware() -> googletest::Result<()> {
        for alone in [true, false] {
            let device = if alone {
                StandIn::os_services(anywhere().await?, true, true)?
            } else {
                StandIn::jetkvm().await?
            };
            let mut app = App::connect(device.address, None)?;
            app.session(Way::JetKvm).await?;
            // The window has it as soon as the session takes input, before the next statistics.
            app.takes_input().await?;
            app.next(|event| matches!(event, UserEvent::Statistics).then_some(()))
                .await?;
            expect_that!(app.hardware.is_none(), eq(alone));
        }
        Ok(())
    }

    /// Why a computer cannot serve stays in the window while it is tried again, although each attempt
    /// connects before it fails.
    #[gtest]
    #[tokio::test]
    async fn a_failure_shows_until_something_better() -> googletest::Result<()> {
        let mut device = Device::start(DeviceOptions::default()).await?;
        let mut app = App::connect(device.address(), None)?;
        let mut failures = JoinSet::new();
        failures.spawn(async move {
            while let Some(mut viewer) = device.accept().await {
                if matches!(viewer.next().await, Some(Event::Ready)) {
                    viewer.fail("the screen cannot be captured");
                }
            }
        });
        let mut shown = Vec::new();
        for _ in 0..6 {
            let status = app
                .next(|event| match event {
                    UserEvent::Status(_, status) => Some(status),
                    _ => None,
                })
                .await?;
            let (Status::Connecting { failure } | Status::Connected { failure }) = status else {
                return fail!("expected another attempt and got {status:?}");
            };
            shown.push(failure.map(|setback| setback.reason));
        }
        expect_that!(shown[..2], each(none()));
        expect_that!(shown[2..], each(some(eq("the screen cannot be captured"))));
        Ok(())
    }

    /// With one address there is nothing to wait for or to switch: its session is in use as soon
    /// as it is connected, and its video never pauses.
    #[gtest]
    #[tokio::test]
    async fn the_only_way_is_in_use_at_once() -> googletest::Result<()> {
        let mut jetkvm = StandIn::jetkvm().await?;
        let mut app = App::connect(jetkvm.address, None)?;

        // A session that had waited would take input by the time that it is in use, and not say so.
        let session = app.session(Way::JetKvm).await?;
        app.next(|event| matches!(event, UserEvent::InputReady).then_some(()))
            .await?;
        press(&session, 4);
        expect_that!(jetkvm.next().await?, eq(&Seen::Viewer));
        expect_that!(jetkvm.next().await?, eq(&Seen::Key(4)));
        Ok(())
    }

    /// The parameter sets and the keyframe of a grey H.265 stream of 64x64 pixels from x265.
    const KEYFRAME: [u8; 95] = [
        0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00,
        0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0xba, 0x02, 0x40, 0x00, 0x00, 0x00, 0x01, 0x42, 0x01,
        0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00,
        0x1e, 0xa0, 0x20, 0x81, 0x05, 0x96, 0xea, 0x49, 0x30, 0xbc, 0x05, 0xa8, 0x08, 0x10, 0x10,
        0x20, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x07, 0x81, 0x00, 0x00, 0x00, 0x01, 0x44,
        0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x01, 0x28, 0x01, 0xad, 0x60, 0xc5, 0x3f, 0xff,
        0xc4, 0xc2, 0xa9, 0x2f, 0x9c,
    ];

    /// How many of its bytes come before those of the picture.
    const PARAMETER_SETS: usize = 83;

    /// A picture that follows it, and needs only that one.
    const NEXT_PICTURE: [u8; 12] = [
        0x02, 0x01, 0xd0, 0x09, 0x78, 0xa4, 0x98, 0x15, 0x18, 0x8c, 0xc8, 0xa0,
    ];

    /// The picture with this `number`, at 60 a second.
    fn picture(number: u64, nal_unit: &[u8], loses_last_packet: bool) -> VideoFrame {
        VideoFrame {
            time_90khz: number * 1500,
            data: [&[0, 0, 0, 1], nal_unit].concat().into(),
            loses_last_packet,
        }
    }

    /// Answers each request for a keyframe with one, whose number is `next`, until `step` is done.
    ///
    /// The app asks when it has had no picture for a while, and when one waited too long for the
    /// decoder, as on a busy computer.
    async fn answering<T>(
        viewer: &mut Viewer,
        next: &mut u64,
        step: impl Future<Output = googletest::Result<T>>,
    ) -> googletest::Result<T> {
        let answers = async {
            while let Some(event) = viewer.next().await {
                if matches!(event, Event::KeyframeRequest) {
                    viewer.send_video(picture(*next, &KEYFRAME, false));
                    *next += 1;
                }
            }
            // Whether the viewer may leave is up to the step.
            std::future::pending().await
        };
        tokio::select! {
            done = step => done,
            never = answers => never,
        }
    }

    /// Waits until the viewer does what `is_it` tells.
    async fn does(viewer: &mut Viewer, is_it: impl Fn(&Event) -> bool) -> googletest::Result<()> {
        within(async {
            while !is_it(&viewer.next().await.or_fail()?) {}
            Ok(())
        })
        .await?
    }

    /// A decoder that panics costs its session, whose picture would never change again: the window
    /// learns why, and the next session shows a picture.
    #[gtest]
    #[tokio::test]
    async fn a_decoder_that_panics_costs_its_session() -> googletest::Result<()> {
        let mut device = Device::start(DeviceOptions::default()).await?;
        let mut app = App::connect(device.address(), None)?;
        let mut viewer = within(device.accept()).await?.or_fail()?;
        app.session(Way::JetKvm).await?;
        app.decoder_panics.store(true, Ordering::Relaxed);
        let failure = app.next(|event| match event {
            UserEvent::Status(_, Status::Connecting { failure }) => {
                Some(failure.map(|setback| setback.reason))
            }
            _ => None,
        });
        let failure = answering(&mut viewer, &mut 0, failure).await?;
        expect_that!(failure, some(eq("the video decoder crashed")));

        let mut viewer = within(device.accept()).await?.or_fail()?;
        app.session(Way::JetKvm).await?;
        answering(&mut viewer, &mut 0, app.decoded()).await
    }

    /// A picture that misses a packet costs a keyframe: the app asks for one, asks again when none
    /// comes, and shows no other picture until then.
    #[gtest]
    #[tokio::test]
    async fn a_lost_packet_costs_a_keyframe() -> googletest::Result<()> {
        let mut device = Device::start(DeviceOptions::default()).await?;
        let mut app = App::connect(device.address(), None)?;
        let mut viewer = within(device.accept()).await?.or_fail()?;
        app.session(Way::JetKvm).await?;
        let mut next = 0;
        let first = answering(&mut viewer, &mut next, app.picture()).await?;

        // The picture after the lost one could be decoded, and would be wrong.
        viewer.send_video(picture(next, &NEXT_PICTURE, true));
        viewer.send_video(picture(next + 1, &NEXT_PICTURE, false));
        next += 2;
        does(&mut viewer, |event| matches!(event, Event::KeyframeRequest)).await?;

        // The lost one never arrived, so the wrong one counts as the next after the first.
        let recovered = answering(&mut viewer, &mut next, app.picture()).await?;
        expect_that!(recovered, gt(first + 1));
        Ok(())
    }

    /// Starts OS Services that the test plays, beside a JetKVM, and connects the app to both.
    ///
    /// The JetKVM has no picture, so each that is decoded is one of OS Services.
    async fn beside_a_jetkvm() -> googletest::Result<(StandIn, App, Device, Viewer)> {
        let no_signal = json!({"ready": false, "error": "no_signal"});
        let jetkvm = StandIn::start(anywhere().await?, false, no_signal)?;
        let options = DeviceOptions {
            computer: Some(os_services()),
            ..DeviceOptions::default()
        };
        let mut direct = Device::start(options).await?;
        let app = App::connect(jetkvm.address, Some(direct.address()))?;
        let viewer = within(direct.accept()).await?.or_fail()?;
        Ok((jetkvm, app, direct, viewer))
    }

    /// The JetKVM stays in use until a picture of OS Services has been decoded, which nothing gives that
    /// arrives without its last packet, its parameter sets or the pictures before it.
    #[gtest]
    #[tokio::test]
    async fn the_jetkvm_stays_until_a_picture_is_decoded() -> googletest::Result<()> {
        let (_jetkvm, mut app, _direct, mut viewer) = beside_a_jetkvm().await?;
        viewer.notify("videoInputState", &report(true, true));
        viewer.send_video(picture(0, &KEYFRAME, true));
        viewer.send_video(picture(1, KEYFRAME.split_at(PARAMETER_SETS).1, false));
        viewer.send_video(picture(2, &NEXT_PICTURE, false));
        app.session(Way::JetKvm).await?;

        answering(&mut viewer, &mut 3, app.session(Way::Direct)).await?;
        // The first one never arrived, and the other two count.
        expect_that!(app.picture().await?, ge(2));
        Ok(())
    }

    /// A picture that is decoded before OS Services has said anything puts the direct way in use once it
    /// says that it works, and only a TV that plays needs another one to start at.
    #[gtest]
    #[tokio::test]
    async fn an_early_picture_waits_for_the_input() -> googletest::Result<()> {
        for watched in [false, true] {
            let (_jetkvm, mut app, _direct, mut viewer) = beside_a_jetkvm().await?;
            app.outlet.watched.send_replace(watched);
            app.session(Way::JetKvm).await?;
            answering(&mut viewer, &mut 0, app.decoded()).await?;
            viewer.notify("videoInputState", &report(true, true));
            let session = app.session(Way::Direct).await?;
            app.picture().await?;

            if watched {
                does(&mut viewer, |event| matches!(event, Event::KeyframeRequest)).await?;
            }
            press(&session, 4);
            within(async {
                loop {
                    match viewer.next().await.or_fail()? {
                        Event::Input(HidInput::Key { key: 4, .. }) => return Ok(()),
                        Event::KeyframeRequest => return fail!("it asked for another picture"),
                        _ => {}
                    }
                }
            })
            .await??;
        }
        Ok(())
    }

    /// The viewer asks for the pointer in the picture only while a TV plays or the sessions are recorded.
    #[gtest]
    #[tokio::test]
    async fn a_tv_needs_the_pointer_in_the_picture() -> googletest::Result<()> {
        let (_jetkvm, mut app, _direct, mut viewer) = beside_a_jetkvm().await?;
        viewer.notify("videoInputState", &report(true, true));
        let asked = async |viewer: &mut Viewer| -> googletest::Result<Call> {
            loop {
                match within(viewer.next()).await?.or_fail()? {
                    Event::Call(call) if call.method() == "guestPointerSet" => return Ok(call),
                    _ => {}
                }
            }
        };
        for (watched, works) in [(false, true), (true, false), (true, true), (false, true)] {
            app.outlet.watched.send_replace(watched);
            let call = asked(&mut viewer).await?;
            assert_that!(*call.params(), eq(&json!({"drawn": !watched})));
            // One that fails is made again.
            if works {
                call.succeed(&json!(null));
            } else {
                call.fail(-32603, "not now");
            }
            // Other news of the TV, which asks for nothing.
            app.outlet.watched.send_replace(watched);
        }
        // Only the end of both gives the pointer back.
        for recorded in [true, false, true] {
            app.outlet.recorded.send_replace(recorded);
            let call = asked(&mut viewer).await?;
            assert_that!(*call.params(), eq(&json!({"drawn": !recorded})));
            call.succeed(&json!(null));
            // A TV that comes and goes while it is recorded, and a recording that does while a TV plays
            app.outlet.watched.send_replace(recorded);
            app.outlet.recorded.send_replace(false);
            app.outlet.recorded.send_replace(recorded);
            app.outlet.watched.send_replace(false);
        }
        let session = answering(&mut viewer, &mut 0, app.session(Way::Direct)).await?;
        viewer.notify("guestPointer", &json!({"hidden": true}));
        // The window wakes for others before this one.
        let hidden = |event| {
            let is_hidden = *session.pointer().borrow() == pointer::Look::Hidden;
            (matches!(event, UserEvent::Pointer) && is_hidden).then_some(())
        };
        app.next(hidden).await
    }

    /// Shows the keyframe of a `clip` and the picture after it, until the app has decoded that size.
    async fn show(viewer: &mut Viewer, app: &App, clip: &Clip) -> googletest::Result<()> {
        let mut number = 0;
        let mut send = |viewer: &Viewer| {
            for data in [clip.start().into(), clip.next.into()] {
                viewer.send_video(VideoFrame {
                    time_90khz: number * 1500,
                    data,
                    loses_last_packet: false,
                });
                number += 1;
            }
        };
        send(viewer);
        let decoded = async {
            loop {
                if let Some(picture) = app.output.slot.take() {
                    let size = picture.frame.size();
                    if [size.width, size.height].map(u64::from) == clip.size {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::pin!(decoded);
        within(async {
            loop {
                tokio::select! {
                    () = &mut decoded => return Ok(()),
                    event = viewer.next() => if let Event::KeyframeRequest = event.or_fail()? {
                        send(viewer);
                    },
                }
            }
        })
        .await?
    }

    /// A recording goes on in the same file when the computer comes back, and in the next one when its picture
    /// has another size.
    #[gtest]
    #[tokio::test]
    async fn sessions_are_recorded_one_after_the_other() -> googletest::Result<()> {
        let folder = tempfile::tempdir()?;
        let options = recording::Options {
            path: folder.path().join("demo.mkv"),
            microphone: None,
        };
        let runtime = tokio::runtime::Handle::current();
        let recorder = Recorder::start(options, &runtime, |_| ()).or_fail()?;
        let mut computer = Device::start(DeviceOptions {
            computer: Some(os_services()),
            ..DeviceOptions::default()
        })
        .await?;
        let data = tempfile::tempdir()?;
        let route = App::route(Endpoint::from(computer.address()).into(), None, &data);
        let outlet = Outlet::new(Some(recorder.feed()));
        let mut app = App::set_up(route, data, outlet, STEP_LIMIT);

        let mut viewer = within(computer.accept()).await?.or_fail()?;
        app.session(Way::JetKvm).await?;
        show(&mut viewer, &app, &SMALL).await?;
        viewer.fail("restarting");
        let mut viewer = within(computer.accept()).await?.or_fail()?;
        app.session(Way::JetKvm).await?;
        show(&mut viewer, &app, &SMALL).await?;
        show(&mut viewer, &app, &LARGE).await?;
        // Once the app has left, nothing more is handed over.
        app.leave().await?;
        recorder.finish(STEP_LIMIT).or_fail()?;

        let movie = Movie::open(&folder.path().join("demo.mkv")).or_fail()?;
        expect_that!(movie.size, eq(SMALL.size));
        expect_that!(movie.pictures.len(), ge(4));
        expect_that!(movie.index.len(), ge(2));
        expect_that!(movie.index.first(), some(eq(&[0, 0])));
        // It has silence for as long as it lasts.
        let silence = f64::from(u32::try_from(movie.computer.len())?) / 48.0;
        expect_that!(movie.duration, some(near(silence, 1.0)));
        let next = Movie::open(&folder.path().join("demo-2.mkv")).or_fail()?;
        expect_that!(next.size, eq(LARGE.size));
        expect_that!(next.pictures.len(), ge(1));
        // A player can begin at each of them, also at that of the computer that came back.
        for (movie, clip) in [(&movie, SMALL), (&next, LARGE)] {
            expect_that!(movie.decode_index().or_fail()?, each(eq(&clip.size)));
        }
        expect_that!(next.duration, some(anything()));
        Ok(())
    }

    /// The computer is asked for its numbers as soon as it is connected, and the window finds the newest.
    #[gtest]
    #[tokio::test]
    async fn a_computer_tells_how_busy_it_is() -> googletest::Result<()> {
        async fn asked(viewer: &mut Viewer) -> googletest::Result<Call> {
            loop {
                match viewer.next().await.or_fail()? {
                    Event::Call(call) if call.method() == "guestNumbers" => return Ok(call),
                    _ => {}
                }
            }
        }

        let (_jetkvm, mut app, _direct, mut viewer) = beside_a_jetkvm().await?;
        let mut call = within(asked(&mut viewer)).await??;
        viewer.notify("videoInputState", &report(true, true));
        let session = answering(&mut viewer, &mut 0, app.session(Way::Direct)).await?;
        let mut told = session.load();
        // An answer that took too long does not count, and the viewer asks again.
        within(async {
            loop {
                call.succeed(&json!({"load": 0.25}));
                tokio::select! {
                    told = told.changed() => {
                        told?;
                        return googletest::Result::<()>::Ok(());
                    }
                    again = asked(&mut viewer) => call = again?,
                }
            }
        })
        .await??;
        let load = told.borrow_and_update().or_fail()?;
        expect_that!(load.at(Instant::now()), some(eq(0.25)));
        Ok(())
    }

    /// Waits until the viewer asks for a display, and returns that.
    async fn asked_display(viewer: &mut Viewer) -> googletest::Result<Call> {
        within(async {
            loop {
                match viewer.next().await.or_fail()? {
                    Event::Call(call) if call.method() == "guestDisplaySet" => return Ok(call),
                    _ => {}
                }
            }
        })
        .await?
    }

    /// The computer hears of the display that the user chose the last time, and of each new choice.
    /// Even a locked file cannot delay the request.
    #[gtest]
    #[tokio::test]
    async fn the_computer_shows_the_display_that_the_user_chose() -> googletest::Result<()> {
        let display = |id: &str| ChosenDisplay {
            id: id.into(),
            name: format!("Monitor {id}"),
        };
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(data.path());
        let saved = folder.save_display(KEY.public(), display("office"));
        saved.or_fail()?;
        let mut computer = Device::start(DeviceOptions {
            computer: Some(os_services()),
            ..DeviceOptions::default()
        })
        .await?;
        let mut app = App::with(Endpoint::from(computer.address()), None, data);
        let mut viewer = within(computer.accept()).await?.or_fail()?;
        let call = asked_display(&mut viewer).await?;
        expect_that!(*call.params(), eq(&json!({"id": "office", "choice": 1})));
        call.succeed(&json!(true));

        app.session(Way::JetKvm).await?;
        expect_that!(app.displays.pending(), eq(true));
        app.displays.presented(Some(1));
        expect_that!(app.displays.pending(), eq(false));
        let lock = std::fs::File::options()
            .write(true)
            .open(app.data.path().join("paired.lock"))?;
        lock.lock()?;
        app.displays.choose(display("studio"));
        let first = asked_display(&mut viewer).await?;
        expect_that!(*first.params(), eq(&json!({"id": "studio", "choice": 2})));
        app.displays.choose(display("desk"));
        let last = asked_display(&mut viewer).await?;
        expect_that!(*last.params(), eq(&json!({"id": "desk", "choice": 3})));
        last.succeed(&json!(true));
        first.succeed(&json!(true));
        expect_that!(app.displays.pending(), eq(true));
        app.displays.presented(Some(2));
        expect_that!(app.displays.pending(), eq(true));

        // The picture of choice 3 has the same size and reach but leaves the pointer to the viewer.
        let (sets, slice) = KEYFRAME.split_at(PARAMETER_SETS);
        let message = [
            0x4e, 1, 5, 30, 0x6b, 0x1e, 0x0f, 0x5d, 0x52, 0xa7, 0x4c, 0x39, 0x9d, 0x84, 0x2f, 0xc6,
            0x71, 0xe8, 0x3a, 0x95, 0, 0, 0xff, 0xff, 0x80, 0, 0xff, 0xff, 0x80, 74, 0x80, 0, 0x80,
            3, 0x80,
        ];
        let frame = [sets, &message, &[0, 0, 1], slice].concat();
        viewer.send_video(picture(0, &frame, false));
        app.decoded().await?;
        let decoded = app.output.slot.take().or_fail()?;
        expect_that!(decoded.report.local_pointer, eq(true));
        expect_that!(app.displays.pending(), eq(true));
        app.displays.presented(decoded.report.choice);
        expect_that!(app.displays.pending(), eq(false));

        // Starting a TV reconnects before the file has caught up.
        app.needs_h264.send(true)?;
        let mut viewer = within(computer.accept()).await?.or_fail()?;
        let call = asked_display(&mut viewer).await?;
        expect_that!(*call.params(), eq(&json!({"id": "desk", "choice": 1})));
        call.succeed(&json!(true));
        app.session(Way::JetKvm).await?;
        expect_that!(app.displays.pending(), eq(true));
        app.displays.presented(Some(1));
        expect_that!(app.displays.pending(), eq(false));
        drop(lock);
        Ok(())
    }

    /// Once OS Services had no picture, however shortly, one that was decoded before does not put the
    /// direct way in use.
    #[gtest]
    #[tokio::test]
    async fn a_picture_from_before_the_screen_slept_does_not_count() -> googletest::Result<()> {
        let (_jetkvm, mut app, _direct, mut viewer) = beside_a_jetkvm().await?;
        app.session(Way::JetKvm).await?;
        let mut next = 0;
        answering(&mut viewer, &mut next, app.decoded()).await?;
        let from_before = next;

        viewer.notify("videoInputState", &report(true, false));
        viewer.notify("videoInputState", &report(false, false));
        // OS Services gives no reason beside a picture, but the window shows one that comes, and so
        // says when the app has looked at this state and found that the picture does not count.
        let mut awake = report(true, true);
        awake["error"] = json!("looked at");
        viewer.notify("videoInputState", &awake);
        app.next(|event| match event {
            UserEvent::Status(Way::Direct, Status::Connected { failure }) => failure
                .is_some_and(|setback| setback.reason == "looked at")
                .then_some(()),
            UserEvent::Session { way, .. } => {
                expect_that!(way, eq(Way::JetKvm), "the picture from before counts");
                None
            }
            _ => None,
        })
        .await?;

        // The app has a picture and asks for none, and OS Services keeps sending them.
        viewer.send_video(picture(next, &KEYFRAME, false));
        next += 1;
        answering(&mut viewer, &mut next, app.session(Way::Direct)).await?;
        expect_that!(app.picture().await?, ge(from_before));
        Ok(())
    }

    /// Only what lasts is a reason to give up the direct way, and a screen that sleeps is none: it
    /// has no place for a mouse, and a key wakes it.
    #[gtest]
    #[tokio::test(start_paused = true)]
    async fn what_lasts_a_moment_is_no_reason_to_give_up() -> googletest::Result<()> {
        type Refusal = fn(&DeviceState) -> Option<String>;
        let state = |video| -> googletest::Result<DeviceState> {
            Ok(DeviceState {
                video: serde_json::from_value(video)?,
                ..DeviceState::default()
            })
        };
        for (refusal, lost, asleep) in [
            (
                input_refusal as Refusal,
                report(true, false),
                report(false, false),
            ),
            (
                darkness,
                dark("the computer is locked", false),
                dark("the screen is off", true),
            ),
        ] {
            let (sender, states) = watch::channel(DeviceState::default());
            let given_up = lasting(states, refusal);
            tokio::pin!(given_up);
            let moment = INPUT_LOSS_LIMIT * 9 / 10;
            let day = Duration::from_hours(24);
            for (video, lasts) in [
                (&lost, moment),
                (&report(true, true), moment),
                (&lost, moment),
                (&asleep, day),
            ] {
                sender.send_replace(state(video.clone())?);
                let given_up = tokio::time::timeout(lasts, &mut given_up).await;
                expect_that!(given_up.is_err(), eq(true), "{video} for {lasts:?}");
            }

            let lost = state(lost)?;
            sender.send_replace(lost.clone());
            let since = tokio::time::Instant::now();
            let given_up = within(given_up).await?;
            expect_that!(given_up, some(eq(&refusal(&lost).or_fail()?)));
            expect_that!(since.elapsed(), eq(INPUT_LOSS_LIMIT));
        }
        Ok(())
    }

    /// The JetKVM is in use while the computer is locked, and the settings say why.
    #[gtest]
    #[tokio::test]
    async fn the_jetkvm_takes_over_a_locked_computer() -> googletest::Result<()> {
        async fn told(app: &mut App, expected: &str) -> googletest::Result<()> {
            app.next(|event| match event {
                UserEvent::Status(Way::Direct, status @ Status::Connected { .. }) => {
                    let shown =
                        WayState::of(Way::Direct, &status, false, Preference::Automatic, false);
                    (shown.problem.as_deref() == Some(expected)).then_some(())
                }
                _ => None,
            })
            .await
        }

        let (_jetkvm, mut app, mut direct, mut viewer) = beside_a_jetkvm().await?;
        let locked = dark("the computer is locked", false);

        // Locked from the start
        app.session(Way::JetKvm).await?;
        viewer.notify("videoInputState", &locked);
        told(&mut app, "The computer is locked.").await?;
        viewer.notify("videoInputState", &report(true, true));
        let session = answering(&mut viewer, &mut 0, app.session(Way::Direct)).await?;

        // Asleep, where a key still arrives, which wakes the screen
        viewer.notify("videoInputState", &dark("the screen is off", true));
        let mut states = session.device_state();
        within(states.wait_for(|state| !state.video.ready)).await??;
        press(&session, 4);
        let is_key = |event: &Event| matches!(event, Event::Input(HidInput::Key { key: 4, .. }));
        does(&mut viewer, is_key).await?;

        // Locked while it is in use
        viewer.notify("videoInputState", &locked);
        app.session(Way::JetKvm).await?;

        // The next session stands by for as long as that lasts.
        let mut viewer = within(direct.accept()).await?.or_fail()?;
        does(&mut viewer, |event| matches!(event, Event::Ready)).await?;
        viewer.notify(
            "videoInputState",
            &dark("another user has the screen", false),
        );
        told(&mut app, "Another user has the screen.").await?;
        let left = async { while viewer.next().await.is_some() {} };
        let left = tokio::time::timeout(2 * INPUT_LOSS_LIMIT, left).await;
        expect_that!(left.is_err(), eq(true), "it is given up while it stands by");

        viewer.notify("videoInputState", &report(true, true));
        answering(&mut viewer, &mut 0, app.session(Way::Direct)).await?;
        Ok(())
    }

    /// The JetKVM's video goes on as soon as it is needed, although the device has not yet answered
    /// that it is paused.
    #[gtest]
    #[tokio::test]
    async fn the_video_goes_on_before_its_pause_is_answered() -> googletest::Result<()> {
        /// Waits until the video is paused or goes on; `None` when the viewer leaves before.
        async fn pause(viewer: &mut Viewer) -> Option<Call> {
            loop {
                if let Event::Call(call) = viewer.next().await?
                    && call.method() == "setVideoStreamPaused"
                {
                    return Some(call);
                }
            }
        }
        let mut jetkvm = Device::start(DeviceOptions::default()).await?;
        let direct = StandIn::os_services(anywhere().await?, true, true)?;
        let mut app = App::connect(jetkvm.address(), Some(direct.address))?;
        app.session(Way::Direct).await?;
        let paused = within(async {
            loop {
                // One that was in use before the direct way leaves without a pause.
                let mut viewer = jetkvm.accept().await?;
                if let Some(call) = pause(&mut viewer).await {
                    return Some((viewer, call));
                }
            }
        });
        let (mut viewer, paused) = paused.await?.or_fail()?;
        expect_that!(paused.params()["paused"], eq(true));
        direct.stop().await?;
        // The app gives up on an answer after 15 seconds, for which the video must not wait.
        let goes_on = tokio::time::timeout(Duration::from_secs(10), pause(&mut viewer));
        let goes_on = goes_on.await?.or_fail()?;
        expect_that!(goes_on.params()["paused"], eq(false));
        Ok(())
    }

    /// A computer that is the only way and freezes is given up as soon.
    #[gtest]
    #[tokio::test]
    async fn a_frozen_computer_alone_is_given_up() -> googletest::Result<()> {
        let computer = StandIn::os_services(anywhere().await?, true, true)?;
        let mut app = App::impatient(computer.address, None)?;
        let session = app.session(Way::JetKvm).await?;
        app.takes_input().await?;
        press(&session, FREEZE);
        let reason = app.next(|event| match event {
            UserEvent::Status(_, Status::Connecting { failure }) => {
                failure.map(|failure| failure.reason)
            }
            _ => None,
        });
        expect_that!(reason.await?, contains_substring("nothing arrives"));
        Ok(())
    }

    /// Direct video limits are sent when the control channel opens and again when changed.
    #[gtest]
    #[tokio::test]
    async fn direct_video_limits_are_sent_on_open_and_change() -> googletest::Result<()> {
        let mut computer = Device::start(DeviceOptions {
            computer: Some(os_services()),
            ..DeviceOptions::default()
        })
        .await?;
        let app = App::connect(computer.address(), None)?;
        let mut viewer = within(computer.accept()).await?.or_fail()?;
        let next = async |viewer: &mut Viewer| -> googletest::Result<Call> {
            within(async {
                loop {
                    if let Event::Call(call) = viewer.next().await.or_fail()?
                        && call.method() == "guestVideoSet"
                    {
                        return Ok(call);
                    }
                }
            })
            .await?
        };
        let first = next(&mut viewer).await?;
        expect_that!(*first.params(), eq(&json!({})));
        first.succeed(&json!(null));
        app.video.send_modify(|video| {
            video.chosen.resolution = Some(Resolution {
                width: 2560,
                height: 1440,
            });
            video.chosen.rates.direct = Rates {
                frame_rate: Some(120),
                bitrate: Some(Bitrate::from_kbps(100_000)),
            };
        });
        let updated = next(&mut viewer).await?;
        let expected = json!({"width": 2560, "height": 1440, "fps": 120, "kbps": 100_000});
        expect_that!(*updated.params(), eq(&expected));
        updated.succeed(&json!(null));
        Ok(())
    }

    /// With no viewer preference the JetKVM keeps its rates, and a partial preference preserves the device's other rate.
    #[gtest]
    #[tokio::test]
    async fn jetkvm_video_only_writes_requested_rates() -> googletest::Result<()> {
        async fn rate_call(viewer: &mut Viewer) -> googletest::Result<Call> {
            loop {
                if let Event::Call(call) = viewer.next().await.or_fail()? {
                    assert_ne!(call.method(), "guestVideoSet");
                    if matches!(
                        call.method(),
                        "getOsServicesSettings" | "setOsServicesSettings"
                    ) {
                        return Ok(call);
                    }
                }
            }
        }

        let mut device = Device::start(DeviceOptions::default()).await?;
        let app = App::connect(device.address(), None)?;
        let mut viewer = within(device.accept()).await?.or_fail()?;
        let initial = within(rate_call(&mut viewer)).await??;
        assert_eq!(initial.method(), "getOsServicesSettings");
        initial.succeed(&json!({"adaptation": "fixed:5000:60"}));
        let unexpected =
            tokio::time::timeout(Duration::from_millis(250), rate_call(&mut viewer)).await;
        assert!(
            unexpected.is_err(),
            "expected the session to remain open without a write"
        );

        app.video.send_modify(|video| {
            video.chosen.rates.jetkvm = Rates {
                frame_rate: None,
                bitrate: Some(Bitrate::from_kbps(2500)),
            };
        });
        let fresh = within(rate_call(&mut viewer)).await??;
        assert_eq!(fresh.method(), "getOsServicesSettings");
        fresh.succeed(&json!({"adaptation": "fixed:5000:60"}));
        let updated = within(rate_call(&mut viewer)).await??;
        assert_eq!(updated.method(), "setOsServicesSettings");
        expect_that!(
            *updated.params(),
            eq(&json!({"settings": {"adaptation": "fixed:2500:60"}}))
        );
        updated.succeed(&json!(null));

        viewer.fail("restarting");
        let mut viewer = within(device.accept()).await?.or_fail()?;
        let initial = within(rate_call(&mut viewer)).await??;
        assert_eq!(initial.method(), "getOsServicesSettings");
        initial.succeed(&json!({"adaptation": "fixed:5000:60"}));
        let updated = within(rate_call(&mut viewer)).await??;
        assert_eq!(updated.method(), "setOsServicesSettings");
        expect_that!(
            *updated.params(),
            eq(&json!({"settings": {"adaptation": "fixed:2500:60"}}))
        );
        updated.succeed(&json!(null));

        app.video.send_modify(|video| {
            video.chosen.rates.jetkvm = Rates {
                frame_rate: Some(0),
                bitrate: Some(Bitrate::from_kbps(0)),
            };
        });
        let automatic = within(rate_call(&mut viewer)).await??;
        assert_eq!(automatic.method(), "setOsServicesSettings");
        expect_that!(
            *automatic.params(),
            eq(&json!({"settings": {"adaptation": "auto"}}))
        );
        automatic.succeed(&json!(null));
        Ok(())
    }
}
