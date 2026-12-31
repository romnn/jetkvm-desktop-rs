//! The steps between an offer and its answer on a computer that has a password.

use std::fmt;
use std::str::FromStr;
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use sha2::{Digest as _, Sha512};
use zeroize::Zeroizing;

use super::{Offer, PasswordTries};
use crate::message::{self, Incoming, Kind, MessageError};
use crate::opaque::{self, Profile, Registration, ServiceState, Step};
use crate::{Password, Read};

/// What the service has of the password of its computer, by which it checks one.
///
/// Its text, from [`Self::to_text`], is what a program keeps in a file that only its user can read, as it
/// allows guessing the password.
#[derive(Clone)]
pub struct PasswordRegistration(
    /// Boxed, as it is large and goes along with the steps of a connection.
    Box<Registration>,
);

/// A text that is no [`PasswordRegistration`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a registration of a password")]
pub struct PasswordRegistrationError;

impl PasswordRegistration {
    /// Registers `password`, with new random numbers each time.
    ///
    /// This stretches the password, which takes a while.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    #[must_use]
    pub fn new(password: &Password) -> Self {
        let registration = Registration::new(Profile::Password, password.as_bytes());
        #[expect(
            clippy::expect_used,
            reason = "OPAQUE refuses only a password that is empty or longer than 64 KiB"
        )]
        Self(Box::new(
            registration.expect("a password has 1 to 1024 bytes"),
        ))
    }

    /// The secret text for the key file, which [`str::parse`] reads again.
    #[must_use]
    pub fn to_text(&self) -> Zeroizing<String> {
        Zeroizing::new(BASE64.encode(&*self.0.to_bytes()))
    }
}

impl FromStr for PasswordRegistration {
    type Err = PasswordRegistrationError;

    fn from_str(text: &str) -> Result<Self, PasswordRegistrationError> {
        let bytes = BASE64.decode(text).map(Zeroizing::new);
        let bytes = bytes.map_err(|_| PasswordRegistrationError)?;
        let (setup, record) = bytes
            .split_at_checked(opaque::SETUP)
            .filter(|(_, record)| record.len() == opaque::RECORD)
            .ok_or(PasswordRegistrationError)?;
        Registration::read(Profile::Password, setup, record)
            .map(|registration| Self(Box::new(registration)))
            .map_err(|_| PasswordRegistrationError)
    }
}

/// A known viewer that wants to prove that it knows the password.
pub struct PasswordRequest {
    /// It is handed out only after the proof.
    pub(super) offer: Offer,
    pub(super) ke1: opaque::Request,
    pub(super) registration: PasswordRegistration,
}

/// A viewer has to wait before it tries the password again.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the viewer tries the password too early")]
pub struct TooEarly {
    /// The message that says how long, after which the service closes the connection.
    pub message: String,
}

/// One try of the password, which waits for the viewer's proof.
pub struct PasswordExchange {
    offer: Offer,
    state: ServiceState,
    context: Vec<u8>,
    message: String,
}

/// Why a viewer did not prove that it knows the password.
#[derive(Debug, thiserror::Error)]
pub enum PasswordExchangeError {
    /// The message does not follow the protocol.
    #[error(transparent)]
    Message(#[from] MessageError),
    /// The proof does not fit.
    #[error("the proof of the password does not fit")]
    NoProof,
}

impl PasswordRequest {
    /// Counts a try in `tries`, and answers it, if the viewer may make one `now`.
    ///
    /// The answer tells the viewer whether it has the right password, so only its proof takes the count
    /// back.
    ///
    /// # Errors
    ///
    /// Returns [`TooEarly`] when the viewer has to wait, which counts no try.
    ///
    /// # Panics
    ///
    /// Panics when the system has no random numbers.
    pub fn answer(
        self,
        tries: &mut PasswordTries,
        now: Instant,
    ) -> Result<PasswordExchange, TooEarly> {
        let Self {
            offer,
            ke1,
            registration: PasswordRegistration(registration),
        } = self;
        if let Err(seconds) = tries.begin(offer.viewer, now) {
            let message = offer.sign(&message::Answered {
                retry_after: Some(seconds),
                ..message::Answered::default()
            });
            return Err(TooEarly { message });
        }
        let context = context(&offer);
        let answered = registration.answer(ke1, &context);
        #[expect(
            clippy::expect_used,
            reason = "OPAQUE refuses only a context of 64 KiB, and this one has a message of 4 KiB"
        )]
        let step = answered.expect("the context has room");
        Ok(PasswordExchange::new(offer, context, step))
    }

    /// The exchange in which the service has sent and kept `step`.
    #[cfg(test)]
    pub(crate) fn resumed(self, step: Step<ServiceState, { opaque::KE2 }>) -> PasswordExchange {
        let context = context(&self.offer);
        PasswordExchange::new(self.offer, context, step)
    }
}

/// OPAQUE's context, by which a proof counts for this offer alone.
fn context(offer: &Offer) -> Vec<u8> {
    let parts = [
        offer.introduction.text.as_bytes(),
        offer.viewer.as_bytes(),
        &Sha512::digest(&offer.signed),
    ];
    message::joined(message::PASSWORD, &parts)
}

impl PasswordExchange {
    fn new(offer: Offer, context: Vec<u8>, step: Step<ServiceState, { opaque::KE2 }>) -> Self {
        let Step { message, state } = step;
        let parts = [
            offer.introduction.text.as_bytes(),
            offer.viewer.as_bytes(),
            &Sha512::digest(&offer.signed),
            &message,
        ];
        let signature = offer.introduction.service.sign(message::PASSWORD, &parts);
        let challenge = message::Challenge {
            message: message::Bytes(message),
            signature: message::Bytes(signature.to_bytes()),
        };
        Self {
            offer,
            state,
            context,
            message: message::encode(Kind::Password, challenge),
        }
    }

    /// The message to send.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Reads the viewer's proof that it knows the password, which ends its count in `tries`.
    ///
    /// # Errors
    ///
    /// Returns [`PasswordExchangeError::NoProof`] when the viewer does not know the password.
    pub fn read(
        self,
        tries: &mut PasswordTries,
        text: &str,
    ) -> Result<Read<Offer, Self>, PasswordExchangeError> {
        let incoming = Incoming::read(text)?;
        match incoming.kind {
            Kind::Password => {}
            Kind::Unknown => return Ok(Read::Unknown(self)),
            Kind::DeviceMetadata | Kind::Pair | Kind::Offer | Kind::Answer => {
                return Err(MessageError::Order.into());
            }
        }
        let message::Exchanged {
            message: message::Bytes(ke3),
        } = incoming.data()?;
        self.state
            .finish(&ke3, &self.context)
            .map_err(|_| PasswordExchangeError::NoProof)?;
        tries.end(&self.offer.viewer);
        Ok(Read::Next(self.offer))
    }
}

/// Shows nothing of the password or of what it is checked with.
impl fmt::Debug for PasswordRegistration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PasswordRegistration(…)")
    }
}

/// Shows who asks, and nothing of the offer or the exchange.
impl fmt::Debug for PasswordRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PasswordRequest")
            .field("viewer", &self.offer.viewer)
            .finish_non_exhaustive()
    }
}

/// Shows who tries, and nothing of the offer or the exchange.
impl fmt::Debug for PasswordExchange {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PasswordExchange")
            .field("viewer", &self.offer.viewer)
            .finish_non_exhaustive()
    }
}
