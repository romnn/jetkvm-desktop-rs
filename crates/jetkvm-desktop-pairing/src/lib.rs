//! The exchange by which the viewer and OS Services, the *service*, know each other.
//!
//! Each side has a lasting [`KeyPair`] and connects only with a [`PublicKey`] that it knows.
//! ADR 38 in this repository specifies the messages, and why they are as they are, and ADR 90 those for the
//! [`Password`] that a computer can ask for besides.
//!
//! The crate has both roles, [`viewer`] and [`service`], and does no input or output: the text of a
//! WebSocket message goes in, and the text of the next one comes out.
//! Where the keys and the lists of known keys are kept is up to each program.
//!
//! Each message that is read gives the next step, or the same one again after a message that this
//! version does not know ([`Read`]).
//!
//! # Examples
//!
//! A code introduces a viewer, which then connects:
//!
//! ```
//! use std::sync::Arc;
//! use color_eyre::eyre::{self, OptionExt as _};
//! use jetkvm_desktop_pairing::{Code, KeyPair, Name, Read, service, viewer};
//!
//! /// A program goes on to the next message in place of the error.
//! fn next<Next, Same>(read: Read<Next, Same>) -> eyre::Result<Next> {
//!     match read {
//!         Read::Next(next) => Ok(next),
//!         Read::Unknown(_) => Err(eyre::eyre!("unknown message")),
//!     }
//! }
//!
//! # fn main() -> eyre::Result<()> {
//! let laptop = KeyPair::generate();
//! let office = Arc::new(KeyPair::generate());
//! let code = Code::random();
//! let mut open = service::OpenCode::new(&code);
//!
//! // The service introduces itself, and the viewer does not know its key.
//! let connection = service::Connection::new(office, Name::new("office")?, "1.0.0");
//! let own = semver::Version::new(1, 0, 0);
//! let introduction = viewer::Introduction::read(connection.message(), &own)?;
//! let introduction = introduction.ok_or_eyre("unknown message")?;
//! let pairing = introduction.pair(&laptop, &Name::new("laptop")?, &code);
//!
//! // The service counts the try, and answers.
//! let service::Message::Pair(request) = next(connection.read(pairing.message())?)? else {
//!     return Err(eyre::eyre!("it does not want to pair"));
//! };
//! let exchange = open.answer(request)?;
//!
//! // The viewer sees that the computer knows the code, and sends its own proof and its offer.
//! let viewer::Proof { message, computer } = next(pairing.read(exchange.message())?)?;
//! let sent = computer.offer(&laptop, "the viewer's SDP", None);
//! let proven = next(exchange.read(&mut open, &message)?)?;
//! // This computer has no password.
//! let service::Checked::Offer(offer) = next(proven.read(sent.message(), None)?)? else {
//!     return Err(eyre::eyre!("it asks for a password"));
//! };
//!
//! // The service saves the viewer, and then answers.
//! assert_eq!(offer.paired().map(|viewer| viewer.key()), Some(laptop.public()));
//! assert_eq!(offer.sdp(), "the viewer's SDP");
//! let answer = offer.answer("the service's SDP");
//!
//! // The viewer saves the computer, whoever has the place.
//! let viewer::Reply::Answer(viewer::Answer { paired, place }) = next(sent.read(&answer)?)? else {
//!     return Err(eyre::eyre!("it asks for a password"));
//! };
//! assert_eq!(paired.map(|computer| computer.name().clone()), Some(Name::new("office")?));
//! assert_eq!(place, viewer::Place::Given { sdp: "the service's SDP".into() });
//! # Ok(())
//! # }
//! ```
//!
//! A viewer that is known compares the key, and the service looks for it in its lists.
//! This computer also has a password, without which the first check would give the offer:
//!
//! ```
//! # use std::sync::Arc;
//! # use std::time::Instant;
//! # use color_eyre::eyre::{self, OptionExt as _};
//! # use jetkvm_desktop_pairing::{KeyPair, Name, Password, Read, service, viewer};
//! # fn next<Next, Same>(read: Read<Next, Same>) -> eyre::Result<Next> {
//! #     match read {
//! #         Read::Next(next) => Ok(next),
//! #         Read::Unknown(_) => Err(eyre::eyre!("unknown message")),
//! #     }
//! # }
//! # fn main() -> eyre::Result<()> {
//! # let laptop = KeyPair::generate();
//! # let office = Arc::new(KeyPair::generate());
//! # let (known_computer, known_viewer) = (office.public(), laptop.public());
//! # let connection = service::Connection::new(office, Name::new("office")?, "1.0.0");
//! # let own = semver::Version::new(1, 0, 0);
//! # let introduction = viewer::Introduction::read(connection.message(), &own)?;
//! # let introduction = introduction.ok_or_eyre("unknown message")?;
//! let password = Password::new("open sesame")?;
//! let registration = service::PasswordRegistration::new(&password);
//! let mut tries = service::PasswordTries::default();
//!
//! let computer = introduction.recognize(&known_computer, Some(password))?;
//! let sent = computer.offer(&laptop, "the viewer's SDP", None);
//!
//! let service::Message::Offer(offer) = next(connection.read(sent.message())?)? else {
//!     return Err(eyre::eyre!("no offer"));
//! };
//! let checked = offer.check(|key| *key == known_viewer, Some(&registration))?;
//! let service::Checked::Password(request) = checked else {
//!     return Err(eyre::eyre!("no password"));
//! };
//! let exchange = request.answer(&mut tries, Instant::now())?;
//!
//! // The viewer sees that the computer has the same password, and sends its proof.
//! let viewer::Reply::Challenge(challenge) = next(sent.read(exchange.message())?)? else {
//!     return Err(eyre::eyre!("it asks for no password"));
//! };
//! let sent = challenge.prove()?;
//!
//! let offer = next(exchange.read(&mut tries, sent.message())?)?;
//! let answer = offer.answer("the service's SDP");
//! # assert!(matches!(next(sent.read(&answer)?)?, viewer::Reply::Answer(_)));
//! # Ok(())
//! # }
//! ```

mod code;
mod key;
mod message;
mod name;
mod opaque;
mod password;
pub mod service;
#[cfg(test)]
mod tests;
pub mod viewer;

pub use self::code::{Code, CodeError};
pub use self::key::{KeyError, KeyPair, PublicKey};
pub use self::message::MessageError;
pub use self::name::{Name, NameError};
pub use self::password::{Password, PasswordError};

/// What reading a message leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read<Next, Same> {
    /// The step after the message that was due.
    Next(Next),
    /// The same step again, which reads the message after one that this version does not know.
    Unknown(Same),
}

/// The other side, once a code has paired the two: what is to be saved.
///
/// Only a complete pairing makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paired {
    key: PublicKey,
    name: Name,
}

impl Paired {
    /// Its key.
    #[must_use]
    pub fn key(&self) -> PublicKey {
        self.key
    }

    /// What it calls itself, which others can do as well.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }
}
