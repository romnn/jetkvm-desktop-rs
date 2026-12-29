//! Audio from the target: the encoded packets a session hands over, and the device settings
//! a client needs to play them safely.
//!
//! The device captures what the target plays into its USB sound card and sends it as G.722,
//! or as PCMU when the offer lacks G.722, in packets of 20 ms.
//! A computer the client is connected to directly sends what it plays as Opus, in packets of
//! 10 ms.
//! The client never changes the device's audio settings; it only reads them.
//! A computer can silence its own speakers while the viewer plays its sound.

use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::rpc::{METHOD_NOT_FOUND, RpcError};
use crate::session::{CallError, Session};

/// An audio codec the device sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    /// G.722: 16 kHz mono, one byte per two samples.
    G722,
    /// G.711 μ-law: 8 kHz mono, one byte per sample.
    Pcmu,
    /// Opus: 48 kHz stereo.
    Opus,
}

impl AudioCodec {
    /// The rate of the codec's samples in Hz, which [`EncodedAudio::position`] counts in.
    #[must_use]
    pub fn sample_rate(self) -> u32 {
        match self {
            Self::G722 => 16_000,
            Self::Pcmu => 8_000,
            Self::Opus => 48_000,
        }
    }
}

/// One encoded audio packet from the device.
#[derive(Debug, Clone)]
pub struct EncodedAudio {
    /// The codec of the payload.
    pub codec: AudioCodec,
    /// The payload, 20 ms of audio, or 10 ms of Opus.
    pub data: Arc<[u8]>,
    /// Where its first sample lies on the stream's timeline, counted in samples at the codec's
    /// [`sample_rate`](AudioCodec::sample_rate).
    ///
    /// The session extends the RTP timestamp, so the position never wraps.
    /// After more than 100 ms of silence the device moves its clock on by the silence while
    /// the sequence numbers stay contiguous, so a jump with [`contiguous`](Self::contiguous)
    /// set is resumed audio, not loss.
    pub position: u64,
    /// Whether no packet is missing between the previous one and this.
    pub contiguous: bool,
    /// When the session read the packet.
    pub received: Instant,
}

/// The USB IDs the device presents to the target, as its settings configure them.
///
/// A client recognizes by them whether the device is attached to its own computer.
/// The device writes them into its USB gadget's configfs, so they are read the way the
/// kernel reads them there.
/// Its serial number string is empty by default, so it does not tell one device from
/// another and is not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct UsbIdentity {
    /// The USB vendor ID.
    #[serde(deserialize_with = "configfs_id")]
    pub vendor_id: u16,
    /// The USB product ID.
    #[serde(deserialize_with = "configfs_id")]
    pub product_id: u16,
}

impl UsbIdentity {
    /// Reads the identity from the device's USB settings, `None` when it says that it is no USB
    /// device, as a computer the client is connected to directly does.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] when the call fails or its answer is not understood.
    pub async fn fetch(session: &Session) -> Result<Option<Self>, CallError> {
        let result = session.call("getUsbConfig", json!({})).await?;
        serde_json::from_value(result).map_err(CallError::Answer)
    }
}

/// Reads whether the device sends audio: both its audio setting and its USB sound card must
/// be on.
///
/// # Errors
///
/// Returns [`CallError`] when the call fails or its answer is not understood.
pub async fn playback_enabled(session: &Session) -> Result<bool, CallError> {
    #[derive(Deserialize)]
    struct AudioConfig {
        enabled: bool,
    }
    let result = session.call("getAudioConfig", json!({})).await?;
    let AudioConfig { enabled } = serde_json::from_value(result).map_err(CallError::Answer)?;
    Ok(enabled)
}

/// What the computer has reported about the current audio claim.
#[derive(Debug, Clone, Copy, Default)]
pub struct Report {
    /// Counts ended claims even when several notifications arrive before the viewer reads them.
    pub expirations: u64,
    /// Whether the computer last reported that its speakers can play.
    pub speakers_playing: bool,
}

impl Report {
    pub(crate) fn apply(&mut self, method: &str, params: &Value) -> bool {
        match method {
            "guestAudioExpired" => {
                self.expirations += 1;
                self.speakers_playing = false;
                true
            }
            "guestSpeakers" => {
                let Some(playing) = params["playing"].as_bool() else {
                    return false;
                };
                std::mem::replace(&mut self.speakers_playing, playing) != playing
            }
            _ => false,
        }
    }
}

/// What started when the viewer claimed the computer's audio.
#[derive(Debug, Deserialize)]
pub struct Claim {
    /// A service that claims only sound omits this field.
    pub microphone: Option<bool>,
}

/// The audio a direct session gives back during graceful close.
#[derive(Debug, Clone, Copy)]
pub enum Release {
    /// The computer accepts claims.
    Claim {
        /// Whether a computer that claims only sound takes the microphone separately.
        independent_microphone: bool,
    },
    /// An older computer handles the two directions separately.
    Legacy {
        /// Whether the computer accepts playback reports.
        playback: bool,
        /// Whether the computer takes the viewer's microphone.
        microphone: bool,
    },
}

impl Release {
    pub(crate) fn requests(self) -> impl Iterator<Item = (&'static str, Value)> {
        let (sound, microphone) = match self {
            Self::Claim {
                independent_microphone,
            } => (
                Some(("guestAudioSet", json!({"active": false}))),
                independent_microphone,
            ),
            Self::Legacy {
                playback,
                microphone,
            } => (
                playback.then(|| ("guestSoundSet", json!({"played": false}))),
                microphone,
            ),
        };
        let requests = [
            sound,
            microphone.then(|| {
                (
                    "guestMicrophoneSet",
                    json!({"enabled": false, "notifyEnded": true}),
                )
            }),
        ];
        requests.into_iter().flatten()
    }
}

/// Takes a computer's audio, or renews the claim already in use.
///
/// Returns `None` if the computer does not know the call.
///
/// # Errors
///
/// Returns [`CallError`] for any other failure of the call or an invalid answer.
pub async fn claim(session: &Session) -> Result<Option<Claim>, CallError> {
    match session
        .call("guestAudioSet", json!({ "active": true }))
        .await
    {
        Ok(result) => serde_json::from_value(result)
            .map(Some)
            .map_err(CallError::Answer),
        Err(CallError::Rpc(RpcError {
            code: METHOD_NOT_FOUND,
            ..
        })) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Tells a computer whether the viewer plays its sound, even while muted.
///
/// Returns `false` if the computer does not know the call.
///
/// # Errors
///
/// Returns [`CallError`] for any other failure of the call.
pub async fn set_played(session: &Session, played: bool) -> Result<bool, CallError> {
    match session
        .call("guestSoundSet", json!({"played": played}))
        .await
    {
        Ok(_) => Ok(true),
        Err(CallError::Rpc(RpcError {
            code: METHOD_NOT_FOUND,
            ..
        })) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Parses a USB ID from the device's settings.
fn configfs_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_configfs_id(&text)
        .ok_or_else(|| serde::de::Error::custom(format!("{text:?} is not a USB ID")))
}

/// Reads `text` as the kernel's gadget configfs reads an ID: `kstrtou16` with base 0, so
/// `0x` starts a hexadecimal number, another leading `0` an octal one, and anything else is
/// decimal, after an optional `+` and before an optional newline.
fn parse_configfs_id(text: &str) -> Option<u16> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let text = text.strip_prefix('+').unwrap_or(text);
    let hexadecimal = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .filter(|digits| digits.starts_with(|digit: char| digit.is_ascii_hexdigit()));
    let (digits, radix) = match hexadecimal {
        Some(digits) => (digits, 16),
        None if text.starts_with('0') => (text, 8),
        None => (text, 10),
    };
    // `from_str_radix` would take a sign of its own, which the kernel does not.
    let valid = !digits.is_empty() && digits.chars().all(|digit| digit.is_digit(radix));
    valid
        .then(|| u16::from_str_radix(digits, radix).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The device's default USB settings parse into its gadget identity.
    #[test]
    fn the_default_usb_settings_parse() -> googletest::Result<()> {
        let identity: UsbIdentity = serde_json::from_value(json!({
            "configuration": "Config 1: HID",
            "manufacturer": "JetKVM",
            "product": "USB Emulation Device",
            "product_id": "0x0104",
            "serial_number": "",
            "vendor_id": "0x1d6b",
        }))?;
        assert_that!(
            identity,
            eq(UsbIdentity {
                vendor_id: 0x1d6b,
                product_id: 0x0104,
            })
        );
        Ok(())
    }

    /// IDs read as the kernel reads them: `0x` hexadecimal, a leading `0` octal, and
    /// decimal otherwise.
    #[test]
    fn usb_ids_parse_like_configfs() {
        assert_that!(parse_configfs_id("0x1d6b"), some(eq(0x1d6b)));
        assert_that!(parse_configfs_id("0X1D6B\n"), some(eq(0x1d6b)));
        assert_that!(parse_configfs_id("1234"), some(eq(1234)));
        assert_that!(parse_configfs_id("+1234"), some(eq(1234)));
        assert_that!(parse_configfs_id("0104"), some(eq(0o104)));
        assert_that!(parse_configfs_id("0"), some(eq(0)));
        // Not numbers the kernel takes
        assert_that!(parse_configfs_id("0x"), none());
        assert_that!(parse_configfs_id("089"), none());
        assert_that!(parse_configfs_id("1d6b"), none());
        assert_that!(parse_configfs_id("-1"), none());
        assert_that!(parse_configfs_id("70000"), none());
        assert_that!(parse_configfs_id(""), none());
    }

    /// An ID that is not a number is an answer the client does not understand.
    #[test]
    fn a_malformed_usb_id_is_rejected() {
        let parsed = serde_json::from_value::<UsbIdentity>(json!({
            "manufacturer": "JetKVM",
            "product": "USB Emulation Device",
            "product_id": "0x0104",
            "serial_number": "",
            "vendor_id": "jetkvm",
        }));
        assert_that!(parsed, err(anything()));
    }
}
