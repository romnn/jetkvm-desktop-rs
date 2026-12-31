//! How a viewer and a computer that runs OS Services find out that they know each other.
//!
//! See [ADR 38](../../../../adr/0038-each-side-knows-the-other-by-its-key.md), and
//! [ADR 90](../../../../adr/0090-a-password-besides-the-key.md) for the password of a computer.

use std::cmp::Ordering;
use std::sync::Arc;
use std::time::Instant;

use futures_util::{SinkExt as _, TryFutureExt as _};
use jetkvm_desktop_pairing::viewer::{
    self, Computer, Introduction, IntroductionError, Occupied, Place, Reply,
};
use jetkvm_desktop_pairing::{
    Code, KeyPair, MessageError, Name, Paired, Password, PublicKey, Read,
};
use semver::Version;
use str0m::change::SdpAnswer;
use str0m::{Candidate, Rtc};
use tokio_tungstenite::tungstenite::Message;

use super::{
    Candidates, CloseReason, ConnectError, Offer, Opened, Setup, WS_CLOSE_TIMEOUT, WebSocket,
    bind_media_socket, create_offer, own_version,
};
use crate::address::DeviceAddress;

/// Where a session goes, and what has to answer there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    /// Where the device may be.
    /// The first that answers counts, and each has a short head start on the next.
    /// One where something else than what is expected answers does not count.
    pub addresses: Vec<DeviceAddress>,
    /// What it has to be.
    pub expected: Expected,
}

impl Destination {
    /// Returns the way to whatever device is at this address.
    #[must_use]
    pub fn any(address: DeviceAddress) -> Self {
        Self {
            addresses: vec![address],
            expected: Expected::Any,
        }
    }
}

/// What has to answer at a [`Destination`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expected {
    /// A JetKVM, or a computer whose key this viewer knows.
    Any,
    /// A JetKVM.
    JetKvm,
    /// A computer that runs OS Services, with this key, or with any that this viewer knows.
    ///
    /// It takes no login, so it is never sent one.
    Computer(Option<PublicKey>),
}

impl Expected {
    /// Why something that is no computer is not what this viewer expects.
    pub(super) fn missed(self) -> ConnectError {
        match self {
            Self::Computer(Some(_)) => ConnectError::AnotherKey,
            Self::Any | Self::JetKvm | Self::Computer(None) => ConnectError::NoComputer,
        }
    }
}

/// What makes this viewer and computers known to each other.
#[derive(Debug, Clone, Default)]
pub struct Acquaintance {
    /// The key pair of this viewer, without which no computer lets it in.
    pub own: Option<Arc<KeyPair>>,
    /// The keys of the computers it knows.
    pub known: Vec<PublicKey>,
    /// Whom to replace at the computer, who said there that they are connected.
    pub take_over: Option<Occupied>,
    /// Whether to come only if nobody is there, not even another viewer with the same key.
    ///
    /// OS Services 1.0.0 cannot be asked that, so it is left alone.
    pub if_free: bool,
    /// The password of the computer, which only one gets to check that has proved its key.
    pub password: Option<Password>,
    /// The one place where the computer has proved its key, which an attempt to connect fills in, also when
    /// somebody else is connected there.
    pub proved_at: Option<DeviceAddress>,
}

/// Whom to pair with.
#[derive(Debug)]
pub struct PairOptions<'a> {
    /// Where the computer may be.
    /// They count as those of a [`Destination`] do.
    pub addresses: &'a [DeviceAddress],
    /// The key that it has to have, when this viewer knows it already.
    pub known: Option<PublicKey>,
    /// The code that it shows.
    pub code: &'a Code,
    /// The key pair of this viewer.
    pub own: &'a KeyPair,
    /// What this viewer is to be called there.
    pub name: &'a Name,
}

/// Why no code paired a viewer and a computer.
#[derive(Debug, thiserror::Error)]
pub enum PairError {
    /// The code is wrong, or somebody sits in between.
    #[error("the code is wrong")]
    WrongCode {
        /// The address of [`PairOptions`] where the code did not fit.
        at: DeviceAddress,
    },
    /// The computer has no code that is valid.
    #[error("the computer shows no code now")]
    NoCode,
    /// It did not come to that.
    #[error(transparent)]
    Connect(ConnectError),
}

/// A computer that a code has just paired.
#[derive(Debug)]
pub struct PairedAt {
    /// Its key and what it calls itself.
    pub computer: Paired,
    /// The one place where it proved that it knows the code.
    pub address: DeviceAddress,
}

/// Pairs with a computer by its code, and disconnects.
///
/// A code is good for a few tries only, so a computer that it does not fit ends this.
/// It asks for no video, and leaves whoever is connected there alone.
/// The computer knows this viewer by the time this returns, so the caller saves the key at once.
///
/// # Errors
///
/// Fails when no computer that knows the code answers in time.
pub async fn pair(options: PairOptions<'_>) -> Result<PairedAt, PairError> {
    let destination = Destination {
        addresses: options.addresses.to_vec(),
        expected: Expected::Computer(options.known),
    };
    let mut candidates = Candidates::new(&destination, None);
    loop {
        let opened = candidates.next().await?;
        let (address, device) = (opened.address.clone(), opened.device.clone());
        match pair_with(opened, &options).await {
            Ok(computer) => {
                return Ok(PairedAt {
                    computer,
                    address: device.into(),
                });
            }
            Err(Refused::WrongCode) => return Err(PairError::WrongCode { at: address }),
            Err(Refused::Connect(err)) => candidates.pass_over(address, err),
        }
    }
}

/// Why one computer did not pair.
enum Refused {
    WrongCode,
    Connect(ConnectError),
}

impl From<ConnectError> for Refused {
    fn from(err: ConnectError) -> Self {
        Self::Connect(err)
    }
}

async fn pair_with(opened: Opened, options: &PairOptions<'_>) -> Result<Paired, Refused> {
    let PairOptions {
        known,
        code,
        own,
        name,
        ..
    } = options;
    let Opened {
        mut socket,
        first,
        setup,
        ..
    } = opened;
    let introduction = introduction(&first)?;
    if known.is_some_and(|known| known != introduction.key()) {
        return Err(ConnectError::AnotherKey.into());
    }
    let pairing = introduction.pair(own, name, code);
    send(&setup, &mut socket, pairing.message()).await?;

    let mut waiting = pairing;
    let proof = loop {
        let text = next(&setup, &mut socket).await?;
        match waiting.read(&text) {
            Ok(Read::Next(proof)) => break proof,
            Ok(Read::Unknown(same)) => waiting = same,
            Err(viewer::PairError::WrongCode) => return Err(Refused::WrongCode),
            Err(viewer::PairError::Message(err)) => return Err(ConnectError::Pairing(err).into()),
        }
    };
    send(&setup, &mut socket, &proof.message).await?;

    // An offer of the control channels alone, whose peer connection never starts.
    let signaling_address = socket.get_ref().local_addr();
    let local_ip = signaling_address.map_err(ConnectError::Socket)?.ip();
    let bound = bind_media_socket(local_ip).await;
    let (_udp, local_address) = bound.map_err(ConnectError::Socket)?;
    let mut rtc = Rtc::builder().clear_codecs().build(Instant::now());
    let candidate = Candidate::host(local_address, "udp").map_err(ConnectError::Ice)?;
    rtc.add_local_candidate(candidate);
    let Some(Offer { sdp, .. }) = create_offer(&mut rtc, false, None) else {
        return Err(ConnectError::Ended(CloseReason::lost("nothing to offer")).into());
    };
    let offer = proof.computer.offer(own, &sdp.to_sdp_string(), None);
    let reply = first_reply(&setup, &mut socket, offer).await?;
    let viewer::Answer { paired, .. } = answer_after(&setup, &mut socket, reply).await?;
    // No wait follows the answer, so nobody can drop a pairing that the computer has saved.
    tokio::spawn(async move {
        if let Ok(Err(err)) = tokio::time::timeout(WS_CLOSE_TIMEOUT, socket.close(None)).await {
            tracing::debug!(%err, "closing signaling failed");
        }
    });
    paired.ok_or_else(|| ConnectError::Pairing(MessageError::Unclear).into())
}

impl From<ConnectError> for PairError {
    fn from(err: ConnectError) -> Self {
        match err {
            ConnectError::Ended(CloseReason::NoCode) => Self::NoCode,
            err => Self::Connect(err),
        }
    }
}

/// A computer that this viewer knows, before the offer.
pub(super) struct Known<'a> {
    computer: Computer,
    pub(super) key: PublicKey,
    /// The version of OS Services there.
    pub(super) version: Version,
    own: &'a KeyPair,
    /// Whether it gets the place only if nobody is there.
    if_free: bool,
}

impl<'a> Known<'a> {
    /// Returns the computer whose first message is `first`, if it is one to connect to.
    pub(super) fn recognize(
        first: &str,
        expected: Expected,
        acquaintance: &'a Acquaintance,
    ) -> Result<Self, ConnectError> {
        let Acquaintance {
            own,
            known,
            if_free,
            password,
            ..
        } = acquaintance;
        let introduction = introduction(first)?;
        let key = match expected {
            Expected::JetKvm => return Err(ConnectError::NoJetKvm),
            Expected::Computer(Some(key)) => key,
            Expected::Any | Expected::Computer(None) => {
                let key = introduction.key();
                if !known.contains(&key) {
                    return Err(ConnectError::NotPaired);
                }
                key
            }
        };
        let version = introduction.version().clone();
        let recognized = introduction.recognize(&key, password.clone());
        let computer = recognized.map_err(|_| ConnectError::AnotherKey)?;
        let own = own.as_deref().ok_or(ConnectError::NoKey)?;
        // This version would give away the place of another viewer with the same key.
        if *if_free && version == Version::new(1, 0, 0) {
            return Err(ConnectError::CannotAskIfFree);
        }
        Ok(Self {
            computer,
            key,
            version,
            own,
            if_free: *if_free,
        })
    }

    /// Offers `sdp`, with the user's `consent` to replace somebody if there still is one, and returns the
    /// answer that the computer signed.
    ///
    /// `has_proved` is set as soon as the computer has proved its key, whatever fails after that.
    pub(super) async fn answer(
        self,
        setup: &Setup,
        socket: &mut WebSocket,
        sdp: &str,
        consent: &mut Option<Occupied>,
        has_proved: &mut bool,
    ) -> Result<SdpAnswer, ConnectError> {
        let offer = if self.if_free {
            self.computer.offer_if_free(self.own, sdp)
        } else {
            self.computer.offer(self.own, sdp, consent.take().as_ref())
        };
        let reply = first_reply(setup, socket, offer).await?;
        *has_proved = true;
        match answer_after(setup, socket, reply).await?.place {
            Place::Given { sdp } => Ok(SdpAnswer::from_sdp_string(&sdp)?),
            Place::Occupied(by) => Err(ConnectError::Occupied(by)),
            Place::PasswordRequired => Err(ConnectError::ComputerPasswordRequired),
            Place::RetryAfter(wait) => Err(ConnectError::PasswordTooEarly { wait }),
        }
    }
}

fn introduction(first: &str) -> Result<Introduction, ConnectError> {
    read_introduction(first, own_version())
}

fn read_introduction(first: &str, own: Version) -> Result<Introduction, ConnectError> {
    match Introduction::read(first, &own) {
        Ok(Some(introduction)) => Ok(introduction),
        Ok(None) => Err(ConnectError::Pairing(MessageError::Order)),
        Err(IntroductionError::AnotherMajor { version }) => Err(ConnectError::OtherProtocol {
            outdated: match version.major.cmp(&own.major) {
                Ordering::Less => "OS Services there, then reconnect",
                Ordering::Equal | Ordering::Greater => "the viewer",
            },
            service: version,
            viewer: own,
        }),
        Err(IntroductionError::AnotherSource) => Err(ConnectError::NoComputer),
        Err(IntroductionError::NoVersion) => Err(ConnectError::NoVersion),
        Err(IntroductionError::Message(err)) => Err(ConnectError::Pairing(err)),
    }
}

/// Sends an `offer` and waits for the first reply, by which the computer proves its key.
async fn first_reply(
    setup: &Setup,
    socket: &mut WebSocket,
    offer: viewer::Offer,
) -> Result<Reply, ConnectError> {
    let reply = reply_to(setup, socket, offer).await;
    reply.map_err(|err| match err {
        // It said that it has the key, and cannot prove it.
        ConnectError::Pairing(MessageError::Signature) => ConnectError::AnotherKey,
        err => err,
    })
}

/// Sends the next message of an `offer` and waits for the reply.
async fn reply_to(
    setup: &Setup,
    socket: &mut WebSocket,
    offer: viewer::Offer,
) -> Result<Reply, ConnectError> {
    send(setup, socket, offer.message()).await?;
    let mut waiting = offer;
    loop {
        let text = next(setup, socket).await?;
        match waiting.read(&text) {
            Ok(Read::Next(reply)) => return Ok(reply),
            Ok(Read::Unknown(same)) => waiting = same,
            Err(err) => return Err(err.into()),
        }
    }
}

/// Proves the password if the first `reply` asks for that, and returns the answer.
async fn answer_after(
    setup: &Setup,
    socket: &mut WebSocket,
    mut reply: Reply,
) -> Result<viewer::Answer, ConnectError> {
    loop {
        let challenge = match reply {
            Reply::Answer(answer) => return Ok(answer),
            Reply::Challenge(challenge) => challenge,
        };
        // Stretching the password would hold up everything else on this thread.
        let proving = tokio::task::spawn_blocking(move || challenge.prove())
            .map_err(|err| ConnectError::Ended(CloseReason::lost(err)));
        let offer = setup.step(proving).await?;
        let offer = offer.map_err(|_| ConnectError::WrongComputerPassword)?;
        reply = reply_to(setup, socket, offer).await?;
    }
}

async fn send(setup: &Setup, socket: &mut WebSocket, text: &str) -> Result<(), ConnectError> {
    let message = Message::text(text);
    setup.step(async { Ok(socket.send(message).await?) }).await
}

/// Waits for the next text of the computer.
async fn next(setup: &Setup, socket: &mut WebSocket) -> Result<String, ConnectError> {
    setup.step(super::next_text(socket)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_pairing::service::Connection;

    /// OS Services needs the major version of this viewer, and what to update is said by name.
    #[gtest]
    fn a_major_version_speaks_one_protocol() -> googletest::Result<()> {
        for (service, viewer, expected) in [
            ("1.4.0", "1.0.3", None),
            ("2.1.0", "1.0.3", Some("the viewer")),
            (
                "1.0.3-dev202612222231",
                "2.1.0",
                Some("OS Services there, then reconnect"),
            ),
        ] {
            let key = Arc::new(KeyPair::generate());
            let connection = Connection::new(key, Name::new("office")?, service, None);
            let refused = match read_introduction(connection.message(), viewer.parse()?) {
                Err(ConnectError::OtherProtocol { outdated, .. }) => Some(outdated),
                _ => None,
            };
            expect_that!(refused, eq(expected), "{service} and {viewer}");
        }
        Ok(())
    }

    /// Asking for a free place only refuses OS Services 1.0.0 after checking who answers.
    #[gtest]
    fn if_free_refuses_only_a_known_first_release() -> googletest::Result<()> {
        let computer = Arc::new(KeyPair::generate());
        let other = KeyPair::generate().public();
        let own = Arc::new(KeyPair::generate());
        let old = Connection::new(Arc::clone(&computer), Name::new("office")?, "1.0.0", None);
        let newer = Connection::new(Arc::clone(&computer), Name::new("office")?, "1.1.0", None);
        let base = Acquaintance {
            own: Some(Arc::clone(&own)),
            known: vec![computer.public()],
            if_free: true,
            ..Acquaintance::default()
        };

        // Identity checks still run before the 1.0.0 refusal.
        expect_that!(
            Known::recognize(old.message(), Expected::Computer(Some(other)), &base).err(),
            some(matches_pattern!(ConnectError::AnotherKey))
        );
        let unpaired = Acquaintance {
            known: Vec::new(),
            ..base.clone()
        };
        expect_that!(
            Known::recognize(old.message(), Expected::Computer(None), &unpaired).err(),
            some(matches_pattern!(ConnectError::NotPaired))
        );
        let without_own = Acquaintance {
            own: None,
            ..base.clone()
        };
        expect_that!(
            Known::recognize(old.message(), Expected::Computer(None), &without_own).err(),
            some(matches_pattern!(ConnectError::NoKey))
        );
        expect_that!(
            Known::recognize(old.message(), Expected::Computer(None), &base).err(),
            some(matches_pattern!(ConnectError::CannotAskIfFree))
        );
        expect_that!(
            Known::recognize(newer.message(), Expected::Computer(None), &base).is_ok(),
            eq(true)
        );
        Ok(())
    }
}
