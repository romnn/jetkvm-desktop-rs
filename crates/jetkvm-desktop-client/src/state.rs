//! The state the device reports on its own: what it shows, what OS Services offers and what its
//! power extension reads.

use std::time::Instant;

use serde::Deserialize;
use serde_json::Value;

use crate::display::GuestDisplay;
use crate::guest::VideoRate;
use crate::power::{GuestPower, Reading};

/// What the device last reported in a session, each part as of its newest notification.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceState {
    /// The video source and the OS Services features, from `videoInputState`.
    pub video: VideoState,
    /// Since when a picture is available again, or none is; `None` until the device first lost one.
    pub video_since: Option<Instant>,
    /// The power extension's reading, from `atxState` or `dcState`; `None` until the
    /// extension reports.
    pub power: Option<Reading>,
    /// The rate of the target's video, from `osServicesSettings`; `None` until it was read or
    /// changed.
    pub video_rate: Option<VideoRate>,
}

impl DeviceState {
    /// Takes the notification `method` with its `params`, and returns whether it changed
    /// anything, which one the client has no use for never does.
    ///
    /// # Errors
    ///
    /// Returns the parse error when the payload does not have the expected shape, which changes
    /// nothing.
    pub(crate) fn apply(&mut self, method: &str, params: Value) -> Result<bool, serde_json::Error> {
        #[derive(Deserialize)]
        struct SettingsChange {
            settings: Value,
        }
        Ok(match method {
            "videoInputState" => {
                let video = VideoState::parse(params)?;
                let was_ready = self.video.ready;
                if video.ready != was_ready && (was_ready || self.video_since.is_some()) {
                    self.video_since = Some(Instant::now());
                }
                replace(&mut self.video, video)
            }
            "osServicesSettings" => {
                let SettingsChange { settings } = serde_json::from_value(params)?;
                replace(
                    &mut self.video_rate,
                    Some(VideoRate::from_settings(settings)?),
                )
            }
            _ => match Reading::from_event(method, params) {
                Some(reading) => replace(&mut self.power, Some(reading?)),
                None => false,
            },
        })
    }
}

/// Puts `new` in place of `current`, and returns whether they differed.
fn replace<T: PartialEq>(current: &mut T, new: T) -> bool {
    let changed = *current != new;
    *current = new;
    changed
}

/// The video source and the OS Services features of the target.
///
/// Fields the device leaves out take their default values.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoState {
    /// Whether a picture is available.
    pub ready: bool,
    /// The picture's width in pixels, `0` while there is none.
    pub width: u32,
    /// The picture's height in pixels, `0` while there is none.
    pub height: u32,
    /// The source frame rate, `0` when the device names none, as OS Services 1.0.0 itself does.
    pub fps: f64,
    /// Where the picture comes from: `physical` for HDMI capture, `guest` for OS Services,
    /// or a `switching_to_*` state between the two.
    pub source: String,
    /// Why there is no picture, such as `no_signal`.
    pub error: Option<String>,
    /// The state of OS Services, when the device has it.
    pub os_services: Option<OsServices>,
    /// What the target's clipboard allows, while OS Services offers it.
    pub guest_clipboard: Option<GuestClipboard>,
    /// Whether the computer is still at the sign-in screen.
    pub before_sign_in: bool,
    /// Whether OS Services allows sound on a direct connection, if it reports that setting.
    pub guest_sound_allowed: Option<bool>,
    /// Whether OS Services allows the viewer's microphone on a direct connection.
    pub guest_microphone_allowed: Option<bool>,
    /// Whether a JetKVM offers a terminal on the target.
    pub guest_terminal: bool,
    /// Whether OS Services itself offers a terminal, whose output waits for the viewer's credit.
    pub guest_credit_terminal: bool,
    /// The power controls that OS Services allows over a direct connection.
    pub guest_power: Option<GuestPower>,
    /// What the target accepts as files, while OS Services offers it.
    pub guest_file: Option<GuestFile>,
    /// The target's operating system, from the system report or the older clipboard report.
    pub guest_system: GuestOs,
    /// Which input OS Services takes from a viewer connected straight to it, which is none until it
    /// says so; `None` from a JetKVM too, which always takes all.
    pub guest_input: Option<GuestInput>,
    /// The displays OS Services offers after a direct viewer asks for one.
    /// A JetKVM or an older version of OS Services leaves the list empty.
    pub guest_displays: Vec<GuestDisplay>,
}

/// The state of OS Services on the target.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsServices {
    /// Whether OS Services is switched on in the device's settings.
    pub enabled: bool,
    /// Whether the device has clipboard sharing enabled, when reported.
    pub clipboard: Option<bool>,
    /// Whether the target's service is connected.
    pub connected: bool,
    /// Whether the target's user still has to allow this device, by `fingerprint`.
    pub approval_pending: bool,
    /// The device's fingerprint, which the target's user compares before allowing it.
    pub fingerprint: String,
    /// The target's service, once it has introduced itself.
    pub sender: Option<Sender>,
}

/// The service on the target.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Sender {
    /// Its version.
    pub version: String,
}

/// Which shortcuts the target understands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestOs {
    /// Windows uses the ordinary clipboard for Shift+Insert.
    Windows,
    /// A Mac pastes with Command+V.
    MacOs,
    /// A Linux terminal can paste the primary selection.
    Linux,
    /// Older senders can omit the operating system.
    #[default]
    #[serde(other)]
    Unknown,
}

/// What the target's clipboard allows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct GuestClipboard {
    /// The system that receives the keystrokes.
    pub os: GuestOs,
    /// Whether the clipboard can be read.
    pub read: bool,
    /// Whether the clipboard can be written.
    pub write: bool,
    /// Whether every write also sets the primary selection.
    pub primary: bool,
    /// Whether a direct connection takes long and formatted texts on a channel of their own.
    #[serde(rename = "longText")]
    pub long_text: bool,
}

/// Which file transfers the target allows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct GuestFile {
    /// Whether files can be dropped onto the target.
    pub receive: bool,
    /// Whether a direct connection can bring back files copied on the computer.
    pub send: bool,
}

/// Which input OS Services takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GuestInput {
    /// Whether it types what the viewer does.
    pub keyboard: bool,
    /// Whether it moves the pointer.
    pub mouse: bool,
    /// Whether it scrolls by less than a notch, as a
    /// [`Scroll`](crate::hid::ClientMessage::Scroll) says.
    pub fine_wheel: bool,
    /// Whether it accepts taps from the USB consumer page.
    #[serde(skip)]
    pub media_keys: bool,
}

impl VideoState {
    /// Whether [`Terminal::open`](crate::guest::Terminal::open) can open a terminal on the target.
    #[must_use]
    pub fn offers_terminal(&self) -> bool {
        self.guest_terminal || self.guest_credit_terminal
    }

    /// Returns the source frame rate, if the device names one.
    #[must_use]
    pub fn frame_rate(&self) -> Option<f64> {
        (self.fps > 0.0).then_some(self.fps)
    }

    /// Parses the payload of a `videoInputState` event or a `getVideoState` result.
    ///
    /// # Errors
    ///
    /// Returns the parse error when the payload is not an object of the expected shape.
    pub fn parse(params: Value) -> Result<Self, serde_json::Error> {
        let mut video: Self = serde_json::from_value(params)?;
        // The standalone system field first appeared with consumer key reports.
        if video.guest_system == GuestOs::Unknown {
            video.guest_system = video.guest_clipboard.unwrap_or_default().os;
        } else if let Some(input) = &mut video.guest_input {
            input.media_keys = input.keyboard;
        }
        Ok(video)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power::DcState;
    use googletest::prelude::*;
    use serde_json::json;

    #[test]
    fn only_an_explicit_refusal_rules_out_audio() -> googletest::Result<()> {
        let mut state = DeviceState::default();
        let report = json!({"guestSoundAllowed": false, "guestMicrophoneAllowed": true});
        state.apply("videoInputState", report)?;
        assert_that!(state.video.guest_sound_allowed, some(eq(false)));
        assert_that!(state.video.guest_microphone_allowed, some(eq(true)));
        state.apply("videoInputState", json!({}))?;
        assert_that!(state.video.guest_sound_allowed, none());
        assert_that!(state.video.guest_microphone_allowed, none());
        Ok(())
    }

    #[gtest]
    fn only_a_keyboard_with_a_system_report_takes_media_keys() -> googletest::Result<()> {
        for (name, keyboard, system, media_keys) in [
            ("macos", true, GuestOs::MacOs, true),
            ("windows", false, GuestOs::Windows, false),
            ("other", true, GuestOs::Unknown, false),
        ] {
            let video = VideoState::parse(json!({
                "guestSystem": name, "guestInput": {"keyboard": keyboard}
            }))?;
            expect_that!(video.guest_system, eq(system));
            expect_that!(
                video.guest_input,
                some(field!(GuestInput.media_keys, eq(media_keys)))
            );
        }
        Ok(())
    }

    /// A state reported by a device whose target runs OS Services 0.4.6.
    #[test]
    fn parses_a_device_report() -> googletest::Result<()> {
        let report = json!({
            "fps": 60, "height": 2160, "width": 3840, "ready": true, "source": "guest",
            "streaming": 0, "guestTerminal": true, "guestFile": {"receive": true},
            "guestClipboard": {"os": "linux", "primary": true, "read": true, "write": true},
            "guestUpdate": {"automatic": true, "available": true, "version": "0.4.7"},
            "osServices": {
                "approvalPending": false, "clipboard": true, "connected": true,
                "enabled": true, "fingerprint": "12:34:56:78:9A:BC:DE:F0",
                "sender": {"displays": ["card0-HDMI-A-1"], "version": "0.4.6"},
                "video": true, "videoRegistered": true
            }
        });
        let state = VideoState::parse(report)?;
        assert_that!(state.width, eq(3840));
        assert_that!(state.guest_system, eq(GuestOs::Linux));
        assert_that!(
            state.guest_clipboard,
            some(field!(GuestClipboard.primary, eq(true)))
        );
        assert_that!(
            state.guest_clipboard,
            some(field!(GuestClipboard.os, eq(GuestOs::Linux)))
        );
        let old = VideoState::parse(json!({"guestClipboard": {"read":true, "write":true}}))?;
        assert_that!(
            old.guest_clipboard,
            some(field!(GuestClipboard.primary, eq(false)))
        );
        assert_that!(
            old.guest_clipboard,
            some(field!(GuestClipboard.os, eq(GuestOs::Unknown)))
        );
        assert_that!(state.guest_terminal, eq(true));
        assert_that!(state.guest_file, some(field!(GuestFile.receive, eq(true))));
        assert_that!(
            state.os_services,
            some(field!(
                OsServices.fingerprint,
                eq("12:34:56:78:9A:BC:DE:F0")
            ))
        );
        Ok(())
    }

    /// Each notification replaces its own part of the state and says whether that changed it; one
    /// the client has no use for, or cannot read, changes nothing.
    #[test]
    fn notifications_replace_their_part_of_the_state() -> googletest::Result<()> {
        let mut state = DeviceState::default();
        let settings = json!({"sequence": 1, "settings": {"adaptation": "auto"}});
        assert_that!(
            state.apply("videoInputState", json!({"ready": true}))?,
            eq(true)
        );
        assert_that!(state.apply("osServicesSettings", settings)?, eq(true));
        assert_that!(state.apply("dcState", json!({"isOn": false}))?, eq(true));
        assert_that!(state.apply("dcState", json!({"isOn": true}))?, eq(true));
        let expected = DeviceState {
            video: VideoState {
                ready: true,
                ..VideoState::default()
            },
            video_since: None,
            power: Some(Reading::Dc(DcState { is_on: true })),
            video_rate: Some(VideoRate::Automatic),
        };
        assert_that!(state, eq(&expected));

        // Repeated, unused and unreadable reports
        assert_that!(state.apply("dcState", json!({"isOn": true}))?, eq(false));
        assert_that!(state.apply("usbState", json!("configured"))?, eq(false));
        assert_that!(state.apply("dcState", json!("on")), err(anything()));
        assert_that!(state, eq(&expected));
        Ok(())
    }

    #[gtest]
    fn an_older_keyboard_reports_its_system_through_the_clipboard() -> googletest::Result<()> {
        let state = VideoState::parse(json!({
            "guestInput": {"keyboard": true}, "guestClipboard": {"os": "linux"}
        }))?;
        expect_that!(state.guest_system, eq(GuestOs::Linux));
        expect_that!(
            state.guest_input,
            some(eq(GuestInput {
                keyboard: true,
                ..GuestInput::default()
            }))
        );
        Ok(())
    }

    /// The first picture has no time, and each later one that of its return.
    #[test]
    fn a_picture_that_returns_has_a_time() -> googletest::Result<()> {
        let mut state = DeviceState::default();
        state.apply("videoInputState", json!({"ready": true}))?;
        assert_that!(state.video_since, none());

        state.apply("videoInputState", json!({"ready": false}))?;
        let before = Instant::now();
        state.apply("videoInputState", json!({"ready": true}))?;
        assert_that!(state.video_since, some(ge(before)));

        let since = state.video_since;
        state.apply("videoInputState", json!({"ready": true, "fps": 60}))?;
        assert_that!(state.video_since, eq(since));
        Ok(())
    }

    /// A device without OS Services reports only the capture fields.
    #[test]
    fn parses_a_report_without_os_services() -> googletest::Result<()> {
        let state = VideoState::parse(json!({"ready": false, "error": "no_signal"}))?;
        assert_that!(state.error, some(eq("no_signal")));
        assert_that!(state.os_services, none());
        Ok(())
    }
}
