//! The way the picture takes from the computer to here, as far as the viewer knows it.

use jetkvm_desktop_client::network::{Network, Road};
use jetkvm_desktop_client::state::VideoState;

use super::snapshot::{Absence, Stream};
use crate::connection::{Status, Why};
use crate::ways::Way;

/// The way between the computer and this one, and what comes over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// Nothing is connected yet.
    Connecting { through_jetkvm: bool },
    /// The connection has ended, and the viewer does not try again by itself.
    Disconnected { through_jetkvm: bool },
    /// Straight from the computer.
    Direct {
        /// `None` until the session has found its way.
        network: Option<Network>,
        picture: Flow,
        /// The computer's JetKVM, if it has one.
        jetkvm: Option<Standby>,
    },
    ThroughJetkvm {
        network: Option<Network>,
        source: Source,
    },
}

/// What comes of the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Shown {
        on_tv: bool,
    },
    /// None has come yet, or none that can be shown.
    Waiting,
    /// The computer has none, as while its screen is off.
    Missing,
}

/// Where a JetKVM has the picture from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// It has not said so yet, or changes from the one to the other.
    Unknown(Flow),
    /// The JetKVM captures and encodes it.
    Hdmi(Flow),
    /// Nothing comes over the HDMI cable.
    NoSignal,
    /// OS Services on the computer does, and the JetKVM passes it on.
    Usb(Flow),
}

/// How a JetKVM is doing that is not on the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standby {
    Ready,
    /// It answers, or may still do so, but is not connected.
    NotReady,
    Offline,
}

/// Where a JetKVM stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    OnTheWay,
    Beside(Standby),
}

/// What the viewer knows, from which the path follows.
pub struct Known<'a> {
    /// The way whose state the viewer shows, and how its connection is doing.
    pub way: Way,
    pub status: &'a Status,
    /// How the connection to the JetKVM is doing, if the computer is known to have one.
    pub jetkvm: Option<&'a Status>,
    /// What the device reports of its video.
    pub source: &'a VideoState,
    /// What the viewer shows.
    pub stream: &'a Stream,
    pub network: Option<Network>,
    /// Whether a TV plays the picture.
    pub on_tv: bool,
}

impl Path {
    pub fn of(known: &Known<'_>) -> Self {
        let Known {
            way,
            jetkvm,
            source,
            network,
            on_tv,
            ..
        } = *known;
        // The one way to a computer without a JetKVM has the name of the JetKVM's.
        let through_jetkvm = way == Way::JetKvm && jetkvm.is_some();
        match known.status {
            Status::Connected { .. } => {}
            Status::Stopped { why, .. } if !matches!(why, Why::NotPaired) => {
                return Self::Disconnected { through_jetkvm };
            }
            Status::Connecting { .. }
            | Status::Asking(_)
            | Status::Stopped { .. }
            | Status::PasswordRequired { .. } => return Self::Connecting { through_jetkvm },
        }
        let picture = match known.stream {
            Stream::Picture(_) => Flow::Shown { on_tv },
            Stream::Absent(_) if Absence::of(source).is_some() => Flow::Missing,
            Stream::Absent(_) => Flow::Waiting,
        };
        if through_jetkvm {
            Self::ThroughJetkvm {
                network,
                source: Source::of(source, picture),
            }
        } else {
            Self::Direct {
                network,
                picture,
                jetkvm: jetkvm.map(Standby::of),
            }
        }
    }

    pub fn jetkvm(self) -> Option<Place> {
        match self {
            Self::Connecting { through_jetkvm } | Self::Disconnected { through_jetkvm } => {
                through_jetkvm.then_some(Place::OnTheWay)
            }
            Self::Direct { jetkvm, .. } => jetkvm.map(Place::Beside),
            Self::ThroughJetkvm { .. } => Some(Place::OnTheWay),
        }
    }

    pub fn network(self) -> Option<Network> {
        match self {
            Self::Connecting { .. } | Self::Disconnected { .. } => None,
            Self::Direct { network, .. } | Self::ThroughJetkvm { network, .. } => network,
        }
    }

    /// What comes of the picture, or `None` without a connection.
    pub fn picture(self) -> Option<Flow> {
        match self {
            Self::Connecting { .. } | Self::Disconnected { .. } => None,
            Self::Direct { picture, .. } => Some(picture),
            Self::ThroughJetkvm { source, .. } => Some(source.picture()),
        }
    }

    pub fn is_shown(self) -> bool {
        matches!(self.picture(), Some(Flow::Shown { .. }))
    }

    pub fn is_on_tv(self) -> bool {
        matches!(self.picture(), Some(Flow::Shown { on_tv: true }))
    }

    /// Whether OS Services on the computer has to encode the picture, also while there is none.
    pub fn computer_encodes(self) -> bool {
        matches!(self, Self::Direct { .. }) || self.is_passed_on()
    }

    /// Whether the JetKVM has to encode the picture, also while there is none.
    pub fn jetkvm_encodes(self) -> bool {
        matches!(
            self,
            Self::ThroughJetkvm {
                source: Source::Hdmi(_) | Source::NoSignal,
                ..
            }
        )
    }

    /// Whether the JetKVM passes the picture on, and does not say how long that takes.
    pub fn is_passed_on(self) -> bool {
        matches!(
            self,
            Self::ThroughJetkvm {
                source: Source::Usb(_),
                ..
            }
        )
    }

    /// The path in a sentence, for who cannot see it, from the computer of this name.
    pub fn tell(self, computer: &str) -> String {
        const HERE: &str = if cfg!(target_os = "macos") {
            "this Mac"
        } else {
            "this computer"
        };
        let what = match self {
            Self::Connecting { .. } => return format!("Connecting to {computer}"),
            Self::Disconnected { .. } => return format!("Disconnected from {computer}"),
            _ if self.is_shown() => "Picture",
            _ => "Connection without a picture",
        };
        let network = match self.network() {
            Some(Network::Local) => " over the local network",
            Some(Network::Tailscale(None)) => " over Tailscale",
            Some(Network::Tailscale(Some(Road::Local))) => " over Tailscale in the local network",
            Some(Network::Tailscale(Some(Road::Internet))) => {
                " over Tailscale through the internet"
            }
            Some(Network::Tailscale(Some(Road::Relay))) => " over Tailscale through a relay",
            Some(Network::Other) | None => "",
        };
        let through = match self {
            Self::ThroughJetkvm { source, .. } => match source.cable() {
                Some(cable) => format!(" over {cable} to the JetKVM, and"),
                None => " to the JetKVM, and".to_owned(),
            },
            _ => String::new(),
        };
        let tv = if self.is_on_tv() { " and a TV" } else { "" };
        let beside = match self.jetkvm() {
            Some(Place::Beside(Standby::Ready)) => ". The JetKVM stands by",
            Some(Place::Beside(Standby::NotReady)) => ". The JetKVM is not connected",
            Some(Place::Beside(Standby::Offline)) => ". The JetKVM is offline",
            Some(Place::OnTheWay) | None => "",
        };
        format!("{what} from {computer}{through}{network} to {HERE}{tv}{beside}")
    }
}

impl Source {
    fn of(state: &VideoState, picture: Flow) -> Self {
        match state.source.as_str() {
            "guest" => Self::Usb(picture),
            // A JetKVM that has not reported yet names no source, as one does that has only HDMI.
            "" if *state == VideoState::default() => Self::Unknown(picture),
            source if source.starts_with("switching") => Self::Unknown(picture),
            _ if state.error.as_deref() == Some("no_signal") => Self::NoSignal,
            _ => Self::Hdmi(picture),
        }
    }

    fn picture(self) -> Flow {
        match self {
            Self::Unknown(picture) | Self::Hdmi(picture) | Self::Usb(picture) => picture,
            Self::NoSignal => Flow::Missing,
        }
    }

    /// What the cable from the computer is called, once that is known.
    pub fn cable(self) -> Option<&'static str> {
        match self {
            Self::Unknown(_) => None,
            Self::Hdmi(_) | Self::NoSignal => Some("HDMI"),
            Self::Usb(_) => Some("USB"),
        }
    }
}

impl Standby {
    fn of(status: &Status) -> Self {
        match status {
            Status::Connected { .. } => Self::Ready,
            // It is tried again and again.
            Status::Connecting { failure: Some(_) } => Self::Offline,
            Status::Connecting { failure: None }
            | Status::Asking(_)
            | Status::Stopped { .. }
            | Status::PasswordRequired { .. } => Self::NotReady,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side::snapshot::Picture;
    use googletest::prelude::*;

    const CONNECTED: Status = Status::Connected { failure: None };
    const CONNECTING: Status = Status::Connecting { failure: None };
    const LAN: Option<Network> = Some(Network::Local);

    fn source(name: &str, error: Option<&str>) -> VideoState {
        VideoState {
            ready: error.is_none(),
            source: name.into(),
            error: error.map(Into::into),
            ..VideoState::default()
        }
    }

    fn stream(is_shown: bool) -> Stream {
        if is_shown {
            Stream::Picture(Picture {
                name: String::new(),
                format: String::new(),
            })
        } else {
            Stream::Absent(Absence {
                headline: "",
                text: String::new(),
            })
        }
    }

    fn stopped(why: Why) -> Status {
        Status::Stopped {
            why,
            reconnect: None,
        }
    }

    /// The way in use, what the device says of its video and what the viewer shows give the path, with no
    /// more in it than they say.
    #[gtest]
    fn a_connection_takes_the_way_in_use() {
        const SHOWN: Flow = Flow::Shown { on_tv: false };
        let path = |way, jetkvm, source: &VideoState, is_shown| {
            Path::of(&Known {
                way,
                status: &CONNECTED,
                jetkvm,
                source,
                stream: &stream(is_shown),
                network: LAN,
                on_tv: false,
            })
        };
        let has_jetkvm = Some(&CONNECTED);
        for (way, jetkvm, source, picture, standby) in [
            (
                Way::Direct,
                has_jetkvm,
                source("guest", None),
                SHOWN,
                Some(Standby::Ready),
            ),
            // The one way to a computer that has no JetKVM
            (Way::JetKvm, None, source("guest", None), SHOWN, None),
            (
                Way::JetKvm,
                None,
                source("guest", Some("the screen is off")),
                Flow::Missing,
                None,
            ),
        ] {
            let direct = Path::Direct {
                network: LAN,
                picture,
                jetkvm: standby,
            };
            expect_that!(path(way, jetkvm, &source, picture == SHOWN), eq(direct));
        }
        for (state, expected) in [
            (source("physical", None), Source::Hdmi(SHOWN)),
            (source("guest", None), Source::Usb(SHOWN)),
            (source("physical", Some("no_signal")), Source::NoSignal),
            (
                source("physical", Some("out_of_range")),
                Source::Hdmi(Flow::Missing),
            ),
            // Before the first report, and between two sources
            (VideoState::default(), Source::Unknown(Flow::Waiting)),
            (source("switching_to_guest", None), Source::Unknown(SHOWN)),
        ] {
            let through = Path::ThroughJetkvm {
                network: LAN,
                source: expected,
            };
            let is_shown = expected.picture() == SHOWN;
            expect_that!(path(Way::JetKvm, has_jetkvm, &state, is_shown), eq(through));
        }
    }

    /// Without a connection, the path has nothing of the one before, and it tells one that may still come
    /// about from one that has ended.
    #[gtest]
    fn without_a_connection_nothing_is_known() {
        let locked = Status::PasswordRequired {
            reason: None,
            password: None,
        };
        for (status, has_ended) in [
            (CONNECTING, false),
            (locked, false),
            (stopped(Why::NotPaired), false),
            (stopped(Why::Failed("connection refused".into())), true),
            (stopped(Why::TakenOver { by: None }), true),
        ] {
            for (jetkvm, through_jetkvm) in [(Some(&CONNECTING), true), (None, false)] {
                let path = Path::of(&Known {
                    way: Way::JetKvm,
                    status: &status,
                    jetkvm,
                    source: &source("physical", None),
                    stream: &stream(true),
                    network: LAN,
                    on_tv: true,
                });
                let expected = if has_ended {
                    Path::Disconnected { through_jetkvm }
                } else {
                    Path::Connecting { through_jetkvm }
                };
                expect_that!(path, eq(expected), "{status:?}");
            }
        }
    }

    /// A JetKVM beside the way is offline only once it did not answer.
    #[gtest]
    fn a_jetkvm_that_stands_by_is_connected() {
        let refused = Status::Connecting {
            failure: Some("connection refused".into()),
        };
        for (status, standby) in [
            (CONNECTED, Standby::Ready),
            (CONNECTING, Standby::NotReady),
            (stopped(Why::TakenOver { by: None }), Standby::NotReady),
            (refused, Standby::Offline),
        ] {
            expect_that!(Standby::of(&status), eq(standby), "{status:?}");
        }
    }

    #[gtest]
    fn a_path_can_be_told() {
        let here = if cfg!(target_os = "macos") {
            "this Mac"
        } else {
            "this computer"
        };
        let direct = Path::Direct {
            network: Some(Network::Tailscale(Some(Road::Relay))),
            picture: Flow::Shown { on_tv: true },
            jetkvm: Some(Standby::Ready),
        };
        let dark = Path::ThroughJetkvm {
            network: LAN,
            source: Source::NoSignal,
        };
        let ended = Path::Disconnected {
            through_jetkvm: true,
        };
        for (path, sentence) in [
            (
                direct,
                format!(
                    "Picture from office over Tailscale through a relay to {here} and a TV. \
                     The JetKVM stands by"
                ),
            ),
            (
                dark,
                format!(
                    "Connection without a picture from office over HDMI to the JetKVM, and over \
                     the local network to {here}"
                ),
            ),
            (ended, "Disconnected from office".to_owned()),
        ] {
            expect_that!(path.tell("office"), eq(&sentence));
        }
    }
}
