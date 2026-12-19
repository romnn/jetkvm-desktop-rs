//! Audio from the target: the encoded packets a session hands over, and the device settings
//! a client needs to play them safely.
//!
//! The device captures what the target plays into its USB sound card and sends it as G.722,
//! or as PCMU when the offer lacks G.722, in packets of 20 ms.
//! The client never changes the device's audio settings; it only reads them.

use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Deserializer};
use serde_json::json;

use crate::session::{CallError, Session};

/// An audio codec the device sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    /// G.722: 16 kHz mono, one byte per two samples.
    G722,
    /// G.711 μ-law: 8 kHz mono, one byte per sample.
    Pcmu,
}

impl AudioCodec {
    /// The rate of the codec's samples in Hz, which [`EncodedAudio::position`] counts in.
    #[must_use]
    pub fn sample_rate(self) -> u32 {
        match self {
            Self::G722 => 16_000,
            Self::Pcmu => 8_000,
        }
    }

    /// The samples one payload of `bytes` bytes decodes to.
    #[must_use]
    pub fn samples(self, bytes: usize) -> usize {
        match self {
            Self::G722 => bytes * 2,
            Self::Pcmu => bytes,
        }
    }
}

/// One encoded audio packet from the device.
#[derive(Debug, Clone)]
pub struct EncodedAudio {
    /// The codec of the payload.
    pub codec: AudioCodec,
    /// The payload, 20 ms of audio.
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
/// A client on the target itself recognizes the device's own sound card by them.
/// The device's serial number string is empty by default, so it does not tell one device
/// from another and is not read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UsbIdentity {
    /// The USB vendor ID.
    #[serde(deserialize_with = "hex_id")]
    pub vendor_id: u16,
    /// The USB product ID.
    #[serde(deserialize_with = "hex_id")]
    pub product_id: u16,
}

impl UsbIdentity {
    /// Reads the identity from the device's USB settings.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] when the call fails or its answer is not understood.
    pub async fn fetch(session: &Session) -> Result<Self, CallError> {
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

/// Parses an ID the device writes as a hexadecimal string, such as `0x1d6b`.
fn hex_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let text = String::deserialize(deserializer)?;
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(&text);
    u16::from_str_radix(digits, 16)
        .map_err(|_| serde::de::Error::custom(format!("{text} is not a hexadecimal USB ID")))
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
            eq(&UsbIdentity {
                vendor_id: 0x1d6b,
                product_id: 0x0104,
            })
        );
        Ok(())
    }

    /// An ID that is not hexadecimal is an answer the client does not understand.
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
