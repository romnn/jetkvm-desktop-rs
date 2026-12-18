//! The device's `videoInputState` event: what the device shows and what OS Services offers.

use serde::Deserialize;
use serde_json::Value;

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
    /// The names of its displays.
    pub displays: Vec<String>,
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

    /// A device without OS Services reports only the capture fields.
    #[test]
    fn parses_a_report_without_os_services() -> googletest::Result<()> {
        let state = VideoState::parse(serde_json::json!({"ready": false, "error": "no_signal"}))?;
        assert_that!(state.error, some(eq("no_signal")));
        assert_that!(state.os_services, none());
        Ok(())
    }
}
