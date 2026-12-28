//! The part of the viewer.
//!
//! [`Introduction::read`] takes the first message of a computer.
//! It becomes a [`Computer`], which can get an offer, in one of two ways: the viewer knows its key,
//! or a code pairs the two.

use std::fmt;

use ed25519_dalek::Signature;

use crate::message::{self, Incoming, MessageError};
use crate::opaque::{Step, ViewerState};
use crate::{Code, KeyPair, Name, PublicKey};

/// The first message of a computer, which proves nothing yet.
#[derive(Debug, Clone)]
pub struct Introduction {
    text: String,
    key: PublicKey,
    name: Name,
}

/// A computer has another key than the one it is known by.
///
/// Somebody else may answer in its place, or OS Services was installed anew there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the computer has the key {key}, not the known one")]
pub struct AnotherKey {
    /// The key that it says is its own.
    pub key: PublicKey,
}

/// A computer that introduced itself with a key that the viewer knows, or that knows the code.
///
/// That it has this key shows in its answer, which [`Offer::read_answer`] checks.
#[derive(Debug, Clone)]
pub struct Computer(Introduction);

/// A pairing that waits for the computer.
pub struct Pairing {
    introduction: Introduction,
    message: String,
    state: ViewerState,
}

/// A computer that knows the code.
///
/// Its key is to be saved once it has answered the offer that follows.
#[derive(Debug, Clone)]
pub struct Paired {
    /// The message to send, right before the offer.
    pub message: String,
    /// Who gets that offer.
    pub computer: Computer,
}

/// Why the two are not paired.
#[derive(Debug, thiserror::Error)]
pub enum PairError {
    /// The message does not follow the protocol.
    #[error(transparent)]
    Message(#[from] MessageError),
    /// The code is wrong, or somebody sits in between, which looks the same.
    #[error("the code is wrong")]
    WrongCode,
}

/// An offer on its way.
#[derive(Debug, Clone)]
pub struct Offer {
    computer: Computer,
    viewer: PublicKey,
    signed: String,
    message: String,
}

/// What a computer answered, and signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The viewer has the place.
    Accepted {
        /// The session description of the computer.
        sdp: String,
    },
    /// Another viewer has it, and the computer closes the connection.
    Occupied(Occupied),
}

/// The other viewer that is connected to a computer.
///
/// It comes only from a computer's signed answer, so nobody can be replaced whom the user was not
/// told about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occupied {
    name: Name,
    key: PublicKey,
}

impl Introduction {
    /// Reads the first message, once its version is known to be of this major one.
    ///
    /// # Errors
    ///
    /// Fails when it is no introduction with a key, as from a JetKVM or another major version.
    pub fn read(text: &str) -> Result<Self, MessageError> {
        // No other message has all of these fields.
        let incoming = Incoming::read(text, message::LONGEST_FIRST)?;
        let message::Metadata { key, name, .. } = incoming.data()?;
        Ok(Self {
            text: text.to_owned(),
            key,
            name,
        })
    }

    /// The key that the computer says is its own.
    #[must_use]
    pub fn key(&self) -> PublicKey {
        self.key
    }

    /// What the computer calls itself.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Compares the key with the one that the viewer knows for this computer.
    ///
    /// # Errors
    ///
    /// Returns [`AnotherKey`] when they differ.
    pub fn recognize(self, known: &PublicKey) -> Result<Computer, AnotherKey> {
        if self.key == *known {
            Ok(Computer(self))
        } else {
            Err(AnotherKey { key: self.key })
        }
    }

    /// Begins to pair with the `code` that the computer shows, as the viewer called `name`.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    #[must_use]
    pub fn pair(self, viewer: &KeyPair, name: &Name, code: &Code) -> Pairing {
        let started = ViewerState::start(code);
        #[expect(
            clippy::expect_used,
            reason = "OPAQUE refuses only a password that is empty or longer than 64 KiB"
        )]
        let Step { message, state } = started.expect("a code has eight digits");
        let pair = message::Pair {
            key: viewer.public(),
            name: name.clone(),
            message: message::Bytes(message),
        };
        Pairing {
            introduction: self,
            message: message::encode("pair", pair),
            state,
        }
    }
}

impl Pairing {
    /// A pairing whose first `message` was sent, and that has kept `state`.
    #[cfg(test)]
    pub(crate) fn resumed(introduction: Introduction, message: String, state: ViewerState) -> Self {
        Self {
            introduction,
            message,
            state,
        }
    }

    /// The message to send.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Reads the next message, or `None` when it is one that this version does not know.
    ///
    /// # Errors
    ///
    /// Returns [`PairError::WrongCode`] when the computer does not know the code.
    /// The viewer then sends nothing more.
    pub fn finish(&self, text: &str) -> Result<Option<Paired>, PairError> {
        let incoming = Incoming::read(text, message::LONGEST)?;
        if incoming.kind != "pair" {
            return Ok(None);
        }
        let message::Exchanged {
            message: message::Bytes(ke2),
        } = incoming.data()?;
        let parts = [self.introduction.text.as_bytes(), self.message.as_bytes()];
        let ke3 = self
            .state
            .finish(&ke2, &message::joined(message::PAIR, &parts))
            .map_err(|_| PairError::WrongCode)?;
        let message = message::Bytes(ke3);
        Ok(Some(Paired {
            message: message::encode("pair", message::Exchanged { message }),
            computer: Computer(self.introduction.clone()),
        }))
    }
}

/// Shows nothing of the code or of what it is checked with.
impl fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Pairing")
            .field("introduction", &self.introduction)
            .finish_non_exhaustive()
    }
}

impl Computer {
    /// The key to save.
    #[must_use]
    pub fn key(&self) -> PublicKey {
        self.0.key
    }

    /// What the computer calls itself.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.0.name
    }

    /// Makes the one offer of this connection, with the session description `sdp`.
    ///
    /// `take_over` is the viewer whose place this one takes, once the user has agreed to that.
    #[must_use]
    pub fn offer(self, viewer: &KeyPair, sdp: &str, take_over: Option<&Occupied>) -> Offer {
        let signed = message::json(&message::Offered {
            sdp: sdp.to_owned(),
            take_over: take_over.map(|other| other.key),
        });
        let key = viewer.public();
        let Self(Introduction { text, .. }) = &self;
        let signature = viewer.sign(
            message::OFFER,
            &[text.as_bytes(), key.as_bytes(), signed.as_bytes()],
        );
        let message = message::encode(
            "offer",
            message::Offer {
                key,
                signed: signed.clone(),
                signature: message::Bytes(signature.to_bytes()),
            },
        );
        Offer {
            computer: self,
            viewer: key,
            signed,
            message,
        }
    }
}

impl Offer {
    /// The message to send.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Reads the next message, or `None` when it is one that this version does not know.
    ///
    /// # Errors
    ///
    /// Fails when the message is malformed, or the known computer did not sign it as the answer to
    /// this offer.
    pub fn read_answer(&self, text: &str) -> Result<Option<Answer>, MessageError> {
        let incoming = Incoming::read(text, message::LONGEST)?;
        if incoming.kind != "answer" {
            return Ok(None);
        }
        let message::Answer { signed, signature } = incoming.data()?;
        let Computer(Introduction { text, key, .. }) = &self.computer;
        let parts = [
            text.as_bytes(),
            self.viewer.as_bytes(),
            self.signed.as_bytes(),
            signed.as_bytes(),
        ];
        let message::Bytes(signature) = signature;
        if !key.signed(message::ANSWER, &parts, &Signature::from_bytes(&signature)) {
            return Err(MessageError::Signature);
        }
        let answered: message::Answered = serde_json::from_str(&signed)?;
        Ok(Some(match answered {
            message::Answered {
                sdp: None,
                occupied: Some(message::Occupied { name, key }),
            } => Answer::Occupied(Occupied { name, key }),
            message::Answered {
                sdp: Some(sdp),
                occupied: None,
            } => Answer::Accepted { sdp },
            _ => return Err(MessageError::Unclear),
        }))
    }
}

impl Occupied {
    /// What the computer calls the other viewer.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }
}
