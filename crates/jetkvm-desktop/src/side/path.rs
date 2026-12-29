//! The way the picture takes from the computer to here, as far as the viewer knows it.

use jetkvm_desktop_client::network::{Network, Road};
use jetkvm_desktop_client::state::VideoState;

use super::snapshot::Absence;
use crate::connection::Status;

/// What is between the computer and this one, and what comes over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Path {
    /// The computer's JetKVM, if it has one.
    pub jetkvm: Option<Jetkvm>,
    pub link: Link,
}

/// Where a JetKVM stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jetkvm {
    /// Between the computer and this one, with the cable that the picture comes over, once that is known.
    OnTheWay(Option<Cable>),
    Beside(Standby),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cable {
    /// The JetKVM captures the picture and encodes it.
    Hdmi,
    /// OS Services on the computer does, and the JetKVM passes it on.
    Usb,
}

/// How a JetKVM is doing that is not on the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standby {
    Ready,
    /// It is not connected, for another reason than that it does not answer.
    NotReady,
    Offline,
}

/// How this computer is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// No session is in use yet.
    Connecting,
    /// None is, and the viewer does not try again by itself.
    Disconnected,
    /// A session is in use.
    Connected {
        /// `None` until that is known.
        network: Option<Network>,
        picture: Flow,
        /// Whether a TV plays the picture too.
        tv: bool,
    },
}

/// What comes of the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Shown,
    /// None has come yet, or none that can be shown.
    Waiting,
    /// The computer has none, as while its screen is off.
    Missing,
}

/// Who encodes the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    Computer,
    Jetkvm,
}

impl Path {
    /// Returns the path while no session is in use, from how the connections are doing that the user wants.
    pub fn without_session<'a>(
        has_jetkvm: bool,
        mut connections: impl Iterator<Item = &'a Status>,
    ) -> Self {
        let have_stopped = connections.all(|status| matches!(status, Status::Stopped { .. }));
        Self {
            jetkvm: has_jetkvm.then_some(Jetkvm::OnTheWay(None)),
            link: if have_stopped {
                Link::Disconnected
            } else {
                Link::Connecting
            },
        }
    }

    pub fn is_shown(self) -> bool {
        let Link::Connected { picture, .. } = self.link else {
            return false;
        };
        picture == Flow::Shown
    }

    /// Returns who has to encode the picture, also while there is none, once that is known.
    pub fn encoder(self) -> Option<Encoder> {
        match (self.link, self.jetkvm) {
            (Link::Connecting | Link::Disconnected, _) | (_, Some(Jetkvm::OnTheWay(None))) => None,
            (_, Some(Jetkvm::OnTheWay(Some(Cable::Hdmi)))) => Some(Encoder::Jetkvm),
            (_, Some(Jetkvm::OnTheWay(Some(Cable::Usb)) | Jetkvm::Beside(_)) | None) => {
                Some(Encoder::Computer)
            }
        }
    }

    /// The path in a sentence, for who cannot see it, from the computer of this name.
    pub fn tell(self, computer: &str) -> String {
        const HERE: &str = if cfg!(target_os = "macos") {
            "this Mac"
        } else {
            "this computer"
        };
        let (network, picture, tv) = match self.link {
            Link::Connecting => return format!("Connecting to {computer}"),
            Link::Disconnected => return format!("Disconnected from {computer}"),
            Link::Connected {
                network,
                picture,
                tv,
            } => (network, picture, tv),
        };
        let what = match picture {
            Flow::Shown => "Picture",
            Flow::Waiting | Flow::Missing => "Connection without a picture",
        };
        let (through, beside) = match self.jetkvm {
            Some(Jetkvm::OnTheWay(Some(Cable::Hdmi))) => (" over HDMI to the JetKVM, and", ""),
            Some(Jetkvm::OnTheWay(Some(Cable::Usb))) => (" over USB to the JetKVM, and", ""),
            Some(Jetkvm::OnTheWay(None)) => (" to the JetKVM, and", ""),
            Some(Jetkvm::Beside(Standby::Ready)) => ("", ". The JetKVM stands by"),
            Some(Jetkvm::Beside(Standby::NotReady)) => ("", ". The JetKVM is not connected"),
            Some(Jetkvm::Beside(Standby::Offline)) => ("", ". The JetKVM is offline"),
            None => ("", ""),
        };
        let network = match network {
            Some(Network::Local) => " over the local network",
            Some(Network::Tailscale(None)) => " over Tailscale",
            Some(Network::Tailscale(Some(Road::Local))) => " over Tailscale in the local network",
            Some(Network::Tailscale(Some(Road::Internet))) => {
                " over Tailscale through the internet"
            }
            Some(Network::Tailscale(Some(Road::Relay))) => " over Tailscale through a relay",
            Some(Network::Other) | None => "",
        };
        let tv = if tv { " and a TV" } else { "" };
        format!("{what} from {computer}{through}{network} to {HERE}{tv}{beside}")
    }
}

impl Cable {
    /// Returns the cable that the picture of a JetKVM comes over, from what that reports of its `video` and
    /// whether a picture `has_come` since it reports this source.
    ///
    /// Before, the one on the screen can be from another source.
    pub fn of(video: &VideoState, has_come: bool) -> Option<Self> {
        if !has_come && Absence::of(video).is_none() {
            return None;
        }
        match video.source.as_str() {
            "physical" => Some(Self::Hdmi),
            "guest" => Some(Self::Usb),
            _ => None,
        }
    }
}

impl Standby {
    /// Tells how a JetKVM is doing from the `status` of its connection.
    pub fn of(status: &Status) -> Self {
        match status {
            Status::Connected { .. } => Self::Ready,
            Status::Connecting {
                failure: Some(setback),
            } if setback.is_unanswered => Self::Offline,
            Status::Connecting { .. }
            | Status::Asking(_)
            | Status::Stopped { .. }
            | Status::PasswordRequired { .. } => Self::NotReady,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::{Setback, Why};
    use crate::measure::{self, Meter, Timing};
    use googletest::prelude::*;
    use std::time::{Duration, Instant};

    const CONNECTED: Status = Status::Connected { failure: None };
    const CONNECTING: Status = Status::Connecting { failure: None };

    fn stopped() -> Status {
        Status::Stopped {
            why: Why::TakenOver { by: None },
            reconnect: None,
        }
    }

    /// A JetKVM that is connected already is no way before it is in use, and only once every connection has
    /// given up is there none to wait for.
    #[gtest]
    fn nothing_is_connected_without_a_session() {
        for (statuses, link) in [
            // The direct one has its head start.
            (vec![CONNECTED, CONNECTING], Link::Connecting),
            (vec![stopped(), CONNECTING], Link::Connecting),
            (vec![CONNECTING], Link::Connecting),
            (vec![stopped()], Link::Disconnected),
            (vec![stopped(), stopped()], Link::Disconnected),
        ] {
            let path = Path::without_session(true, statuses.iter());
            let jetkvm = Some(Jetkvm::OnTheWay(None));
            expect_that!(path, eq(Path { jetkvm, link }), "{statuses:?}");
            expect_that!(path.encoder(), none());
        }
    }

    /// The picture on the screen stays of the source before until one of the new source has come, and a
    /// source that nobody knows is none.
    #[gtest]
    fn a_cable_is_known_by_its_first_picture() {
        let video = |source: &str, error: Option<&str>| VideoState {
            ready: error.is_none(),
            source: source.into(),
            error: error.map(Into::into),
            ..VideoState::default()
        };
        let picture = |received| Timing {
            received,
            encode: None,
            complete: Duration::ZERO,
            handed_out: Duration::ZERO,
            submitted: Duration::ZERO,
        };
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut meter = Meter::begin(start);
        let mut shown = VideoState::default();
        // As the window does with each report of the device
        let mut report = |meter: &mut Meter, next: VideoState, at| {
            if measure::ends(&shown, &next) {
                *meter = Meter::begin(at);
            }
            shown = next;
            Cable::of(&shown, meter.has_shown())
        };
        let hdmi = video("physical", None);
        expect_that!(report(&mut meter, hdmi.clone(), start), none());
        expect_that!(meter.record(picture(start)), eq(true));
        let known = report(&mut meter, hdmi, after(1));
        expect_that!(known, some(eq(Cable::Hdmi)));

        // The last ones of HDMI come while it changes, and are drawn after it has.
        let changing = video("switching_to_guest", Some("starting"));
        report(&mut meter, changing, after(2));
        meter.record(picture(after(2)));
        let usb = video("guest", None);
        expect_that!(report(&mut meter, usb.clone(), after(3)), none());
        expect_that!(meter.record(picture(after(2))), eq(false));
        expect_that!(report(&mut meter, usb.clone(), after(4)), none());
        expect_that!(meter.record(picture(after(4))), eq(true));
        expect_that!(report(&mut meter, usb, after(5)), some(eq(Cable::Usb)));

        for (state, cable) in [
            (video("dvi", None), None),
            (video("", None), None),
            (video("physical", Some("no_signal")), Some(Cable::Hdmi)),
        ] {
            expect_that!(Cable::of(&state, true), eq(cable), "{state:?}");
        }
        let dark = video("physical", Some("no_signal"));
        expect_that!(Cable::of(&dark, false), some(eq(Cable::Hdmi)));
    }

    /// A JetKVM is offline only once it did not answer.
    #[gtest]
    fn a_jetkvm_that_answers_is_not_offline() {
        let failed = |is_unanswered| Status::Connecting {
            failure: Some(Setback {
                reason: "the connection failed".into(),
                is_unanswered,
            }),
        };
        for (status, standby) in [
            (CONNECTED, Standby::Ready),
            (CONNECTING, Standby::NotReady),
            (stopped(), Standby::NotReady),
            (failed(false), Standby::NotReady),
            (failed(true), Standby::Offline),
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
        let connected = |jetkvm, network, picture, tv| Path {
            jetkvm: Some(jetkvm),
            link: Link::Connected {
                network: Some(network),
                picture,
                tv,
            },
        };
        let relay = Network::Tailscale(Some(Road::Relay));
        for (path, sentence) in [
            (
                connected(Jetkvm::Beside(Standby::Ready), relay, Flow::Shown, true),
                format!(
                    "Picture from office over Tailscale through a relay to {here} and a TV. \
                     The JetKVM stands by"
                ),
            ),
            (
                connected(
                    Jetkvm::OnTheWay(Some(Cable::Hdmi)),
                    Network::Local,
                    Flow::Missing,
                    false,
                ),
                format!(
                    "Connection without a picture from office over HDMI to the JetKVM, and over \
                     the local network to {here}"
                ),
            ),
            (
                Path {
                    jetkvm: None,
                    link: Link::Disconnected,
                },
                "Disconnected from office".to_owned(),
            ),
        ] {
            expect_that!(path.tell("office"), eq(&sentence));
        }
    }
}
