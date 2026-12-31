//! The part of OS Services.
//!
//! [`Connection::new`] begins each connection, with the password of the computer if it has one, and each
//! step gives the next one:
//!
//! - A viewer that is known: [`Connection::read`], [`UncheckedOffer::check`].
//! - One that pairs: [`Connection::read`], [`OpenCode::answer`], [`Exchange::read`],
//!   [`Proven::read`].
//!
//! Both lead to a [`Checked`], and on a computer with a password, a known viewer goes on with
//! [`PasswordRequest::answer`] and [`PasswordExchange::read`].
//! All of them end in an [`Offer`], so whoever has one knows that a known viewer made it, for this
//! connection, and knew the password if there is one.

mod password;
mod tries;

use std::fmt;
use std::sync::Arc;

use ed25519_dalek::Signature;
use rand::Rng as _;
use rand::rngs::OsRng;

use crate::message::{self, Incoming, Kind, MessageError, OfferedPassword};
use crate::opaque::{self, Profile, Registration, ServiceState, Step};
use crate::{Code, KeyPair, Name, Paired, PublicKey, Read};

pub use self::password::{
    PasswordExchange, PasswordExchangeError, PasswordRegistration, PasswordRegistrationError,
    PasswordRequest, TooEarly,
};
pub use self::tries::PasswordTries;

/// The most tries of a code, whoever makes them.
const TRIES: u8 = 3;

/// What a viewer from before there were passwords shows to its user.
const UPDATE: &str = "This computer asks for a password. Update jetkvm-desktop to connect";

/// A connection that begins, with the introduction of the service.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub struct Connection(Introduction);

/// The first message to a newcomer, and whose it is.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
struct Introduction {
    service: Arc<KeyPair>,
    text: String,
    /// What each viewer has to prove besides its key, until the check of its offer.
    password: Option<PasswordRegistration>,
}

/// What a newcomer wants.
#[derive(Debug)]
pub enum Message {
    /// To be known.
    Pair(PairRequest),
    /// To connect, as somebody who is known.
    Offer(UncheckedOffer),
}

/// A viewer that wants to be known.
pub struct PairRequest {
    introduction: Introduction,
    viewer: PublicKey,
    name: Name,
    /// Boxed, as it is larger than all else that a message can be.
    ke1: Box<opaque::Request>,
    context: Vec<u8>,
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

/// One try of a code, which waits for the viewer's proof.
pub struct Exchange {
    introduction: Introduction,
    viewer: PublicKey,
    name: Name,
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

/// A viewer that knows the code, and whose offer is due.
#[derive(Debug)]
pub struct Proven {
    introduction: Introduction,
    viewer: PublicKey,
    name: Name,
}

/// An offer that anybody can have sent.
pub struct UncheckedOffer {
    introduction: Introduction,
    viewer: PublicKey,
    signed: String,
    signature: Signature,
}

/// An offer that a known viewer signed, before anybody has looked whether there is a password.
struct SignedOffer {
    offer: Offer,
    password: Option<OfferedPassword>,
}

/// Why an offer does not count.
#[derive(Debug, thiserror::Error)]
pub enum OfferError {
    /// The viewer is not known, or did not sign the offer for this connection.
    ///
    /// Which of the two it was is nobody's business who gets refused.
    #[error("the viewer is not known here")]
    NotKnown,
    /// The computer has a password, and the viewer is from before there were any.
    ///
    /// Its text is the reason for the closing frame.
    #[error("{UPDATE}")]
    Outdated,
    /// The message does not follow the protocol.
    #[error(transparent)]
    Message(#[from] MessageError),
}

/// What follows an offer that a known viewer made for this connection.
#[derive(Debug)]
pub enum Checked {
    /// The viewer may connect.
    Offer(Offer),
    /// The viewer first has to prove that it knows the password, which one that a code has just paired
    /// never tries.
    Password(Box<PasswordRequest>),
    /// The viewer needs the password, and has none.
    PasswordRequired(PasswordRequired),
}

/// The end of a connection whose viewer has to come back with the password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordRequired {
    /// The viewer to save before the message goes out, when a code has just paired it.
    pub paired: Option<Paired>,
    /// The message that says so, after which the service closes the connection.
    pub message: String,
}

/// An offer that a known viewer made for this connection, on a computer without a password or with the right
/// one.
pub struct Offer {
    introduction: Introduction,
    viewer: PublicKey,
    signed: String,
    sdp: String,
    take_over: Option<PublicKey>,
    if_free: bool,
    paired: Option<Paired>,
}

impl Connection {
    /// Introduces `service`, a computer called `name` whose program has this `version`.
    ///
    /// Where it has a `password`, no viewer gets an [`Offer`] through without it.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    #[must_use]
    pub fn new(
        service: Arc<KeyPair>,
        name: Name,
        version: &str,
        password: Option<PasswordRegistration>,
    ) -> Self {
        Self::with_challenge(service, name, version, password, OsRng.r#gen())
    }

    pub(crate) fn with_challenge(
        service: Arc<KeyPair>,
        name: Name,
        version: &str,
        password: Option<PasswordRegistration>,
        challenge: [u8; 32],
    ) -> Self {
        let text = message::encode(
            Kind::DeviceMetadata,
            message::Metadata {
                device_version: version.to_owned(),
                source: message::SOURCE.to_owned(),
                key: service.public(),
                name,
                challenge: message::Bytes(challenge),
            },
        );
        Self(Introduction {
            service,
            text,
            password,
        })
    }

    /// What somebody without the key of the service sends who repeats its introduction `text`.
    #[cfg(test)]
    pub(crate) fn repeating(impostor: Arc<KeyPair>, text: String) -> Self {
        Self(Introduction {
            service: impostor,
            text,
            password: None,
        })
    }

    /// The message to send.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0.text
    }

    /// Reads what the newcomer wants.
    ///
    /// # Errors
    ///
    /// Fails when the message is malformed or out of order, which ends the connection.
    pub fn read(self, text: &str) -> Result<Read<Message, Self>, MessageError> {
        let incoming = Incoming::read(text)?;
        let Self(introduction) = self;
        Ok(match incoming.kind {
            Kind::Pair => Read::Next(Message::Pair(introduction.pair(&incoming)?)),
            Kind::Offer => Read::Next(Message::Offer(introduction.offer(&incoming)?)),
            Kind::Unknown => Read::Unknown(Self(introduction)),
            Kind::DeviceMetadata | Kind::Password | Kind::Answer => {
                return Err(MessageError::Order);
            }
        })
    }
}

impl Introduction {
    fn pair(self, incoming: &Incoming) -> Result<PairRequest, MessageError> {
        let message::Pair {
            key,
            name,
            message: message::Bytes(ke1),
        } = incoming.first_data()?;
        let parts = [self.text.as_bytes(), incoming.text.as_bytes()];
        Ok(PairRequest {
            context: message::joined(message::PAIR, &parts),
            introduction: self,
            viewer: key,
            name,
            ke1: Box::new(opaque::Request::read(&ke1).map_err(|_| MessageError::KeyExchange)?),
        })
    }

    fn offer(self, incoming: &Incoming) -> Result<UncheckedOffer, MessageError> {
        let message::Offer {
            key,
            signed,
            signature: message::Bytes(signature),
        } = incoming.data()?;
        Ok(UncheckedOffer {
            introduction: self,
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
        let registration = Registration::new(Profile::Code, code.as_str().as_bytes());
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
            introduction,
            viewer,
            name,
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
            introduction,
            viewer,
            name,
            state,
            context,
            message: message::encode(Kind::Pair, message::Exchanged { message }),
            code: Arc::clone(&self.tries),
        })
    }
}

impl Exchange {
    /// A try of `code` that has been answered, and has kept `state`.
    #[cfg(test)]
    pub(crate) fn resumed(code: &OpenCode, request: PairRequest, state: ServiceState) -> Self {
        Self {
            introduction: request.introduction,
            viewer: request.viewer,
            name: request.name,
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

    /// Reads the viewer's proof that it knows `code`, which then lets nobody else in.
    ///
    /// # Errors
    ///
    /// Returns [`PairError::NotValid`] when the viewer does not know the code, or `code` is over or
    /// not the one that this try began with.
    pub fn read(self, code: &mut OpenCode, text: &str) -> Result<Read<Proven, Self>, PairError> {
        let incoming = Incoming::read(text)?;
        match incoming.kind {
            Kind::Pair => {}
            Kind::Unknown => return Ok(Read::Unknown(self)),
            Kind::DeviceMetadata | Kind::Offer | Kind::Password | Kind::Answer => {
                return Err(MessageError::Order.into());
            }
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
        Ok(Read::Next(Proven {
            introduction: self.introduction,
            viewer: self.viewer,
            name: self.name,
        }))
    }
}

impl Proven {
    /// Reads the offer, which only the key that paired can make.
    ///
    /// Whoever sits in between could otherwise let the pairing pass and offer with a key of their
    /// own.
    /// On a computer that has a password, the pairing ends with [`Checked::PasswordRequired`].
    ///
    /// # Errors
    ///
    /// Returns [`OfferError::NotKnown`] when another key made the offer, or it is not signed for
    /// this connection, and [`OfferError::Outdated`] when the viewer can send no password but needs to.
    pub fn read(self, text: &str) -> Result<Read<Checked, Self>, OfferError> {
        let incoming = Incoming::read(text)?;
        match incoming.kind {
            Kind::Offer => {}
            Kind::Unknown => return Ok(Read::Unknown(self)),
            Kind::DeviceMetadata | Kind::Pair | Kind::Password | Kind::Answer => {
                return Err(MessageError::Order.into());
            }
        }
        let Self {
            introduction,
            viewer: key,
            name,
        } = self;
        let offer = introduction.offer(&incoming)?;
        let mut signed = offer.verify(|made_by| *made_by == key)?;
        // A pairing ends without the password, so that nobody tries one here.
        if let Some(OfferedPassword { message: Some(_) }) = signed.password {
            return Err(MessageError::Order.into());
        }
        signed.offer.paired = Some(Paired { key, name });
        Ok(Read::Next(signed.check()?))
    }
}

impl SignedOffer {
    /// Goes on as the computer asks, which depends on whether it has a password.
    fn check(self) -> Result<Checked, OfferError> {
        let Self {
            mut offer,
            password,
        } = self;
        let Some(registration) = offer.introduction.password.take() else {
            return Ok(Checked::Offer(offer));
        };
        let OfferedPassword { message } = password.ok_or(OfferError::Outdated)?;
        let Some(message::Bytes(ke1)) = message else {
            let message = offer.sign(&message::Answered {
                password_required: Some(true),
                ..message::Answered::default()
            });
            return Ok(Checked::PasswordRequired(PasswordRequired {
                paired: offer.paired,
                message,
            }));
        };
        let ke1 = opaque::Request::read(&ke1).map_err(|_| MessageError::KeyExchange)?;
        Ok(Checked::Password(Box::new(PasswordRequest {
            offer,
            ke1,
            registration,
        })))
    }
}

impl UncheckedOffer {
    /// Checks that `is_known` knows the viewer, and that it signed this offer for this connection, and
    /// then what it has of the password, if the computer has one.
    ///
    /// Nothing in the offer is read before the first two hold.
    ///
    /// # Errors
    ///
    /// Returns [`OfferError::NotKnown`] when one of these two does not hold, and
    /// [`OfferError::Outdated`] when the viewer can send no password but needs to.
    pub fn check(self, is_known: impl FnOnce(&PublicKey) -> bool) -> Result<Checked, OfferError> {
        self.verify(is_known)?.check()
    }

    fn verify(self, is_known: impl FnOnce(&PublicKey) -> bool) -> Result<SignedOffer, OfferError> {
        let Self {
            introduction,
            viewer,
            signed,
            signature,
        } = self;
        let parts = [
            introduction.text.as_bytes(),
            viewer.as_bytes(),
            signed.as_bytes(),
        ];
        if !is_known(&viewer) || !viewer.signed(message::OFFER, &parts, &signature) {
            return Err(OfferError::NotKnown);
        }
        let message::Offered {
            sdp,
            take_over,
            if_free,
            password,
        } = serde_json::from_str(&signed).map_err(MessageError::from)?;
        Ok(SignedOffer {
            offer: Offer {
                introduction,
                viewer,
                signed,
                sdp,
                take_over,
                if_free,
                paired: None,
            },
            password,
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

    /// The viewer to save before it gets an answer, when a code has just paired it.
    #[must_use]
    pub fn paired(&self) -> Option<&Paired> {
        self.paired.as_ref()
    }

    /// Whether the viewer gets the place that `connected` has: it did not ask to leave the place
    /// alone, and is the same one or its user agreed to replace exactly that one.
    #[must_use]
    pub fn may_replace(&self, connected: &PublicKey) -> bool {
        !self.if_free && (self.viewer == *connected || self.take_over.as_ref() == Some(connected))
    }

    /// The message that accepts the viewer, with the session description of the service.
    #[must_use]
    pub fn answer(self, sdp: &str) -> String {
        self.sign(&message::Answered {
            sdp: Some(sdp.to_owned()),
            ..message::Answered::default()
        })
    }

    /// The message that says which other viewer has the place.
    #[must_use]
    pub fn occupied(self, name: Name, key: PublicKey) -> String {
        self.sign(&message::Answered {
            occupied: Some(message::Occupied { name, key }),
            ..message::Answered::default()
        })
    }

    pub(crate) fn sign(&self, answered: &message::Answered) -> String {
        let signed = message::json(answered);
        let Introduction { service, text, .. } = &self.introduction;
        let parts = [
            text.as_bytes(),
            self.viewer.as_bytes(),
            self.signed.as_bytes(),
            signed.as_bytes(),
        ];
        let signature = service.sign(message::ANSWER, &parts);
        message::encode(
            Kind::Answer,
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
            .field("name", &self.name)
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
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Shows who made it, and nothing of what is in it.
impl fmt::Debug for UncheckedOffer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UncheckedOffer")
            .field("viewer", &self.viewer)
            .finish_non_exhaustive()
    }
}

/// Shows who made it, and nothing of what is in it.
impl fmt::Debug for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Offer")
            .field("viewer", &self.viewer)
            .field("paired", &self.paired)
            .finish_non_exhaustive()
    }
}
