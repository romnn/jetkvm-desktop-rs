//! The part of OS Services.
//!
//! [`Connection::new`] begins each connection.
//! An [`Offer`] comes only from [`UncheckedOffer::check`], so whoever has one knows that a known
//! viewer made it, for this connection.
//! To pair, an [`OpenCode`] answers a [`PairRequest`], and [`Exchange::finish`] says who knew the code.

use std::fmt;
use std::sync::Arc;

use ed25519_dalek::Signature;
use rand::Rng as _;
use rand::rngs::OsRng;

use crate::message::{self, Incoming, MessageError};
use crate::opaque::{self, Registration, ServiceState, Step};
use crate::{Code, KeyPair, Name, PublicKey};

/// The most tries of a code, whoever makes them.
const TRIES: u8 = 3;

/// One connection of a newcomer, which begins with the introduction of the service.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub struct Connection {
    introduction: Introduction,
    stage: Stage,
}

/// The first message to a newcomer, and whose it is.
#[derive(Debug, Clone)]
struct Introduction {
    service: Arc<KeyPair>,
    text: String,
}

/// What the newcomer has sent so far.
#[derive(Debug, Clone, Copy)]
enum Stage {
    Nothing,
    /// It wants to pair, with this key.
    Pair(PublicKey),
    Offer,
}

/// A message from a newcomer.
#[derive(Debug)]
pub enum Message {
    /// It wants to be known.
    Pair(PairRequest),
    /// It wants to connect.
    Offer(UncheckedOffer),
    /// One that this version does not know, and ignores.
    Other,
}

/// A viewer that wants to be known.
pub struct PairRequest {
    viewer: Viewer,
    /// Boxed, as it is larger than all else that a message can be.
    ke1: Box<opaque::Request>,
    context: Vec<u8>,
}

/// Who paired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    /// The key of the viewer.
    pub key: PublicKey,
    /// What it calls itself, which another viewer can do as well.
    pub name: Name,
}

/// A code that is shown.
///
/// Whoever holds it drops it when its time is over, and with it ends every try that is under way.
pub struct OpenCode {
    registration: Registration,
    tries_left: u8,
    /// Each try that is under way has a clone, by which it knows its code.
    tries: Arc<()>,
}

/// Nobody can begin a try any more: they are used up, or a viewer is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the code has no more tries")]
pub struct UsedUp;

/// One try of a code, which waits for the viewer.
pub struct Exchange {
    viewer: Viewer,
    state: ServiceState,
    context: Vec<u8>,
    message: String,
    code: Arc<()>,
}

/// Why a viewer that tried a code is not known now.
#[derive(Debug, thiserror::Error)]
pub enum PairError {
    /// The message does not follow the protocol.
    #[error(transparent)]
    Message(#[from] MessageError),
    /// The viewer does not know the code, or another one was let in with it, or another code is
    /// shown by now.
    #[error("the code is not valid")]
    NotValid,
}

/// An offer that anybody can have sent.
#[derive(Debug)]
pub struct UncheckedOffer {
    introduction: Introduction,
    /// The key with which it wanted to pair on this connection, if it did.
    paired_as: Option<PublicKey>,
    viewer: PublicKey,
    signed: String,
    signature: Signature,
}

/// Why an offer does not count.
#[derive(Debug, thiserror::Error)]
pub enum OfferError {
    /// The viewer is not known, or did not sign the offer for this connection.
    ///
    /// Which of the two it was is nobody's business who gets refused.
    #[error("the viewer is not known here")]
    NotKnown,
    /// A known viewer signed something that is no offer.
    #[error("malformed offer")]
    Malformed(#[from] serde_json::Error),
}

/// An offer that a known viewer made for this connection.
#[derive(Debug)]
pub struct Offer {
    introduction: Introduction,
    viewer: PublicKey,
    signed: String,
    sdp: String,
    take_over: Option<PublicKey>,
}

impl Connection {
    /// Introduces `service`, a computer called `name` whose program has this `version`.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    #[must_use]
    pub fn new(service: Arc<KeyPair>, name: Name, version: &str) -> Self {
        Self::with_challenge(service, name, version, OsRng.r#gen())
    }

    pub(crate) fn with_challenge(
        service: Arc<KeyPair>,
        name: Name,
        version: &str,
        challenge: [u8; 32],
    ) -> Self {
        let text = message::encode(
            "device-metadata",
            message::Metadata {
                device_version: version.to_owned(),
                source: "guest".to_owned(),
                key: service.public(),
                name,
                challenge: message::Bytes(challenge),
            },
        );
        Self {
            introduction: Introduction { service, text },
            stage: Stage::Nothing,
        }
    }

    /// What somebody without the key of the service sends who repeats its introduction `text`.
    #[cfg(test)]
    pub(crate) fn repeating(impostor: Arc<KeyPair>, text: String) -> Self {
        Self {
            introduction: Introduction {
                service: impostor,
                text,
            },
            stage: Stage::Nothing,
        }
    }

    /// The message to send.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.introduction.text
    }

    /// Reads a message of the newcomer: one that begins a pairing, or its one offer.
    ///
    /// # Errors
    ///
    /// Fails when it is malformed or out of order, which ends the connection.
    pub fn read(&mut self, text: &str) -> Result<Message, MessageError> {
        let incoming = Incoming::read(text, message::LONGEST)?;
        match incoming.kind.as_str() {
            "pair" => self.read_pair(text).map(Message::Pair),
            "offer" => self.read_offer(&incoming).map(Message::Offer),
            _ => Ok(Message::Other),
        }
    }

    fn read_pair(&mut self, text: &str) -> Result<PairRequest, MessageError> {
        if !matches!(self.stage, Stage::Nothing) {
            return Err(MessageError::Order);
        }
        let message::Pair {
            key,
            name,
            message: message::Bytes(ke1),
        } = Incoming::read(text, message::LONGEST_FIRST)?.data()?;
        self.stage = Stage::Pair(key);
        let parts = [self.introduction.text.as_bytes(), text.as_bytes()];
        Ok(PairRequest {
            viewer: Viewer { key, name },
            ke1: Box::new(opaque::Request::read(&ke1).map_err(|_| MessageError::KeyExchange)?),
            context: message::joined(message::PAIR, &parts),
        })
    }

    fn read_offer(&mut self, incoming: &Incoming) -> Result<UncheckedOffer, MessageError> {
        let paired_as = match self.stage {
            Stage::Nothing => None,
            Stage::Pair(key) => Some(key),
            Stage::Offer => return Err(MessageError::Order),
        };
        self.stage = Stage::Offer;
        let message::Offer {
            key,
            signed,
            signature: message::Bytes(signature),
        } = incoming.data()?;
        Ok(UncheckedOffer {
            introduction: self.introduction.clone(),
            paired_as,
            viewer: key,
            signed,
            signature: Signature::from_bytes(&signature),
        })
    }
}

impl OpenCode {
    /// Makes `code` one that a viewer can pair with.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    #[must_use]
    pub fn new(code: &Code) -> Self {
        let registration = Registration::new(code);
        #[expect(
            clippy::expect_used,
            reason = "OPAQUE refuses only a password that is empty or longer than 64 KiB"
        )]
        Self::with_registration(registration.expect("a code has eight digits"))
    }

    pub(crate) fn with_registration(registration: Registration) -> Self {
        Self {
            registration,
            tries_left: TRIES,
            tries: Arc::default(),
        }
    }

    /// Counts a try, and answers it.
    ///
    /// The answer tells the viewer whether it has the right code, so nothing takes the count back.
    ///
    /// # Errors
    ///
    /// Returns [`UsedUp`] when nobody can begin any more.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    pub fn answer(&mut self, request: PairRequest) -> Result<Exchange, UsedUp> {
        let PairRequest {
            viewer,
            ke1,
            context,
        } = request;
        self.tries_left = self.tries_left.checked_sub(1).ok_or(UsedUp)?;
        let answered = self.registration.answer(*ke1, &context);
        #[expect(
            clippy::expect_used,
            reason = "OPAQUE refuses only a context of 64 KiB, and this one has two messages of 4 KiB"
        )]
        let Step { message, state } = answered.expect("the context has room");
        let message = message::Bytes(message);
        Ok(Exchange {
            viewer,
            state,
            context,
            message: message::encode("pair", message::Exchanged { message }),
            code: Arc::clone(&self.tries),
        })
    }
}

impl Exchange {
    /// A try of `code` that has been answered, and has kept `state`.
    #[cfg(test)]
    pub(crate) fn resumed(code: &OpenCode, request: PairRequest, state: ServiceState) -> Self {
        Self {
            viewer: request.viewer,
            state,
            context: request.context,
            message: String::new(),
            code: Arc::clone(&code.tries),
        }
    }

    /// The message to send.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Reads the next message, and returns the viewer when it knew the code.
    ///
    /// `code` then lets nobody else in.
    /// Returns `None` when the message is one that this version does not know.
    ///
    /// # Errors
    ///
    /// Returns [`PairError::NotValid`] when the viewer does not know the code, or `code` is over or
    /// not the one that this try began with.
    pub fn finish(&self, code: &mut OpenCode, text: &str) -> Result<Option<Viewer>, PairError> {
        let incoming = Incoming::read(text, message::LONGEST)?;
        if incoming.kind != "pair" {
            return Ok(None);
        }
        let message::Exchanged {
            message: message::Bytes(ke3),
        } = incoming.data()?;
        if !Arc::ptr_eq(&self.code, &code.tries) {
            return Err(PairError::NotValid);
        }
        self.state
            .finish(&ke3, &self.context)
            .map_err(|_| PairError::NotValid)?;
        // The other tries that are under way belong to no code any more.
        code.tries_left = 0;
        code.tries = Arc::default();
        Ok(Some(self.viewer.clone()))
    }
}

impl UncheckedOffer {
    /// Checks that `is_known` knows the viewer, and that it signed this offer for this connection.
    ///
    /// A viewer that has just paired on this connection is known too.
    /// After a message that began to pair, only the key in that one counts, whatever `is_known` says:
    /// whoever sits in between could otherwise let the pairing pass and offer with a key of their own.
    ///
    /// Nothing in the offer is read before all of that holds.
    ///
    /// # Errors
    ///
    /// Returns [`OfferError::NotKnown`] when it does not hold.
    pub fn check(self, is_known: impl FnOnce(&PublicKey) -> bool) -> Result<Offer, OfferError> {
        let Self {
            introduction,
            paired_as,
            viewer,
            signed,
            signature,
        } = self;
        let parts = [
            introduction.text.as_bytes(),
            viewer.as_bytes(),
            signed.as_bytes(),
        ];
        let another = paired_as.is_some_and(|key| key != viewer);
        if another || !is_known(&viewer) || !viewer.signed(message::OFFER, &parts, &signature) {
            return Err(OfferError::NotKnown);
        }
        let message::Offered { sdp, take_over } = serde_json::from_str(&signed)?;
        Ok(Offer {
            introduction,
            viewer,
            signed,
            sdp,
            take_over,
        })
    }
}

impl Offer {
    /// The key of the viewer that made it.
    #[must_use]
    pub fn viewer(&self) -> PublicKey {
        self.viewer
    }

    /// The viewer's session description.
    #[must_use]
    pub fn sdp(&self) -> &str {
        &self.sdp
    }

    /// Whether the viewer gets the place that `connected` has: it is the same one, or its user
    /// agreed to replace exactly that one.
    #[must_use]
    pub fn may_replace(&self, connected: &PublicKey) -> bool {
        self.viewer == *connected || self.take_over.as_ref() == Some(connected)
    }

    /// The message that accepts the viewer, with the session description of the service.
    #[must_use]
    pub fn answer(&self, sdp: &str) -> String {
        self.sign(&message::Answered {
            sdp: Some(sdp.to_owned()),
            ..message::Answered::default()
        })
    }

    /// The message that says which other viewer has the place.
    #[must_use]
    pub fn occupied(&self, name: Name, key: PublicKey) -> String {
        self.sign(&message::Answered {
            occupied: Some(message::Occupied { name, key }),
            ..message::Answered::default()
        })
    }

    pub(crate) fn sign(&self, answered: &message::Answered) -> String {
        let signed = message::json(answered);
        let Introduction { service, text } = &self.introduction;
        let parts = [
            text.as_bytes(),
            self.viewer.as_bytes(),
            self.signed.as_bytes(),
            signed.as_bytes(),
        ];
        let signature = service.sign(message::ANSWER, &parts);
        message::encode(
            "answer",
            message::Answer {
                signed,
                signature: message::Bytes(signature.to_bytes()),
            },
        )
    }
}

/// Shows who asks, and nothing of the exchange.
impl fmt::Debug for PairRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PairRequest")
            .field("viewer", &self.viewer)
            .finish_non_exhaustive()
    }
}

/// Shows nothing of the code.
impl fmt::Debug for OpenCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenCode")
            .field("tries_left", &self.tries_left)
            .finish_non_exhaustive()
    }
}

/// Shows who tries, and nothing of the exchange.
impl fmt::Debug for Exchange {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Exchange")
            .field("viewer", &self.viewer)
            .finish_non_exhaustive()
    }
}
