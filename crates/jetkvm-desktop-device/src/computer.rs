//! What OS Services asks of a viewer before it answers its offer.
//!
//! The exchange itself is the pairing crate's, whose fixed examples another program made.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use color_eyre::eyre;
use futures_util::{SinkExt as _, StreamExt as _};
use jetkvm_desktop_pairing::service::{
    Checked, Connection, Message as First, Offer, OfferError, OpenCode, PairError, PairRequest,
    PasswordRegistration, PasswordRequest, PasswordRequired, PasswordTries, TooEarly, UsedUp,
};
use jetkvm_desktop_pairing::{Code, KeyPair, Name, Paired, Password, PublicKey, Read};
use parking_lot::Mutex;
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

/// The WebSocket close codes for a viewer that is not known, and for one without a valid code.
const NOT_KNOWN: u16 = 4401;
const NO_CODE: u16 = 4403;

/// A computer that runs OS Services itself.
#[derive(Debug, Clone)]
pub struct Computer {
    /// What it proves who it is with.
    pub key: Arc<KeyPair>,
    /// What it calls itself.
    pub name: Name,
    /// The viewers it lets in, or `None` for everybody.
    pub viewers: Option<HashMap<PublicKey, Name>>,
    /// The code that it shows as it starts.
    pub code: Option<Code>,
    /// What it asks each viewer for besides its key.
    pub password: Option<Password>,
}

impl Default for Computer {
    fn default() -> Self {
        #[expect(clippy::expect_used, reason = "the text is short and has only letters")]
        let name = Name::new("office").expect("a name");
        Self {
            key: Arc::new(KeyPair::generate()),
            name,
            viewers: None,
            code: None,
            password: None,
        }
    }
}

/// The checks of a [`Computer`].
#[derive(Debug)]
pub(crate) struct Gate {
    pub(crate) key: Arc<KeyPair>,
    pub(crate) name: Name,
    viewers: Mutex<Option<HashMap<PublicKey, Name>>>,
    code: Mutex<Option<OpenCode>>,
    password: Option<PasswordRegistration>,
    tries: Mutex<PasswordTries>,
}

/// Why the computer closes a connection: with this code and these words.
pub(crate) struct Refusal {
    pub(crate) code: CloseCode,
    pub(crate) reason: String,
}

impl Refusal {
    fn new(code: u16) -> Self {
        Self {
            code: code.into(),
            reason: String::new(),
        }
    }

    /// The viewer has already got a message that says why.
    fn answered() -> Self {
        Self {
            code: CloseCode::Normal,
            reason: String::new(),
        }
    }

    fn broken(err: &impl ToString) -> Self {
        Self {
            code: CloseCode::Error,
            reason: err.to_string(),
        }
    }
}

impl Gate {
    pub(crate) fn new(computer: Computer) -> Self {
        let Computer {
            key,
            name,
            viewers,
            code,
            password,
        } = computer;
        Self {
            key,
            name,
            viewers: Mutex::new(viewers),
            code: Mutex::new(code.as_ref().map(OpenCode::new)),
            password: password.as_ref().map(PasswordRegistration::new),
            tries: Mutex::default(),
        }
    }

    /// Returns the name of a viewer, which is its key where everybody is let in.
    pub(crate) fn name_of(&self, viewer: &PublicKey) -> Name {
        let viewers = self.viewers.lock();
        let known = viewers.as_ref().and_then(|viewers| viewers.get(viewer));
        #[expect(clippy::expect_used, reason = "a key has 48 letters and digits")]
        known
            .cloned()
            .unwrap_or_else(|| Name::new(&viewer.to_string()).expect("a name"))
    }

    /// Introduces the computer and returns the offer of a viewer that it knows by then, or `None` when
    /// the viewer left.
    pub(crate) async fn admit(
        &self,
        signaling: &mut WebSocketStream<TcpStream>,
        version: &str,
    ) -> eyre::Result<Option<Result<Offer, Refusal>>> {
        let mut connection = Connection::new(Arc::clone(&self.key), self.name.clone(), version);
        send(signaling, connection.message()).await?;
        let first = loop {
            let Some(text) = next(signaling).await else {
                return Ok(None);
            };
            match connection.read(&text) {
                Ok(Read::Next(first)) => break first,
                Ok(Read::Unknown(same)) => connection = same,
                Err(err) => return Ok(Some(Err(Refusal::broken(&err)))),
            }
        };
        let checked = match first {
            First::Pair(request) => match self.pair(signaling, request).await? {
                Some(Ok(checked)) => checked,
                Some(Err(refusal)) => return Ok(Some(Err(refusal))),
                None => return Ok(None),
            },
            First::Offer(offer) => {
                let known = |key: &PublicKey| {
                    let viewers = self.viewers.lock();
                    viewers
                        .as_ref()
                        .is_none_or(|viewers| viewers.contains_key(key))
                };
                match offer.check(known, self.password.as_ref()) {
                    Ok(checked) => checked,
                    Err(err) => return Ok(Some(Err(refusal_of(&err)))),
                }
            }
        };
        match checked {
            Checked::Offer(offer) => {
                self.save(offer.paired());
                Ok(Some(Ok(offer)))
            }
            Checked::PasswordRequired(PasswordRequired { paired, message }) => {
                self.save(paired.as_ref());
                send(signaling, &message).await?;
                Ok(Some(Err(Refusal::answered())))
            }
            Checked::Password(request) => self.ask_for_password(signaling, *request).await,
        }
    }

    /// Lets in a viewer that a code has paired.
    fn save(&self, paired: Option<&Paired>) {
        if let (Some(paired), Some(viewers)) = (paired, self.viewers.lock().as_mut()) {
            viewers.insert(paired.key(), paired.name().clone());
        }
    }

    /// Returns the offer of a known viewer that has the password, or `None` when the viewer left.
    async fn ask_for_password(
        &self,
        signaling: &mut WebSocketStream<TcpStream>,
        request: PasswordRequest,
    ) -> eyre::Result<Option<Result<Offer, Refusal>>> {
        let answered = request.answer(&mut self.tries.lock(), Instant::now());
        let mut waiting = match answered {
            Ok(exchange) => exchange,
            Err(TooEarly { message }) => {
                send(signaling, &message).await?;
                return Ok(Some(Err(Refusal::answered())));
            }
        };
        send(signaling, waiting.message()).await?;
        loop {
            let Some(text) = next(signaling).await else {
                return Ok(None);
            };
            match waiting.read(&mut self.tries.lock(), &text) {
                Ok(Read::Next(offer)) => return Ok(Some(Ok(offer))),
                Ok(Read::Unknown(same)) => waiting = same,
                Err(err) => return Ok(Some(Err(Refusal::broken(&err)))),
            }
        }
    }

    /// Pairs a viewer by the code, and returns what follows its offer, or `None` when the viewer left.
    async fn pair(
        &self,
        signaling: &mut WebSocketStream<TcpStream>,
        request: PairRequest,
    ) -> eyre::Result<Option<Result<Checked, Refusal>>> {
        let exchange = match self.code.lock().as_mut().map(|code| code.answer(request)) {
            Some(Ok(exchange)) => exchange,
            None | Some(Err(UsedUp)) => return Ok(Some(Err(Refusal::new(NO_CODE)))),
        };
        send(signaling, exchange.message()).await?;

        let mut waiting = exchange;
        let mut proven = loop {
            let Some(text) = next(signaling).await else {
                return Ok(None);
            };
            let mut code = self.code.lock();
            let Some(code) = code.as_mut() else {
                return Ok(Some(Err(Refusal::new(NO_CODE))));
            };
            match waiting.read(code, &text) {
                Ok(Read::Next(proven)) => break proven,
                Ok(Read::Unknown(same)) => waiting = same,
                Err(PairError::NotValid) => return Ok(Some(Err(Refusal::new(NO_CODE)))),
                Err(PairError::Message(err)) => return Ok(Some(Err(Refusal::broken(&err)))),
            }
        };
        loop {
            let Some(text) = next(signaling).await else {
                return Ok(None);
            };
            match proven.read(&text, self.password.as_ref()) {
                Ok(Read::Next(checked)) => return Ok(Some(Ok(checked))),
                Ok(Read::Unknown(same)) => proven = same,
                Err(err) => return Ok(Some(Err(refusal_of(&err)))),
            }
        }
    }
}

fn refusal_of(err: &OfferError) -> Refusal {
    match err {
        OfferError::NotKnown => Refusal::new(NOT_KNOWN),
        OfferError::Outdated | OfferError::Message(_) => Refusal::broken(err),
    }
}

async fn send(signaling: &mut WebSocketStream<TcpStream>, text: &str) -> eyre::Result<()> {
    signaling.send(Message::text(text)).await?;
    Ok(())
}

/// Returns the next text of the viewer, or `None` once it left.
async fn next(signaling: &mut WebSocketStream<TcpStream>) -> Option<String> {
    loop {
        match signaling.next().await? {
            Ok(Message::Text(text)) => return Some(text.to_string()),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}
