//! Messages on the signaling WebSocket at `/webrtc/signaling/client`.
//!
//! Every message is a JSON text frame `{"type": ..., "data": ...}`.
//! The device sends `device-metadata` first, the client then sends its offer, and both
//! sides trickle ICE candidates.
//! Session descriptions travel as base64 of their JSON, candidates as plain JSON.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::discovery::Kind;

/// An ICE candidate in the browser's `RTCIceCandidateInit` shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceCandidate {
    /// The candidate line, such as `candidate:1 1 udp 2130706431 192.168.1.5 5000 typ host`.
    pub candidate: String,
    /// The media stream id the candidate belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_mid: Option<String>,
    /// The index of the m-line the candidate belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_m_line_index: Option<u16>,
    /// The ICE username fragment of the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username_fragment: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct SessionDescription {
    #[serde(rename = "type")]
    kind: String,
    sdp: String,
}

/// A message from the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceSignal {
    /// The first message after the upgrade.
    Metadata {
        /// The device's build version, such as `0.5.12`.
        device_version: String,
        /// Whether it is a JetKVM or a computer.
        kind: Kind,
    },
    /// The device's answer SDP to the client's offer.
    Answer {
        /// The SDP text.
        sdp: String,
    },
    /// A local candidate of the device.
    Candidate(IceCandidate),
    /// A message this client does not act on, such as a session error without a type.
    Ignored,
}

/// A signaling message that could not be decoded.
#[derive(Debug, thiserror::Error)]
pub enum SignalError {
    /// The frame is not JSON of the expected shape.
    #[error("malformed signaling message")]
    Json(#[from] serde_json::Error),
    /// The answer is not valid base64.
    #[error("answer is not base64")]
    Base64(#[from] base64::DecodeError),
}

#[derive(Deserialize)]
struct RawSignal {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    data: Value,
}

impl DeviceSignal {
    /// Decodes a text frame from the device.
    ///
    /// # Errors
    ///
    /// Returns [`SignalError`] when a known message type has a malformed payload.
    pub fn decode(text: &str) -> Result<Self, SignalError> {
        let raw: RawSignal = serde_json::from_str(text)?;
        match raw.kind.as_deref() {
            Some("device-metadata") => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Metadata {
                    device_version: String,
                    source: Option<String>,
                }
                let Metadata {
                    device_version,
                    source,
                } = serde_json::from_value(raw.data)?;
                Ok(Self::Metadata {
                    device_version,
                    kind: Kind::from_source(source.as_deref()),
                })
            }
            Some("answer") => {
                let encoded: String = serde_json::from_value(raw.data)?;
                let description: SessionDescription =
                    serde_json::from_slice(&BASE64.decode(encoded)?)?;
                Ok(Self::Answer {
                    sdp: description.sdp,
                })
            }
            Some("new-ice-candidate") => Ok(Self::Candidate(serde_json::from_value(raw.data)?)),
            _ => Ok(Self::Ignored),
        }
    }
}

/// Encodes the client's offer.
#[must_use]
pub fn encode_offer(sdp: &str) -> String {
    let description = json!({"type": "offer", "sdp": sdp}).to_string();
    json!({"type": "offer", "data": {"sd": BASE64.encode(description)}}).to_string()
}

/// Encodes one of the client's ICE candidates.
#[must_use]
pub fn encode_candidate(candidate: &IceCandidate) -> String {
    json!({"type": "new-ice-candidate", "data": candidate}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The offer's `sd` field is base64 of the JSON session description, as the device decodes it.
    #[test]
    fn offers_wrap_the_sdp_in_base64_json() -> googletest::Result<()> {
        let frame: Value = serde_json::from_str(&encode_offer("v=0\r\n"))?;
        assert_that!(frame["type"], eq(&json!("offer")));
        let encoded = frame["data"]["sd"].as_str().unwrap_or_default();
        let description: Value = serde_json::from_slice(&BASE64.decode(encoded)?)?;
        assert_that!(description, eq(&json!({"type": "offer", "sdp": "v=0\r\n"})));
        Ok(())
    }

    /// The device's metadata, answer and candidates decode; other frames are ignored.
    #[test]
    fn device_signals_decode() -> googletest::Result<()> {
        assert_that!(
            DeviceSignal::decode(
                r#"{"type":"device-metadata","data":{"deviceVersion":"0.5.12"}}"#
            )?,
            eq(&DeviceSignal::Metadata {
                device_version: "0.5.12".into(),
                kind: Kind::JetKvm,
            })
        );

        let answer = BASE64.encode(r#"{"type":"answer","sdp":"v=0\r\n"}"#);
        assert_that!(
            DeviceSignal::decode(&json!({"type": "answer", "data": answer}).to_string())?,
            eq(&DeviceSignal::Answer {
                sdp: "v=0\r\n".into()
            })
        );

        assert_that!(
            DeviceSignal::decode(
                r#"{"type":"new-ice-candidate","data":{"candidate":"candidate:1 1 udp 1 10.0.0.2 5000 typ host","sdpMid":"0","sdpMLineIndex":0}}"#
            )?,
            matches_pattern!(DeviceSignal::Candidate(matches_pattern!(IceCandidate {
                sdp_mid: some(eq("0")),
                sdp_m_line_index: some(eq(&0)),
                ..
            })))
        );

        // A failed session request arrives as an untyped error object
        assert_that!(
            DeviceSignal::decode(r#"{"error":{}}"#)?,
            eq(&DeviceSignal::Ignored)
        );
        Ok(())
    }
}
