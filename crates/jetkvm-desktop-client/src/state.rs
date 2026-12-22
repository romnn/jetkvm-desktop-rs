//! The state the device reports on its own: what it shows, what OS Services offers and what its
//! power extension reads.

use serde::Deserialize;
use serde_json::Value;

use crate::power::Reading;

/// What the device last reported in a session, each part as of its newest notification.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceState {
    /// The video source and the OS Services features, from `videoInputState`.
    pub video: VideoState,
    /// The power extension's reading, from `atxState` or `dcState`; `None` until the
    /// extension reports.
    pub power: Option<Reading>,
}

impl DeviceState {
    /// Returns the state after the notification `method` with its `params`, which is the same
    /// for a notification the client has no use for.
    ///
    /// # Errors
    ///
    /// Returns the parse error when the payload does not have the expected shape.
    pub(crate) fn after(mut self, method: &str, params: Value) -> Result<Self, serde_json::Error> {
        if method == "videoInputState" {
            self.video = VideoState::parse(params)?;
        } else if let Some(reading) = Reading::from_event(method, params) {
            self.power = Some(reading?);
        }
        Ok(self)
    }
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
    /// The source frame rate.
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
    /// Whether the target offers a terminal.
    pub guest_terminal: bool,
    /// What the target accepts as files, while OS Services offers it.
    pub guest_file: Option<GuestFile>,
}

/// The state of OS Services on the target.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsServices {
    /// Whether OS Services is switched on in the device's settings.
    pub enabled: bool,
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

/// What the target's clipboard allows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct GuestClipboard {
    /// Whether the clipboard can be read.
    pub read: bool,
    /// Whether the clipboard can be written.
    pub write: bool,
}

/// What the target accepts as files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct GuestFile {
    /// Whether files can be dropped onto the target.
    pub receive: bool,
}

impl VideoState {
    /// Parses the payload of a `videoInputState` event or a `getVideoState` result.
    ///
    /// # Errors
    ///
    /// Returns the parse error when the payload is not an object of the expected shape.
    pub fn parse(params: Value) -> Result<Self, serde_json::Error> {
        serde_json::from_value(params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power::DcState;
    use googletest::prelude::*;

    /// A state reported by a device whose target runs OS Services 0.4.6.
    #[test]
    fn parses_a_device_report() -> googletest::Result<()> {
        let report = serde_json::json!({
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

    /// Each notification replaces its own part of the state, one the client has no use for
    /// changes nothing, and one it cannot read is an error.
    #[test]
    fn notifications_replace_their_part_of_the_state() -> googletest::Result<()> {
        let state = DeviceState::default()
            .after("videoInputState", serde_json::json!({"ready": true}))?
            .after("dcState", serde_json::json!({"isOn": false}))?
            .after("dcState", serde_json::json!({"isOn": true}))?;
        assert_that!(state.video.ready, eq(true));
        assert_that!(state.power, some(eq(Reading::Dc(DcState { is_on: true }))));

        let ignored = state
            .clone()
            .after("usbState", serde_json::json!("configured"))?;
        assert_that!(ignored, eq(&state));
        assert_that!(
            state.after("dcState", serde_json::json!("on")),
            err(anything())
        );
        Ok(())
    }

    /// A device without OS Services reports only the capture fields.
    #[test]
    fn parses_a_report_without_os_services() -> googletest::Result<()> {
        let state = VideoState::parse(serde_json::json!({"ready": false, "error": "no_signal"}))?;
        assert_that!(state.error, some(eq("no_signal")));
        assert_that!(state.os_services, none());
        Ok(())
    }
}
