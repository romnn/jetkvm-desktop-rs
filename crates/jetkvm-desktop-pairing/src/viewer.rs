//! The part of the viewer.
//!
//! [`Introduction::read`] takes the first message of a computer, and each step gives the next one:
//!
//! - A computer that is known: [`Introduction::recognize`], [`Computer::offer`], [`Offer::read`].
//! - One to pair with: [`Introduction::pair`], [`Pairing::read`], [`Computer::offer`],
//!   [`Offer::read`].
//!
//! A computer that has a password sends a [`Challenge`] first when the viewer has one too, and
//! [`Challenge::prove`] gives the offer back, whose next message is the proof.

use std::fmt;
use std::time::Duration;

use ed25519_dalek::Signature;
use semver::Version;
use sha2::{Digest as _, Sha512};

use crate::message::{self, Incoming, Kind, MessageError};
use crate::opaque::{self, Profile, Step, ViewerState};
use crate::{Code, KeyPair, Name, Paired, Password, PublicKey, Read};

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
    /// The one to prove there, which no computer gets that a code has just paired.
    password: Option<Password>,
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
pub struct Offer {
    computer: Computer,
    viewer: PublicKey,
    signed: String,
    message: String,
    proof: PasswordProof,
}

/// How far the viewer is with proving that it knows the password.
pub(crate) enum PasswordProof {
    /// It has said that it has none.
    NoPassword,
    /// The offer has the first message.
    Begun(Box<ViewerState>),
    /// The last message is on its way.
    Sent,
}

/// What a computer replies to an offer.
#[derive(Debug)]
pub enum Reply {
    /// Its answer, which ends the exchange.
    Answer(Answer),
    /// It wants the proof that the viewer knows the password.
    Challenge(Box<Challenge>),
}

/// The proof of a computer that it has a password, before the viewer knows whether it is the same one.
pub struct Challenge {
    offer: Offer,
    state: Box<ViewerState>,
    ke2: [u8; opaque::KE2],
    context: Vec<u8>,
}

/// The computer has another password.
///
/// It has proved its key by then, so the password is wrong at every address of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the password did not work")]
pub struct WrongPassword;

/// What a computer answered, and signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The computer to save, when a code has just paired it, whoever has its place.
    pub paired: Option<Paired>,
    /// What becomes of the viewer there.
    pub place: Place,
}

/// Who has the one place at a computer, or why it does not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// This viewer.
    Given {
        /// The session description of the computer.
        sdp: String,
    },
    /// Another viewer has it, and the computer closes the connection.
    Occupied(Occupied),
    /// The computer asks for a password and the viewer had none, and the computer closes the connection.
    PasswordRequired,
    /// The viewer has to wait this long before it tries the password again, and the computer closes the
    /// connection.
    RetryAfter(Duration),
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
            Kind::Pair | Kind::Offer | Kind::Password | Kind::Answer => {
                return Err(MessageError::Order.into());
            }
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
    /// The computer that has it gets the proof that the viewer knows this `password`, if it asks for one.
    ///
    /// # Errors
    ///
    /// Returns [`AnotherKey`] when they differ.
    pub fn recognize(
        self,
        known: &PublicKey,
        password: Option<Password>,
    ) -> Result<Computer, AnotherKey> {
        if self.key == *known {
            Ok(Computer {
                introduction: self,
                by_code: false,
                password,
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
        let started = ViewerState::start(Profile::Code, code.as_str().as_bytes());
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
            Kind::DeviceMetadata | Kind::Offer | Kind::Password | Kind::Answer => {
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
                password: None,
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
    ///
    /// # Panics
    ///
    /// Panics when the viewer has a password and the system no random numbers.
    #[must_use]
    pub fn offer(self, viewer: &KeyPair, sdp: &str, take_over: Option<&Occupied>) -> Offer {
        self.make_offer(viewer, sdp, take_over.map(|other| other.key), false)
    }

    /// Makes an offer that asks for the place only if nobody is connected, not even another viewer
    /// with the same key.
    ///
    /// # Panics
    ///
    /// Panics when the viewer has a password and the system no random numbers.
    #[must_use]
    pub fn offer_if_free(self, viewer: &KeyPair, sdp: &str) -> Offer {
        self.make_offer(viewer, sdp, None, true)
    }

    fn make_offer(
        mut self,
        viewer: &KeyPair,
        sdp: &str,
        take_over: Option<PublicKey>,
        if_free: bool,
    ) -> Offer {
        let mut proof = PasswordProof::NoPassword;
        let mut offered = message::OfferedPassword::default();
        if let Some(password) = self.password.take() {
            let started = ViewerState::start(Profile::Password, password.as_bytes());
            #[expect(
                clippy::expect_used,
                reason = "OPAQUE refuses only a password that is empty or longer than 64 KiB"
            )]
            let Step { message, state } = started.expect("a password has 1 to 1024 bytes");
            proof = PasswordProof::Begun(Box::new(state));
            offered.message = Some(message::Bytes(message));
        }
        let offered = message::Offered {
            sdp: sdp.to_owned(),
            take_over,
            if_free,
            password: Some(offered),
        };
        self.sign(viewer, &offered, proof)
    }

    pub(crate) fn sign(
        self,
        viewer: &KeyPair,
        offered: &message::Offered,
        proof: PasswordProof,
    ) -> Offer {
        let signed = message::json(offered);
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
            proof,
        }
    }
}

impl Offer {
    /// The message to send: the offer, or the proof after [`Challenge::prove`].
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Reads the reply.
    ///
    /// # Errors
    ///
    /// Fails when the message is malformed or out of order, or the known computer did not sign it as
    /// the answer to this offer.
    pub fn read(self, text: &str) -> Result<Read<Reply, Self>, MessageError> {
        let incoming = Incoming::read(text)?;
        match incoming.kind {
            Kind::Answer => {
                let answer = self.read_answer(&incoming)?;
                Ok(Read::Next(Reply::Answer(answer)))
            }
            Kind::Password => {
                let challenge = self.read_challenge(&incoming)?;
                Ok(Read::Next(Reply::Challenge(Box::new(challenge))))
            }
            Kind::Unknown => Ok(Read::Unknown(self)),
            Kind::DeviceMetadata | Kind::Pair | Kind::Offer => Err(MessageError::Order),
        }
    }

    fn read_challenge(self, incoming: &Incoming) -> Result<Challenge, MessageError> {
        let PasswordProof::Begun(state) = self.proof else {
            return Err(MessageError::Order);
        };
        let message::Challenge {
            message: message::Bytes(ke2),
            signature: message::Bytes(signature),
        } = incoming.data()?;
        let Introduction { text, key, .. } = &self.computer.introduction;
        let (text, viewer) = (text.as_bytes(), self.viewer.as_bytes());
        let hash = Sha512::digest(&self.signed);
        let signature = Signature::from_bytes(&signature);
        if !key.signed(message::PASSWORD, &[text, viewer, &hash, &ke2], &signature) {
            return Err(MessageError::Signature);
        }
        Ok(Challenge {
            context: message::joined(message::PASSWORD, &[text, viewer, &hash]),
            offer: Self {
                proof: PasswordProof::Sent,
                ..self
            },
            state,
            ke2,
        })
    }

    fn read_answer(self, incoming: &Incoming) -> Result<Answer, MessageError> {
        let message::Answer {
            signed,
            signature: message::Bytes(signature),
        } = incoming.data()?;
        let Computer {
            introduction,
            by_code,
            ..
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
                password_required: None,
                retry_after: None,
            } => Place::Given { sdp },
            message::Answered {
                sdp: None,
                occupied: Some(message::Occupied { name, key }),
                password_required: None,
                retry_after: None,
            } => Place::Occupied(Occupied { name, key }),
            message::Answered {
                sdp: None,
                occupied: None,
                password_required: Some(true),
                retry_after: None,
            } if matches!(self.proof, PasswordProof::NoPassword) => Place::PasswordRequired,
            message::Answered {
                sdp: None,
                occupied: None,
                password_required: None,
                retry_after: Some(seconds @ 1..=300),
            } if matches!(self.proof, PasswordProof::Begun(_)) => {
                Place::RetryAfter(Duration::from_secs(seconds))
            }
            _ => return Err(MessageError::Unclear),
        };
        Ok(Answer {
            paired: by_code.then_some(Paired { key, name }),
            place,
        })
    }
}

impl Challenge {
    /// Checks that the computer has the password of the viewer, and returns the offer with the proof as its
    /// next message.
    ///
    /// This stretches the password, which takes a while.
    ///
    /// # Errors
    ///
    /// Returns [`WrongPassword`] when the computer has another one.
    /// The viewer then sends nothing more.
    pub fn prove(self) -> Result<Offer, WrongPassword> {
        let Self {
            offer,
            state,
            ke2,
            context,
        } = self;
        let ke3 = state.finish(&ke2, &context).map_err(|_| WrongPassword)?;
        let message = message::Bytes(ke3);
        Ok(Offer {
            message: message::encode(Kind::Password, message::Exchanged { message }),
            ..offer
        })
    }
}

/// Shows whom it is for, and nothing of what is in it.
impl fmt::Debug for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Offer")
            .field("computer", &self.computer)
            .finish_non_exhaustive()
    }
}

/// Shows nothing of the password or of what it is checked with.
impl fmt::Debug for Challenge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Challenge")
            .field("offer", &self.offer)
            .finish_non_exhaustive()
    }
}

impl Occupied {
    /// What the computer calls the other viewer.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }
}
