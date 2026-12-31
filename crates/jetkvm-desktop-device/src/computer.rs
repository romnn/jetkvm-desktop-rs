//! What OS Services asks of a viewer before it answers its offer.
//!
//! The exchange itself is the pairing crate's, whose fixed examples another program made.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use futures_util::{SinkExt as _, StreamExt as _};
use jetkvm_desktop_pairing::service::{
    Checked, Connection, Message as First, Offer, OfferError, OpenCode, PairError, PairRequest,
    PasswordRegistration, PasswordRequest, PasswordRequired, PasswordTries, TooEarly, UsedUp,
};
use jetkvm_desktop_pairing::{Code, KeyPair, Name, Paired, PublicKey, Read};
use parking_lot::Mutex;
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};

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
    pub password: Option<PasswordRegistration>,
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

/// Why a connection ends before the computer has an offer to answer.
pub(crate) enum Ended {
    /// The viewer left.
    Left,
    /// The computer closes it, with this code and these words.
    Refused { code: CloseCode, reason: String },
    /// A message could not be sent.
    Failed(tungstenite::Error),
}

impl Ended {
    fn refused(code: u16) -> Self {
        Self::Refused {
            code: code.into(),
            reason: String::new(),
        }
    }

    /// The viewer has already got a message that says why.
    fn answered() -> Self {
        Self::refused(CloseCode::Normal.into())
    }

    fn broken(err: &impl ToString) -> Self {
        Self::Refused {
            code: CloseCode::Error,
            reason: err.to_string(),
        }
    }
}

impl From<tungstenite::Error> for Ended {
    fn from(err: tungstenite::Error) -> Self {
        Self::Failed(err)
    }
}

impl From<OfferError> for Ended {
    fn from(err: OfferError) -> Self {
        match err {
            OfferError::NotKnown => Self::refused(NOT_KNOWN),
            OfferError::Outdated | OfferError::Message(_) => Self::broken(&err),
        }
    }
}

impl From<PairError> for Ended {
    fn from(err: PairError) -> Self {
        match err {
            PairError::NotValid => Self::refused(NO_CODE),
            PairError::Message(_) => Self::broken(&err),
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
            password,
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

    /// Introduces the computer and returns the offer of a viewer that it knows by then.
    pub(crate) async fn admit(
        &self,
        signaling: &mut WebSocketStream<TcpStream>,
        version: &str,
    ) -> Result<Offer, Ended> {
        let mut connection = Connection::new(
            Arc::clone(&self.key),
            self.name.clone(),
            version,
            self.password.clone(),
        );
        send(signaling, connection.message()).await?;
        let first = loop {
            let text = next(signaling).await?;
            match connection.read(&text).map_err(|err| Ended::broken(&err))? {
                Read::Next(first) => break first,
                Read::Unknown(same) => connection = same,
            }
        };
        let checked = match first {
            First::Pair(request) => self.pair(signaling, request).await?,
            First::Offer(offer) => offer.check(|key| {
                let viewers = self.viewers.lock();
                viewers
                    .as_ref()
                    .is_none_or(|viewers| viewers.contains_key(key))
            })?,
        };
        match checked {
            Checked::Offer(offer) => {
                self.save(offer.paired());
                Ok(offer)
            }
            Checked::PasswordRequired(PasswordRequired { paired, message }) => {
                self.save(paired.as_ref());
                send(signaling, &message).await?;
                Err(Ended::answered())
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

    /// Returns the offer of a known viewer that has the password.
    async fn ask_for_password(
        &self,
        signaling: &mut WebSocketStream<TcpStream>,
        request: PasswordRequest,
    ) -> Result<Offer, Ended> {
        let answered = request.answer(&mut self.tries.lock(), Instant::now());
        let mut waiting = match answered {
            Ok(exchange) => exchange,
            Err(TooEarly { message }) => {
                send(signaling, &message).await?;
                return Err(Ended::answered());
            }
        };
        send(signaling, waiting.message()).await?;
        loop {
            let text = next(signaling).await?;
            let read = waiting.read(&mut self.tries.lock(), &text);
            match read.map_err(|err| Ended::broken(&err))? {
                Read::Next(offer) => return Ok(offer),
                Read::Unknown(same) => waiting = same,
            }
        }
    }

    /// Pairs a viewer by the code, and returns what follows its offer.
    async fn pair(
        &self,
        signaling: &mut WebSocketStream<TcpStream>,
        request: PairRequest,
    ) -> Result<Checked, Ended> {
        let mut waiting = match self.code.lock().as_mut().map(|code| code.answer(request)) {
            Some(Ok(exchange)) => exchange,
            None | Some(Err(UsedUp)) => return Err(Ended::refused(NO_CODE)),
        };
        send(signaling, waiting.message()).await?;
        let mut proven = loop {
            let text = next(signaling).await?;
            let mut code = self.code.lock();
            let code = code.as_mut().ok_or(PairError::NotValid)?;
            match waiting.read(code, &text)? {
                Read::Next(proven) => break proven,
                Read::Unknown(same) => waiting = same,
            }
        };
        loop {
            match proven.read(&next(signaling).await?)? {
                Read::Next(checked) => return Ok(checked),
                Read::Unknown(same) => proven = same,
            }
        }
    }
}

async fn send(
    signaling: &mut WebSocketStream<TcpStream>,
    text: &str,
) -> Result<(), tungstenite::Error> {
    signaling.send(Message::text(text)).await
}

/// Returns the next text of the viewer.
async fn next(signaling: &mut WebSocketStream<TcpStream>) -> Result<String, Ended> {
    loop {
        match signaling.next().await {
            Some(Ok(Message::Text(text))) => return Ok(text.to_string()),
            Some(Ok(Message::Close(_)) | Err(_)) | None => return Err(Ended::Left),
            Some(Ok(_)) => {}
        }
    }
}
