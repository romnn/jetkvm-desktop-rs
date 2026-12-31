//! The JSON of the messages, in the form ADR 38 and ADR 90 give them.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::Signature;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

use crate::{Name, PublicKey, opaque};

/// The longest message that is read, in bytes.
pub(crate) const LONGEST: usize = 64 * 1024;
/// The longest first message, and the longest one that begins a pairing.
///
/// OPAQUE's context has both, and room for less than 64 KiB.
pub(crate) const LONGEST_FIRST: usize = 4 * 1024;

/// What OS Services calls itself in the first message.
pub(crate) const SOURCE: &str = "guest";

/// What signed bytes, and OPAQUE's context, are for.
pub(crate) const PAIR: &str = "os-services-direct/1 pair";
pub(crate) const OFFER: &str = "os-services-direct/1 offer";
pub(crate) const ANSWER: &str = "os-services-direct/1 answer";
pub(crate) const PASSWORD: &str = "os-services-direct/1 password";

/// A message that does not follow the protocol, which ends the connection.
#[derive(Debug, thiserror::Error)]
pub enum MessageError {
    /// It is longer than any message is.
    #[error("a message is too long")]
    TooLong,
    /// It is not JSON of the expected shape.
    #[error("malformed message")]
    Malformed(#[from] serde_json::Error),
    /// It has its place elsewhere in the exchange.
    #[error("a message out of order")]
    Order,
    /// The other side did not sign it, or signed something else.
    #[error("the signature does not fit")]
    Signature,
    /// The answer does not say exactly one of the things that can follow this offer.
    #[error("the answer is not clear")]
    Unclear,
    /// What is in it for OPAQUE is no message of OPAQUE.
    #[error("malformed key exchange")]
    KeyExchange,
}

/// A message as it is on the wire.
#[derive(Serialize)]
struct Outgoing<T> {
    r#type: Kind,
    data: T,
}

/// The types of the messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Kind {
    DeviceMetadata,
    Pair,
    Offer,
    Password,
    Answer,
    /// One that this version does not know, and ignores.
    #[serde(other)]
    Unknown,
}

/// What the first message has in every major version, so that a viewer can always say what to update.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Lasting {
    pub device_version: Option<String>,
    pub source: Option<String>,
}

/// The first message, from the service.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Metadata {
    pub device_version: String,
    pub source: String,
    pub key: PublicKey,
    pub name: Name,
    pub challenge: Bytes<32>,
}

/// The first message of a pairing, from the viewer.
#[derive(Serialize, Deserialize)]
pub(crate) struct Pair {
    pub key: PublicKey,
    pub name: Name,
    pub message: Bytes<{ opaque::KE1 }>,
}

/// The other two of a pairing, one from each side, and the viewer's proof that it knows the password.
#[derive(Serialize, Deserialize)]
pub(crate) struct Exchanged<const N: usize> {
    pub message: Bytes<N>,
}

/// The offer, from the viewer.
#[derive(Serialize, Deserialize)]
pub(crate) struct Offer {
    pub key: PublicKey,
    pub signed: String,
    pub signature: Bytes<{ Signature::BYTE_SIZE }>,
}

/// What the viewer signs in its offer.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Offered {
    pub sdp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_over: Option<PublicKey>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub if_free: bool,
    /// Missing from a viewer that cannot send a password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<OfferedPassword>,
}

/// The begin of the proof that the viewer knows the password, or nothing when it has none.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct OfferedPassword {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Bytes<{ opaque::KE1 }>>,
}

/// The answer to that, from the service.
#[derive(Serialize, Deserialize)]
pub(crate) struct Challenge {
    pub message: Bytes<{ opaque::KE2 }>,
    pub signature: Bytes<{ Signature::BYTE_SIZE }>,
}

/// The answer, from the service.
#[derive(Serialize, Deserialize)]
pub(crate) struct Answer {
    pub signed: String,
    pub signature: Bytes<{ Signature::BYTE_SIZE }>,
}

/// What the service signs in its answer: exactly one of these.
///
/// An enum would refuse a field that a later version adds.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Answered {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupied: Option<Occupied>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_required: Option<bool>,
    /// In seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
}

/// The viewer that has the place.
#[derive(Serialize, Deserialize)]
pub(crate) struct Occupied {
    pub name: Name,
    pub key: PublicKey,
}

/// Bytes of a fixed number, in base64.
pub(crate) struct Bytes<const N: usize>(pub [u8; N]);

impl<const N: usize> Serialize for Bytes<N> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(self.0))
    }
}

impl<'de, const N: usize> Deserialize<'de> for Bytes<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes = BASE64
            .decode(String::deserialize(deserializer)?)
            .map_err(D::Error::custom)?;
        let length = bytes.len();
        bytes
            .try_into()
            .map(Self)
            .map_err(|_| D::Error::custom(format_args!("{length} bytes instead of {N}")))
    }
}

/// Writes a message.
pub(crate) fn encode(kind: Kind, data: impl Serialize) -> String {
    json(&Outgoing { r#type: kind, data })
}

/// Writes one of this module's types as JSON.
pub(crate) fn json(value: &impl Serialize) -> String {
    let text = serde_json::to_string(value);
    #[expect(
        clippy::expect_used,
        reason = "writing JSON fails only for a map whose keys are no text, and these types have none"
    )]
    text.expect("the message is JSON")
}

/// A message whose type is known, but not what it holds.
pub(crate) struct Incoming<'a> {
    pub kind: Kind,
    pub text: &'a str,
    /// Still text, so that a field which is there twice is refused with the rest.
    data: &'a str,
}

impl<'a> Incoming<'a> {
    pub(crate) fn read(text: &'a str) -> Result<Self, MessageError> {
        #[derive(Deserialize)]
        struct Outer<'a> {
            r#type: Kind,
            #[serde(borrow)]
            data: Option<&'a RawValue>,
        }

        if text.len() > LONGEST {
            return Err(MessageError::TooLong);
        }
        let Outer { r#type, data } = serde_json::from_str(text)?;
        Ok(Self {
            kind: r#type,
            text,
            data: data.map_or("null", RawValue::get),
        })
    }

    pub(crate) fn data<T: DeserializeOwned>(&self) -> Result<T, MessageError> {
        Ok(serde_json::from_str(self.data)?)
    }

    /// Reads what one of the messages holds that have less room.
    pub(crate) fn first_data<T: DeserializeOwned>(&self) -> Result<T, MessageError> {
        if self.text.len() > LONGEST_FIRST {
            return Err(MessageError::TooLong);
        }
        self.data()
    }
}

/// The label and each part, each after its length, so that no two lists of parts give the same bytes.
pub(crate) fn joined(label: &str, parts: &[&[u8]]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for part in std::iter::once(label.as_bytes()).chain(parts.iter().copied()) {
        bytes.extend_from_slice(&(part.len() as u64).to_be_bytes());
        bytes.extend_from_slice(part);
    }
    bytes
}
