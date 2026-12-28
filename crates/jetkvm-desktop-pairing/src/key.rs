//! The lasting key pair of each side, and the text form of keys.

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64URL;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use zeroize::Zeroizing;

use crate::message::joined;

/// What a public key begins with as text.
const PUBLIC: &str = "pair_";
/// What a key pair begins with as text.
const PRIVATE: &str = "private_pair_";

/// The bytes of a public key, and of what a key pair is made from.
const KEY_BYTES: usize = 32;

/// A text that is no key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    /// It does not have the form of a public key.
    #[error("not a public key: one is `{PUBLIC}` and 43 characters")]
    NotPublic,
    /// It is a private key where a public one belongs.
    #[error("this is a private key, which belongs only to the computer that made it")]
    Private,
    /// It has the form of a public key, but nobody can have the private one, or everybody can sign
    /// for it.
    #[error("not a usable public key")]
    Unusable,
    /// It does not have the form of a key pair.
    ///
    /// The message has nothing of the text, which could be most of a secret.
    #[error("not a private key: one is `{PRIVATE}` and 43 characters")]
    NotPrivate,
}

/// Who a viewer or a service is, for as long as it is installed.
///
/// Its text, from [`Self::to_text`], is what a program keeps in a file that only its user can read.
/// It is wiped from memory when it is dropped.
pub struct KeyPair(SigningKey);

impl KeyPair {
    /// Makes a new one from the random numbers of the system.
    ///
    /// The text of its public key has no `-`, so that a double click marks all of it.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    #[must_use]
    pub fn generate() -> Self {
        loop {
            let pair = Self(SigningKey::generate(&mut OsRng));
            if !pair.public().to_string().contains('-') {
                return pair;
            }
        }
    }

    /// The key that others know this side by.
    #[must_use]
    pub fn public(&self) -> PublicKey {
        PublicKey(self.0.verifying_key().to_bytes())
    }

    /// The secret text for the key file, which [`str::parse`] reads again.
    #[must_use]
    pub fn to_text(&self) -> Zeroizing<String> {
        let seed = Zeroizing::new(self.0.to_bytes());
        let encoded = Zeroizing::new(BASE64URL.encode(*seed));
        Zeroizing::new([PRIVATE, &encoded].concat())
    }

    /// Signs `parts` as `label` says, for [`PublicKey::signed`].
    pub(crate) fn sign(&self, label: &str, parts: &[&[u8]]) -> Signature {
        self.0.sign(&joined(label, parts))
    }
}

/// White space at the end does not count, as a file ends with a line end.
impl FromStr for KeyPair {
    type Err = KeyError;

    fn from_str(text: &str) -> Result<Self, KeyError> {
        let seed = decode(text.trim_end(), PRIVATE).ok_or(KeyError::NotPrivate)?;
        Ok(Self(SigningKey::from_bytes(&seed)))
    }
}

/// Shows the public key alone.
impl fmt::Debug for KeyPair {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KeyPair")
            .field("public", &self.public())
            .finish_non_exhaustive()
    }
}

/// The key that a viewer or a service is known by, such as `pair_QHk2…` as text.
///
/// The bytes are those of a usable key, which reading it checks.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey([u8; KEY_BYTES]);

impl PublicKey {
    pub(crate) fn as_bytes(&self) -> &[u8; KEY_BYTES] {
        &self.0
    }

    /// Whether the owner of this key signed `parts` as `label` says.
    pub(crate) fn signed(&self, label: &str, parts: &[&[u8]], signature: &Signature) -> bool {
        VerifyingKey::from_bytes(&self.0)
            .and_then(|key| key.verify_strict(&joined(label, parts), signature))
            .is_ok()
    }
}

impl FromStr for PublicKey {
    type Err = KeyError;

    fn from_str(text: &str) -> Result<Self, KeyError> {
        if text.starts_with(PRIVATE) {
            return Err(KeyError::Private);
        }
        let bytes = *decode(text, PUBLIC).ok_or(KeyError::NotPublic)?;
        let key = VerifyingKey::from_bytes(&bytes).map_err(|_| KeyError::Unusable)?;
        // Reading takes a few points in a second encoding too, which would be a second text for them.
        let canonical = VerifyingKey::from(key.to_edwards()).to_bytes() == bytes;
        if key.is_weak() || !canonical {
            return Err(KeyError::Unusable);
        }
        Ok(Self(bytes))
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{PUBLIC}{}", BASE64URL.encode(self.0))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl Serialize for PublicKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PublicKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

/// The bytes of a key that is `prefix` and base64url, in the one form there is for them.
fn decode(text: &str, prefix: &str) -> Option<Zeroizing<[u8; KEY_BYTES]>> {
    let decoded = BASE64URL.decode(text.strip_prefix(prefix)?);
    let decoded = Zeroizing::new(decoded.ok()?);
    decoded.as_slice().try_into().ok().map(Zeroizing::new)
}
