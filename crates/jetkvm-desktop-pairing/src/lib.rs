//! The exchange by which the viewer and OS Services, the *service*, know each other.
//!
//! Each side has a lasting [`KeyPair`] and connects only with a [`PublicKey`] that it knows.
//! ADR 38 in this repository specifies the messages, and why they are as they are.
//!
//! The crate has both roles, [`viewer`] and [`service`], and does no input or output: the text of a
//! WebSocket message goes in, and the text of the next one comes out.
//! Where the keys and the lists of known keys are kept is up to each program.
//!
//! # Examples
//!
//! A code introduces a viewer, which then connects:
//!
//! ```
//! use std::sync::Arc;
//! use jetkvm_desktop_pairing::{Code, KeyPair, Name, service, viewer};
//!
//! # fn main() -> color_eyre::eyre::Result<()> {
//! let laptop = KeyPair::generate();
//! let office = Arc::new(KeyPair::generate());
//! let code = Code::random();
//! let mut open = service::OpenCode::new(&code);
//!
//! // The service introduces itself, and the viewer does not know its key.
//! let mut connection = service::Connection::new(office, Name::new("office")?, "1.0.0");
//! let introduction = viewer::Introduction::read(connection.message())?;
//! let pairing = introduction.pair(&laptop, &Name::new("laptop")?, &code);
//!
//! // The service counts the try, and answers.
//! let service::Message::Pair(request) = connection.read(pairing.message())? else {
//!     color_eyre::eyre::bail!("it does not want to pair");
//! };
//! let exchange = open.answer(request)?;
//! let Some(viewer::Paired { message, computer }) = pairing.finish(exchange.message())? else {
//!     color_eyre::eyre::bail!("another message");
//! };
//! let Some(paired) = exchange.finish(&mut open, &message)? else {
//!     color_eyre::eyre::bail!("another message");
//! };
//!
//! // The offer and its answer are those of every later connection.
//! let sent = computer.offer(&laptop, "the viewer's SDP", None);
//! let service::Message::Offer(offer) = connection.read(sent.message())? else {
//!     color_eyre::eyre::bail!("no offer");
//! };
//! let offer = offer.check(|key| *key == paired.key)?;
//! assert_eq!(offer.sdp(), "the viewer's SDP");
//! let answer = sent.read_answer(&offer.answer("the service's SDP"))?;
//! assert_eq!(answer, Some(viewer::Answer::Accepted { sdp: "the service's SDP".into() }));
//! # Ok(())
//! # }
//! ```
//!
//! A viewer that knows the key compares it in place of pairing:
//!
//! ```
//! # use std::sync::Arc;
//! # use jetkvm_desktop_pairing::{KeyPair, Name, service, viewer};
//! # fn main() -> color_eyre::eyre::Result<()> {
//! # let laptop = KeyPair::generate();
//! # let office = Arc::new(KeyPair::generate());
//! # let known = office.public();
//! # let connection = service::Connection::new(office, Name::new("office")?, "1.0.0");
//! let introduction = viewer::Introduction::read(connection.message())?;
//! let sent = introduction.recognize(&known)?.offer(&laptop, "the viewer's SDP", None);
//! # Ok(())
//! # }
//! ```

mod code;
mod key;
mod message;
mod name;
mod opaque;
pub mod service;
#[cfg(test)]
mod tests;
pub mod viewer;

pub use self::code::{Code, CodeError};
pub use self::key::{KeyError, KeyPair, PublicKey};
pub use self::message::MessageError;
pub use self::name::{Name, NameError};
