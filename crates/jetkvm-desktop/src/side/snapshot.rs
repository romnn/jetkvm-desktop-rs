//! What crosses between the thread that owns the windows and the one that draws the side
//! window.

use jetkvm_desktop_cast::{PinRequest, Tv};
use jetkvm_desktop_client::guest::VideoRate;
use jetkvm_desktop_client::power::Offer;
use jetkvm_desktop_client::session::VideoCodec;
use jetkvm_desktop_client::state::VideoState;
use jetkvm_desktop_client::system_state::Feed;
use jetkvm_desktop_video::{FrameSize, Scaling};

use super::history::History;
use crate::audio::AudioStatus;
use crate::connection::Status;
use crate::guest::Services;
use crate::machine::{Controls, QuestionId};
use crate::pipeline::PictureReport;
use crate::tv;

/// Everything the side window shows, as of one moment.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub history: History,
    pub stream: Stream,
    pub machine: Controls,
    /// `None` without a session.
    pub services: Option<Services>,
    /// The rate the device asks OS Services for, where the device has that setting.
    pub video_rate: Option<VideoRate>,
    pub audio: Option<AudioStatus>,
    pub scaling: Scaling,
    /// The backend that decodes, once it decoded a picture.
    pub decoder: Option<&'static str>,
    /// The device's address.
    pub address: String,
    /// Why the JetKVM's own numbers are missing, if they are.
    pub device_problem: Option<String>,
    /// Whether the side window stays on top, or `None` where the platform has no such thing.
    pub on_top: Option<bool>,
    /// Whether the switch for streaming to TVs is on.
    pub tv_on: bool,
    pub tv: tv::State,
    /// Why the TVs the user wanted to forget are still paired, if they are.
    pub tvs_unforgotten: Option<String>,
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
    /// Whether the JetKVM captures it from HDMI, rather than OS Services on the target.
    pub from_hdmi: bool,
    /// Its size and source in short, such as `4K via OS Services`.
    pub name: String,
    /// Its size, rate and codec.
    pub format: String,
}

/// Why there is no picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Absence {
    pub headline: &'static str,
    pub text: String,
}

/// What the user did in the side window.
#[derive(Debug, Clone)]
pub enum Action {
    Scale(Scaling),
    SetVideoRate(VideoRate),
    SetMuted(bool),
    KeepOnTop(bool),
    StreamToTvs(bool),
    /// Enters the PIN the TV of this request shows.
    EnterPin {
        request: PinRequest,
        pin: String,
    },
    /// Plays the stream on a TV that was found.
    PlayOnTv(Tv),
    /// Ends the stream on the TV.
    StopTv,
    ForgetTvs,
    /// Asks for confirmation of a power action.
    Ask(Offer),
    /// Answers the confirmation of this ID.
    Answer {
        question: QuestionId,
        send: bool,
    },
}

impl Stream {
    /// Tells what the viewer shows from the connection's `status`, what the device reports of
    /// its video in `source`, and the `picture` drawn last in this session, if any.
    pub fn of(status: &Status, source: &VideoState, picture: Option<&PictureReport>) -> Self {
        let absent = |headline, text: &str| {
            Self::Absent(Absence {
                headline,
                text: text.to_owned(),
            })
        };
        match status {
            Status::Connecting => absent("Connecting", "Waiting for the JetKVM."),
            Status::Retrying { reason, .. } => absent("Reconnecting", &sentence(reason)),
            Status::Stopped { reason, .. } => absent("Disconnected", &sentence(reason)),
            Status::PasswordRequired { .. } => absent("Locked", "The JetKVM requires a password."),
            Status::Connected => match (source.error.as_deref(), picture) {
                (Some("no_signal"), _) => absent("No signal", "The target is not sending video."),
                (Some(error), _) if !source.ready => {
                    absent("No picture", &sentence(&error.replace('_', " ")))
                }
                (_, None) => absent("Connected", "Waiting for the first picture."),
                (_, Some(picture)) => Self::Picture(Picture::of(picture, source)),
            },
        }
    }
}

impl Picture {
    fn of(report: &PictureReport, source: &VideoState) -> Self {
        let FrameSize { width, height } = report.size;
        let from_hdmi = source.source != "guest";
        let size = match height {
            2160 => "4K".to_owned(),
            height => format!("{height}p"),
        };
        let codec = report.codec.map_or("", |codec| match codec {
            VideoCodec::H264 => ", H.264",
            VideoCodec::H265 => ", H.265",
        });
        Self {
            from_hdmi,
            name: format!(
                "{size} via {}",
                if from_hdmi { "HDMI" } else { "OS Services" }
            ),
            format: format!("{width} × {height}, {:.0} Hz{codec}", source.fps),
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
fn sentence(reason: &str) -> String {
    let mut characters = reason.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    let mut sentence: String = first.to_uppercase().chain(characters).collect();
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reach::Reach;
    use googletest::prelude::*;

    fn report(width: u32, height: u32) -> PictureReport {
        PictureReport {
            codec: Some(VideoCodec::H265),
            backend: None,
            size: FrameSize { width, height },
            reach: Reach::ALL,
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

    /// The picture is named by its size and who captures it.
    #[gtest]
    fn a_picture_names_its_source() {
        let hdmi = source("physical", None);
        expect_that!(
            Stream::of(&Status::Connected, &hdmi, Some(&report(1920, 1080))),
            eq(&Stream::Picture(Picture {
                from_hdmi: true,
                name: "1080p via HDMI".into(),
                format: "1920 × 1080, 60 Hz, H.265".into(),
            }))
        );
        let guest = source("guest", None);
        expect_that!(
            Stream::of(&Status::Connected, &guest, Some(&report(3840, 2160))),
            matches_pattern!(Stream::Picture(field!(
                Picture.name,
                eq("4K via OS Services")
            )))
        );
    }

    /// A picture drawn earlier never hides that there is none now.
    #[gtest]
    fn what_went_wrong_wins_over_the_last_picture() {
        let last = report(1920, 1080);
        let headline = |status: &Status, source: &VideoState, picture| match Stream::of(
            status, source, picture,
        ) {
            Stream::Absent(absence) => format!("{}: {}", absence.headline, absence.text),
            Stream::Picture(picture) => picture.name,
        };
        let live = source("physical", None);
        expect_that!(
            headline(
                &Status::Connected,
                &source("physical", Some("no_signal")),
                Some(&last)
            ),
            eq("No signal: The target is not sending video.")
        );
        expect_that!(
            headline(&Status::Connected, &live, None),
            eq("Connected: Waiting for the first picture.")
        );
        let taken = Status::Stopped {
            reason: "another client took over the device".into(),
            reconnect: None,
        };
        expect_that!(
            headline(&taken, &live, Some(&last)),
            eq("Disconnected: Another client took over the device.")
        );
    }
}
