//! The part of the viewer.
//!
//! [`Introduction::read`] takes the first message of a computer, and each step gives the next one:
//!
//! - A computer that is known: [`Introduction::recognize`], [`Computer::offer`], [`Offer::read`].
//! - One to pair with: [`Introduction::pair`], [`Pairing::read`], [`Computer::offer`],
//!   [`Offer::read`].

use std::fmt;

use ed25519_dalek::Signature;
use semver::Version;

use crate::message::{self, Incoming, Kind, MessageError};
use crate::opaque::{Step, ViewerState};
use crate::{Code, KeyPair, Name, Paired, PublicKey, Read};

/// The first message of a computer, which proves nothing yet.
#[derive(Debug)]
pub struct Introduction {
    text: String,
    version: Version,
    key: PublicKey,
    name: Name,
}

/// Why the first message is no introduction that this viewer can go on with.
#[derive(Debug, thiserror::Error)]
pub enum IntroductionError {
    /// The message does not follow the protocol.
    #[error(transparent)]
    Message(#[from] MessageError),
    /// It is not from OS Services, but from a JetKVM, for example.
    #[error("OS Services does not run there")]
    AnotherSource,
    /// OS Services there has another major version, so one of the two has to be updated.
    #[error("OS Services there has version {version}")]
    AnotherMajor {
        /// Its version.
        version: Version,
    },
    /// OS Services there names no version that can be read.
    #[error("OS Services there names no version")]
    NoVersion,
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
/// That it has this key shows in its answer, which [`Offer::read`] checks.
#[derive(Debug)]
pub struct Computer {
    introduction: Introduction,
    /// Whether the viewer knows it by the code of this connection.
    by_code: bool,
}

/// A pairing that waits for the computer.
pub struct Pairing {
    introduction: Introduction,
    message: String,
    state: ViewerState,
}

/// A computer that knows the code, and the viewer's proof that it does as well.
///
/// The two are paired once the computer has answered the offer that follows.
#[derive(Debug)]
pub struct Proof {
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
#[derive(Debug)]
pub struct Offer {
    computer: Computer,
    viewer: PublicKey,
    signed: String,
    message: String,
}

/// What a computer answered, and signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The computer to save, when a code has just paired it, whoever has its place.
    pub paired: Option<Paired>,
    /// Who has the place.
    pub place: Place,
}

/// Who has the one place at a computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// This viewer.
    Given {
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
    /// Reads the first message for a viewer of the version `own`, or `None` when it is one that this
    /// version does not know.
    ///
    /// # Errors
    ///
    /// Returns [`IntroductionError::AnotherSource`] when it is not from OS Services, and
    /// [`IntroductionError::AnotherMajor`] when one of the two has to be updated.
    pub fn read(text: &str, own: &Version) -> Result<Option<Self>, IntroductionError> {
        let incoming = Incoming::read(text)?;
        match incoming.kind {
            Kind::DeviceMetadata => {}
            Kind::Unknown => return Ok(None),
            Kind::Pair | Kind::Offer | Kind::Answer => return Err(MessageError::Order.into()),
        }
        // Another major version can have anything beside these two.
        let message::Lasting {
            device_version,
            source,
        } = incoming.first_data()?;
        if source.as_deref() != Some(message::SOURCE) {
            return Err(IntroductionError::AnotherSource);
        }
        let version = device_version.and_then(|version| Version::parse(&version).ok());
        let version = version.ok_or(IntroductionError::NoVersion)?;
        if version.major != own.major {
            return Err(IntroductionError::AnotherMajor { version });
        }
        let message::Metadata { key, name, .. } = incoming.first_data()?;
        Ok(Some(Self {
            text: text.to_owned(),
            version,
            key,
            name,
        }))
    }

    /// The version of OS Services there.
    #[must_use]
    pub fn version(&self) -> &Version {
        &self.version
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
            Ok(Computer {
                introduction: self,
                by_code: false,
            })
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
            message: message::encode(Kind::Pair, pair),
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

    /// Reads the computer's proof that it knows the code.
    ///
    /// # Errors
    ///
    /// Returns [`PairError::WrongCode`] when it does not.
    /// The viewer then sends nothing more.
    pub fn read(self, text: &str) -> Result<Read<Proof, Self>, PairError> {
        let incoming = Incoming::read(text)?;
        match incoming.kind {
            Kind::Pair => {}
            Kind::Unknown => return Ok(Read::Unknown(self)),
            Kind::DeviceMetadata | Kind::Offer | Kind::Answer => {
                return Err(MessageError::Order.into());
            }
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
        Ok(Read::Next(Proof {
            message: message::encode(Kind::Pair, message::Exchanged { message }),
            computer: Computer {
                introduction: self.introduction,
                by_code: true,
            },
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
    /// Makes the one offer of this connection, with the session description `sdp`.
    ///
    /// `take_over` is the viewer whose place this one takes, once the user has agreed to that.
    #[must_use]
    pub fn offer(self, viewer: &KeyPair, sdp: &str, take_over: Option<&Occupied>) -> Offer {
        self.make_offer(viewer, sdp, take_over.map(|other| other.key), false)
    }

    /// Makes an offer that asks for the place only if nobody is connected, not even another viewer
    /// with the same key.
    #[must_use]
    pub fn offer_if_free(self, viewer: &KeyPair, sdp: &str) -> Offer {
        self.make_offer(viewer, sdp, None, true)
    }

    fn make_offer(
        self,
        viewer: &KeyPair,
        sdp: &str,
        take_over: Option<PublicKey>,
        if_free: bool,
    ) -> Offer {
        let signed = message::json(&message::Offered {
            sdp: sdp.to_owned(),
            take_over,
            if_free,
        });
        let key = viewer.public();
        let Introduction { text, .. } = &self.introduction;
        let signature = viewer.sign(
            message::OFFER,
            &[text.as_bytes(), key.as_bytes(), signed.as_bytes()],
        );
        let message = message::encode(
            Kind::Offer,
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

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// Fails when the message is malformed or out of order, or the known computer did not sign it as
    /// the answer to this offer.
    pub fn read(self, text: &str) -> Result<Read<Answer, Self>, MessageError> {
        let incoming = Incoming::read(text)?;
        match incoming.kind {
            Kind::Answer => {}
            Kind::Unknown => return Ok(Read::Unknown(self)),
            Kind::DeviceMetadata | Kind::Pair | Kind::Offer => return Err(MessageError::Order),
        }
        let message::Answer {
            signed,
            signature: message::Bytes(signature),
        } = incoming.data()?;
        let Computer {
            introduction,
            by_code,
        } = self.computer;
        let Introduction {
            text, key, name, ..
        } = introduction;
        let parts = [
            text.as_bytes(),
            self.viewer.as_bytes(),
            self.signed.as_bytes(),
            signed.as_bytes(),
        ];
        if !key.signed(message::ANSWER, &parts, &Signature::from_bytes(&signature)) {
            return Err(MessageError::Signature);
        }
        let place = match serde_json::from_str(&signed)? {
            message::Answered {
                sdp: Some(sdp),
                occupied: None,
            } => Place::Given { sdp },
            message::Answered {
                sdp: None,
                occupied: Some(message::Occupied { name, key }),
            } => Place::Occupied(Occupied { name, key }),
            _ => return Err(MessageError::Unclear),
        };
        Ok(Read::Next(Answer {
            paired: by_code.then_some(Paired { key, name }),
            place,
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
