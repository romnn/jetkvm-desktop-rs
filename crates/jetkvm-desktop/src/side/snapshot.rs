//! What crosses between the thread that owns the windows and the one that draws the side
//! window.

use std::sync::Arc;

use jetkvm_desktop_cast::{Failure, PinRequest, Tv};
use jetkvm_desktop_cast_calibration::SoundLag;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::display::GuestDisplay;
use jetkvm_desktop_client::guest::VideoRate;
use jetkvm_desktop_client::session::VideoCodec;
use jetkvm_desktop_client::state::VideoState;
use jetkvm_desktop_client::system_state::Feed;
use jetkvm_desktop_client::video::{Bitrate, Resolution};
use jetkvm_desktop_video::{FrameSize, Scaling, TooLarge};

use super::history::History;
use super::path::{Cable, Jetkvm, Path};
use crate::audio::controls;
use crate::computers::{Computers, Go};
use crate::config::{TvSoundLag, VideoChoices};
use crate::connection::{Setback, Status, Why};
use crate::guest::{Services, Transfer};
use crate::machine::{Controls, Offer, QuestionId};
use crate::pairing::ChosenDisplay;
use crate::picker::NOT_REACHABLE;
use crate::pipeline::PictureReport;
use crate::press::{Press, Shortcuts};
use crate::tv;
use crate::ways::{Preference, Way};

/// Everything the side window shows, as of one moment.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The computers to go to, and the one that the rest is about.
    pub computers: Arc<Computers>,
    pub history: History,
    pub stream: Stream,
    pub machine: Controls,
    /// `None` without a session.
    pub services: Option<Services>,
    /// The version of OS Services, once it is connected and names one.
    pub services_version: Option<String>,
    /// Why the text copied last was not shared with the target, if it was not.
    pub clipboard_problem: Option<&'static str>,
    /// What is wrong with the keyboard and mouse on the target, if anything is.
    pub input_problem: Option<&'static str>,
    /// The files that were dropped last.
    pub transfers: Vec<Transfer>,
    pub shortcuts: Shortcuts,
    pub paste_offer: Option<u64>,
    pub paste: Option<Transfer>,
    /// The rate the device asks OS Services for, where the device has that setting.
    pub video_rate: Option<VideoRate>,
    /// The video settings this viewer requests on either way.
    pub video: VideoChoices,
    pub has_direct_video: bool,
    /// Whether the pictures do not have the resolution yet that the user just chose.
    pub resolution_pending: bool,
    /// The displays that the computer can show, where this viewer can choose one.
    pub displays: Vec<GuestDisplay>,
    /// The name of the display that the user chose, while the computer has not got it.
    pub missing_display: Option<String>,
    pub audio: controls::Controls,
    pub scaling: Scaling,
    pub full_screen_bars: crate::bars::Theme,
    #[cfg(target_os = "macos")]
    pub menu_bar_icon: bool,
    /// The backend that decodes, once it decoded a picture.
    pub decoder: Option<&'static str>,
    /// The next launch uses these choices unless the command line sets them.
    pub software_decoding: Option<bool>,
    pub open_at_launch: bool,
    pub mqtt_broker: Option<String>,
    /// Only a saved JetKVM has an editable address.
    pub saved_address: Option<String>,
    pub uses_password_file: bool,
    /// The device's address in the running session.
    pub address: String,
    /// Whether the target has a JetKVM, which powers it and has numbers of its own.
    pub has_jetkvm: bool,
    /// The two ways to the target, where there are two.
    pub ways: Option<Ways>,
    /// Whether the computer says how busy it is.
    pub tells_load: bool,
    /// The way its picture takes.
    pub path: Path,
    /// Why the JetKVM's own numbers are missing, if they are.
    pub device_problem: Option<String>,
    /// What may bring the session to a faster path.
    pub network_hint: Option<&'static str>,
    /// Whether the side window stays on top, or `None` where the platform has no such thing.
    pub on_top: Option<bool>,
    /// Whether the viewer fills the screen.
    pub is_full: bool,
    /// Whether the viewer sends all keys outside full screen too.
    pub send_all_keys: bool,
    /// Whether the manual "Hold the mouse" switch is on, or `None` when relative mouse is unavailable.
    pub hold_mouse: Option<bool>,
    pub tv: tv::State,
    /// How much sooner than its flash the test of the TV sends each beep.
    pub beep: SoundLag,
    /// What the settings say of the TV that plays, if one does.
    pub sound_lag: Option<SoundLag>,
    /// Whether this computer is silent while a TV plays the stream.
    pub mute_on_tv: bool,
    /// Why the TV that was to play last does not.
    pub tv_failure: Option<Failure>,
    /// Why the TVs the user wanted to forget are still paired, if they are.
    pub tvs_unforgotten: Option<String>,
    /// The settings file that does not have what the user changed, and why, if that is so.
    pub settings_unsaved: Option<String>,
}

/// The two ways to the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ways {
    pub preference: Preference,
    pub direct: WayState,
    pub jetkvm: WayState,
}

/// How the connection on one way is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WayState {
    pub name: &'static str,
    /// What keeps it from being ready, if anything does.
    pub problem: Option<String>,
    /// What the button says with which the user has it go on, where it does not by itself.
    pub remedy: Option<&'static str>,
}

/// What the viewer shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stream {
    Picture(Picture),
    /// No picture, and why.
    Absent(Absence),
}

/// The target's picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// Its size and source in short, such as `4K via OS Services`.
    pub name: String,
    /// Its size, rate and codec.
    pub format: String,
    /// The screen's refresh rate in Hz, which can exceed the capture rate.
    pub rate: Option<String>,
}

/// Why there is no picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Absence {
    pub headline: &'static str,
    pub text: String,
}

impl Absence {
    /// Returns why the target has no picture, if the device says so in `source`.
    pub fn of(source: &VideoState) -> Option<Self> {
        match source.error.as_deref()? {
            "no_signal" => Some(Self {
                headline: "No signal",
                text: "A key or a mouse move may wake it.".into(),
            }),
            error if !source.ready => Some(Self {
                headline: "No picture",
                text: sentence(&error.replace('_', " ")),
            }),
            _ => None,
        }
    }
}

/// Returns whether a mouse move may bring the picture that `source` has not, by waking the target.
pub fn may_wake(source: &VideoState) -> bool {
    match source.error.as_deref() {
        Some("no_signal") => true,
        // Without a JetKVM in between, OS Services gives a reason only while the target may sleep.
        Some(_) => !source.ready && source.source == "guest" && source.os_services.is_none(),
        None => false,
    }
}

/// A choice that the viewer saves in the settings file.
#[derive(Debug, Clone)]
pub enum Setting {
    Scaling(Scaling),
    FullScreenBars(crate::bars::Theme),
    #[cfg(target_os = "macos")]
    MenuBarIcon(bool),
    SendAllKeys(bool),
    AlwaysOnTop(bool),
    /// Whether this computer is silent while a TV plays the stream.
    MuteOnTv(bool),
    SoundLag(TvSoundLag),
    OpenAtLaunch(bool),
    SoftwareDecoding(bool),
    Address(DeviceAddress),
    MqttBroker(String),
    DirectResolution(Option<Resolution>),
    VideoFrameRate(Way, Option<u32>),
    VideoBitrate(Way, Option<Bitrate>),
}

/// What the user did in the side window.
#[derive(Debug, Clone)]
pub enum Action {
    /// What the user picked in the menu of the computers.
    Go(Go),
    Press(Press),
    Paste(u64),
    StopPaste(u64),
    Change(Setting),
    ShowDisplay(ChosenDisplay),
    Audio(controls::Change),
    /// Fills the screen with the viewer, or gives it back its window.
    FillScreen(bool),
    /// Turns the unsaved "Hold the mouse" switch on or off.
    HoldMouse(bool),
    /// Changes which way to the target the user wants.
    Prefer(Preference),
    /// Has the connection on this way, which gave up, try again.
    Reconnect(Way),
    /// Looks for TVs, or only until none plays any more.
    LookForTvs(bool),
    /// Enters the PIN the TV of this request shows.
    EnterPin {
        request: PinRequest,
        pin: String,
    },
    /// Plays the stream on a TV that was found.
    PlayOnTv(Tv),
    /// Plays the test on a TV, in the place of the stream.
    TestTv(Tv),
    /// Has the test send its beeps that much sooner than their flashes.
    MoveBeep(SoundLag),
    /// Ends the stream on the TV.
    StopTv,
    ForgetTvs,
    /// Shows the Metrics tab, or no longer does.
    LookAtMetrics(bool),
    /// Asks for confirmation of a power action.
    Ask(Offer),
    /// Answers the confirmation of this ID.
    Answer {
        question: QuestionId,
        send: bool,
    },
}

impl WayState {
    /// Tells how the connection on `way` is doing from its `status`, whether it is in use, and
    /// what the user prefers.
    pub fn of(
        way: Way,
        status: &Status,
        in_use: bool,
        preference: Preference,
        asks_password: bool,
    ) -> Self {
        let state = |name| Self {
            name,
            problem: None,
            remedy: None,
        };
        let with_problem = |name, reason: &str| Self {
            problem: Some(sentence(reason)),
            ..state(name)
        };
        // After its own name, so a name in it stays as it is.
        let gave_up = |reason: String| Self {
            problem: Some(format!("{reason}.")),
            ..state("Disconnected")
        };
        if way == Way::Direct && preference == Preference::JetKvm {
            return state("Off");
        }
        if in_use {
            return state("In use");
        }
        match status {
            Status::Connected { .. } if way == Way::JetKvm => state("Ready"),
            Status::Connecting { failure: None } => state("Connecting"),
            Status::Connected { failure: None } => state("Waiting for a picture"),
            Status::Connecting {
                failure: Some(setback),
            } => with_problem(headline_after(setback), &setback.reason),
            Status::Connected {
                failure: Some(setback),
            } => with_problem("Waiting", &setback.reason),
            Status::Asking(_) => state("Waiting for you"),
            Status::Stopped { why, reconnect } => {
                let stopped = match why {
                    Why::Failed(reason) => with_problem("Disconnected", reason),
                    Why::NotPaired => gave_up("not paired yet".to_owned()),
                    Why::AnotherKey => gave_up("something else may answer there".to_owned()),
                    Why::Occupied { by } => gave_up(format!("{by} is connected")),
                    Why::Password { was_wrong } => {
                        with_problem("Locked", password_problem(*was_wrong))
                    }
                    Why::TakenOver { by: Some(by) } => gave_up(format!("{by} took over")),
                    Why::TakenOver { by: None } => gave_up("another viewer took over".to_owned()),
                };
                let label = match why {
                    Why::NotPaired => "Pair",
                    Why::Password { .. } => "Enter Password",
                    _ => "Reconnect",
                };
                Self {
                    // Some connections cannot go on, as they do not know which computer they mean.
                    remedy: reconnect.as_ref().map(|_| label),
                    ..stopped
                }
            }
            Status::PasswordRequired {
                reason: Some(reason),
                password: None,
            } => with_problem("Locked", reason),
            Status::PasswordRequired { .. } if asks_password => state("Locked"),
            Status::PasswordRequired { .. } => with_problem(
                "Locked",
                "choose JetKVM under Preferred to enter its password",
            ),
        }
    }
}

impl Snapshot {
    /// Returns what the user calls the computer, unless they know only its JetKVM.
    pub fn computer(&self) -> Option<&str> {
        let current = self.computers.current.as_ref()?;
        (!self.has_jetkvm || current.names_computer).then_some(&current.name)
    }
}

/// Returns the picture that the viewer shows, or why it shows none.
///
/// It follows from the `status` of the connection that it shows, what the device reports of its video in
/// `source`, and what came of the newest `picture` in this session, if any.
/// The viewer asks this with every picture that it draws.
pub fn presented(
    status: &Status,
    source: &VideoState,
    picture: Option<&Result<PictureReport, TooLarge>>,
) -> Result<PictureReport, Absence> {
    let absent = |headline, text: &str| {
        Err(Absence {
            headline,
            text: text.to_owned(),
        })
    };
    let after_failure = |headline, reason: &str| absent(headline, &sentence(reason));
    match status {
        Status::Connecting { failure: None } => absent("Connecting", "Waiting for an answer."),
        Status::Connecting {
            failure: Some(setback),
        } => after_failure(headline_after(setback), &setback.reason),
        Status::Asking(_) => absent("Connecting", "Waiting for your answer."),
        Status::Stopped { why, .. } => match why {
            Why::Failed(reason) => absent("Disconnected", &sentence(reason)),
            Why::NotPaired => absent(
                "Not paired",
                "To connect, it takes a code from the computer.",
            ),
            Why::AnotherKey => absent("Disconnected", "Something else may answer there."),
            Why::Occupied { by } => absent("Disconnected", &format!("{by} is connected.")),
            Why::Password { was_wrong } => after_failure("Locked", password_problem(*was_wrong)),
            Why::TakenOver { by: Some(by) } => absent("Disconnected", &format!("{by} took over.")),
            Why::TakenOver { by: None } => absent("Disconnected", "Another viewer took over."),
        },
        Status::PasswordRequired { .. } => absent("Locked", "The JetKVM requires a password."),
        Status::Connected { failure } => match (Absence::of(source), picture, failure) {
            (Some(absence), _, _) => Err(absence),
            (None, Some(Ok(picture)), _) => Ok(*picture),
            (None, Some(Err(too_large)), _) => {
                let reason = sentence(&too_large.to_string());
                let text = format!("{reason} Choose a lower resolution on the computer.");
                absent("No picture", &text)
            }
            (None, None, Some(setback)) => after_failure("Reconnecting", &setback.reason),
            (None, None, None) => absent("Connected", "Waiting for a picture."),
        },
    }
}

/// Says why the computer waits for its password, of which the last one `was_wrong` or was missing.
fn password_problem(was_wrong: bool) -> &'static str {
    if was_wrong {
        "the password did not work"
    } else {
        "the computer requires a password"
    }
}

/// Returns the headline while the viewer tries again after `failure`.
fn headline_after(failure: &Setback) -> &'static str {
    if failure.is_unanswered {
        NOT_REACHABLE
    } else {
        "Reconnecting"
    }
}

impl Picture {
    /// Names the picture of this `report` by the `path` it takes.
    pub fn of(path: Path, report: &PictureReport, source: &VideoState) -> Self {
        let FrameSize { width, height } = report.size;
        let size = match height {
            2160 => "4K".to_owned(),
            height => format!("{height}p"),
        };
        let rate = source.frame_rate().map(|rate| format!("{rate:.0}"));
        let hertz = rate
            .as_ref()
            .map_or_else(String::new, |rate| format!(", {rate} Hz"));
        let codec = report.codec.map_or("", |codec| match codec {
            VideoCodec::H264 => ", H.264",
            VideoCodec::H265 => ", H.265",
        });
        Self {
            name: match path.jetkvm {
                None | Some(Jetkvm::Beside(_)) => format!("{size} direct"),
                Some(Jetkvm::OnTheWay(Some(Cable::Hdmi))) => format!("{size} via HDMI"),
                Some(Jetkvm::OnTheWay(Some(Cable::Usb))) => format!("{size} via OS Services"),
                Some(Jetkvm::OnTheWay(None)) => format!("{size} via JetKVM"),
            },
            format: format!("{width} × {height}{hertz}{codec}"),
            rate,
        }
    }
}

/// Why the JetKVM's own numbers are missing, if `feed` says so.
pub fn device_problem(feed: &Feed) -> Option<String> {
    match feed {
        Feed::Waiting | Feed::Reading { .. } => None,
        Feed::MqttOff => Some("Needs MQTT, which is off in the JetKVM's settings.".into()),
        Feed::TlsUnsupported => Some("MQTT over TLS is not supported yet.".into()),
        Feed::Retrying(problem) | Feed::Stopped(problem) => Some(sentence(&problem.to_string())),
    }
}

/// A lowercase reason as a sentence.
pub fn sentence(reason: &str) -> String {
    let mut sentence = capitalized(reason);
    if !sentence.is_empty() && !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
}

/// A text with a capital at its start.
pub fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    let first = characters.next().into_iter();
    first
        .flat_map(char::to_uppercase)
        .chain(characters)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::path::{Flow, Link, Standby};
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::reach::Reach;
    use jetkvm_desktop_client::state::OsServices;
    use tokio::sync::oneshot;

    const CONNECTED: Status = Status::Connected { failure: None };

    fn report(width: u32, height: u32) -> PictureReport {
        PictureReport {
            codec: Some(VideoCodec::H265),
            backend: None,
            size: FrameSize { width, height },
            reach: Some(Reach::ALL),
            local_pointer: false,
            choice: None,
        }
    }

    fn source(source: &str, error: Option<&str>) -> VideoState {
        VideoState {
            ready: error.is_none(),
            fps: 59.94,
            source: source.into(),
            error: error.map(Into::into),
            ..VideoState::default()
        }
    }

    /// Returns the path to the viewer with this `jetkvm`.
    fn path(jetkvm: Option<Jetkvm>) -> Path {
        Path {
            jetkvm,
            link: Link::Connected {
                network: None,
                picture: Flow::Shown,
                tv: false,
            },
        }
    }

    /// The picture is named by its size and the way it takes.
    #[gtest]
    fn a_picture_names_its_way() {
        for (jetkvm, name) in [
            (None, "4K direct"),
            (Some(Jetkvm::Beside(Standby::Ready)), "4K direct"),
            (Some(Jetkvm::OnTheWay(Some(Cable::Hdmi))), "4K via HDMI"),
            (
                Some(Jetkvm::OnTheWay(Some(Cable::Usb))),
                "4K via OS Services",
            ),
            (Some(Jetkvm::OnTheWay(None)), "4K via JetKVM"),
        ] {
            let video = source("physical", None);
            expect_that!(
                Picture::of(path(jetkvm), &report(3840, 2160), &video),
                eq(&Picture {
                    name: name.into(),
                    format: "3840 × 2160, 60 Hz, H.265".into(),
                    rate: Some("60".into()),
                })
            );
        }
    }

    /// OS Services 1.0.0 itself does not say how many pictures a second its screen has, nor does a later
    /// one of a screen without a rate of its own, and the format then does without.
    #[gtest]
    fn a_picture_without_a_rate_names_none() {
        let guest = VideoState {
            fps: 0.0,
            ..source("guest", None)
        };
        let picture = Picture::of(path(None), &report(1920, 1080), &guest);
        expect_that!(picture.format, eq("1920 × 1080, H.265"));
        expect_that!(picture.rate, none());
    }

    /// What the user chose and what is in use win over how the connection is doing, and a way
    /// that is not ready says why.
    #[gtest]
    fn a_way_says_whether_it_is_ready() {
        use Preference::{Automatic, JetKvm};
        let refused = Status::Connecting {
            failure: Some(Setback {
                reason: "connection refused".into(),
                is_unanswered: true,
            }),
        };
        let broke = Status::Connecting {
            failure: Some("the connection broke".to_owned().into()),
        };
        let locked = Status::PasswordRequired {
            reason: Some("wrong password".into()),
            password: Some(oneshot::channel().0),
        };
        let locked_out = Status::PasswordRequired {
            reason: Some("too many failed attempts".into()),
            password: None,
        };
        for (way, status, in_use, preference, name, problem) in [
            (Way::Direct, &CONNECTED, true, Automatic, "In use", None),
            (Way::JetKvm, &CONNECTED, false, Automatic, "Ready", None),
            (Way::Direct, &refused, false, JetKvm, "Off", None),
            (
                Way::Direct,
                &refused,
                false,
                Automatic,
                "Not reachable",
                Some("Connection refused."),
            ),
            (
                Way::Direct,
                &broke,
                false,
                Automatic,
                "Reconnecting",
                Some("The connection broke."),
            ),
            (
                Way::JetKvm,
                &locked,
                false,
                Automatic,
                "Locked",
                Some("Choose JetKVM under Preferred to enter its password."),
            ),
            (
                Way::JetKvm,
                &locked_out,
                false,
                Automatic,
                "Locked",
                Some("Too many failed attempts."),
            ),
        ] {
            let expected = WayState {
                name,
                problem: problem.map(Into::into),
                remedy: None,
            };
            expect_that!(
                WayState::of(way, status, in_use, preference, false),
                eq(&expected),
                "{way:?} {status:?}"
            );
        }
        // While the viewer shows the question, nothing has to be chosen for it.
        let asked = WayState::of(Way::JetKvm, &locked, false, Automatic, true);
        expect_that!(asked.problem, none());
    }

    /// A way has a button only where that leads somewhere.
    #[gtest]
    fn a_way_that_cannot_go_on_has_no_button() {
        let remedy = |why, reconnect| {
            let stopped = Status::Stopped { why, reconnect };
            WayState::of(Way::Direct, &stopped, false, Preference::Automatic, false).remedy
        };
        let answer = || Some(tokio::sync::oneshot::channel().0);
        let failed = || Why::Failed("nobody can tell which computer it is".into());
        expect_that!(remedy(failed(), answer()), some(eq("Reconnect")));
        expect_that!(remedy(Why::NotPaired, answer()), some(eq("Pair")));
        expect_that!(
            remedy(Why::Password { was_wrong: true }, answer()),
            some(eq("Enter Password"))
        );
        expect_that!(remedy(failed(), None), none());
    }

    /// Only a JetKVM without a signal and a computer whose screen is off say that a mouse move may
    /// wake the target.
    #[gtest]
    fn only_a_target_that_sleeps_can_be_woken() {
        let jetkvm = VideoState {
            os_services: Some(OsServices::default()),
            ..source("guest", Some("the capture failed"))
        };
        for (source, wakes) in [
            (source("physical", None), false),
            (source("physical", Some("no_signal")), true),
            (source("physical", Some("out_of_range")), false),
            (source("guest", Some("the screen is off")), true),
            (jetkvm, false),
        ] {
            expect_that!(may_wake(&source), eq(wakes), "{source:?}");
        }
    }

    /// A picture drawn earlier never hides that there is none now.
    #[gtest]
    fn what_went_wrong_wins_over_the_last_picture() {
        let last = Ok(report(1920, 1080));
        let headline = |status: &Status, source: &VideoState, picture| {
            let absence = presented(status, source, picture).err();
            absence.map(|absence| format!("{}: {}", absence.headline, absence.text))
        };
        let live = source("physical", None);
        expect_that!(
            headline(
                &CONNECTED,
                &source("physical", Some("no_signal")),
                Some(&last)
            ),
            some(eq("No signal: A key or a mouse move may wake it."))
        );
        expect_that!(
            headline(&CONNECTED, &live, None),
            some(eq("Connected: Waiting for a picture."))
        );
        let too_large = Err(TooLarge {
            size: FrameSize {
                width: 10240,
                height: 1440,
            },
            most: 8192,
        });
        expect_that!(
            headline(&CONNECTED, &live, Some(&too_large)),
            some(eq(
                "No picture: The picture has 10240 × 1440 pixels, and at most 8192 × 8192 \
                 can be drawn here. Choose a lower resolution on the computer."
            ))
        );
        let taken = Status::Stopped {
            why: Why::Failed("another viewer took over".into()),
            reconnect: None,
        };
        expect_that!(
            headline(&taken, &live, Some(&last)),
            some(eq("Disconnected: Another viewer took over."))
        );
    }
}
