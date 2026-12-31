//! The exchange between the two roles, and what somebody in between or in place of one can try.

mod password;

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD as BASE64URL};
use color_eyre::eyre::{self, OptionExt as _};
use googletest::prelude::*;
use rand::rngs::StdRng;
use rand::{Rng as _, RngCore as _, SeedableRng as _};
use semver::Version;
use serde::Deserialize;

use crate::message::{self, Bytes, Kind};
use crate::opaque::{Profile, Registration, fixed};
use crate::service::{self, Checked, OfferError, OpenCode, PasswordRegistration, UsedUp};
use crate::viewer::{self, IntroductionError, PasswordProof, Place, Reply};
use crate::{Code, CodeError, KeyError, KeyPair, MessageError, Name, Paired, PublicKey, Read};

/// Fixed exchanges, down to each byte.
///
/// `tests/examples.py` made them, from the text of ADR 38, ADR 90 and the RFCs that they name.
/// Another text of a message or of the context is another protocol, and so another major version.
/// The session descriptions are any text, as the crate never reads them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Examples {
    viewer: String,
    viewer_public: String,
    service: String,
    service_public: String,
    version: String,
    name: Name,
    other: message::Occupied,
    pairing: PairingExample,
    /// The place is taken.
    occupied: Example,
    /// The next connection, on which the viewer takes it.
    take_over: Example,
    /// The computer has a password, and the viewer has none.
    password_required: Example,
    /// The viewer has it.
    password: password::PasswordExample,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingExample {
    challenge: Bytes<32>,
    introduction: String,
    code: String,
    name: Name,
    context: String,
    ke1: String,
    ke2: String,
    ke3: String,
    /// What the service has of the code, and what each side keeps between two messages, as
    /// `opaque-ke` writes it.
    /// Another version of that may write it differently, and still speak the same.
    setup: Bytes<128>,
    record: Bytes<192>,
    viewer_state: Bytes<192>,
    service_state: Bytes<128>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Example {
    challenge: Bytes<32>,
    introduction: String,
    viewer_sdp: String,
    service_sdp: Option<String>,
    offer: String,
    answer: String,
}

impl Examples {
    fn read() -> eyre::Result<Self> {
        Ok(serde_json::from_str(include_str!(
            "../../tests/examples.json"
        ))?)
    }

    fn viewer(&self) -> eyre::Result<KeyPair> {
        Ok(self.viewer.parse()?)
    }

    fn service(&self) -> eyre::Result<Arc<KeyPair>> {
        Ok(Arc::new(self.service.parse()?))
    }

    /// A connection as the service sees it.
    fn connection(&self, challenge: &Bytes<32>) -> eyre::Result<service::Connection> {
        let Bytes(challenge) = challenge;
        Ok(service::Connection::with_challenge(
            self.service()?,
            self.name.clone(),
            &self.version,
            None,
            *challenge,
        ))
    }

    /// The offer of the first connection as the viewer has sent it.
    fn sent(&self) -> eyre::Result<viewer::Offer> {
        self.sent_without_password(&self.occupied, None)
    }

    /// An offer as a viewer sends it that is from before computers had a password.
    fn sent_without_password(
        &self,
        example: &Example,
        take_over: Option<PublicKey>,
    ) -> eyre::Result<viewer::Offer> {
        let computer = known(&example.introduction, self.service()?.public())?;
        let offered = message::Offered {
            sdp: example.viewer_sdp.clone(),
            take_over,
            if_free: false,
            password: None,
        };
        Ok(computer.sign(&self.viewer()?, &offered, PasswordProof::NoPassword))
    }

    /// The same offer as the service has checked it.
    fn received(&self) -> eyre::Result<service::Offer> {
        let viewer = self.viewer()?.public();
        let connection = self.connection(&self.occupied.challenge)?;
        checked(&connection, &self.occupied.offer, |key| *key == viewer)
    }
}

impl PairingExample {
    /// The code as the service has it.
    fn open(&self) -> eyre::Result<OpenCode> {
        let (Bytes(setup), Bytes(record)) = (&self.setup, &self.record);
        let registration = Registration::read(Profile::Code, setup, record)?;
        Ok(OpenCode::with_registration(registration))
    }

    /// The viewer, after the first message on a connection that began with `introduction`.
    fn viewer(&self, introduction: &str) -> eyre::Result<viewer::Pairing> {
        let introduction = introduced(introduction)?;
        let Bytes(state) = &self.viewer_state;
        let state = fixed::viewer(Profile::Code, state, self.code.as_bytes())?;
        Ok(viewer::Pairing::resumed(
            introduction,
            self.ke1.clone(),
            state,
        ))
    }

    /// The service, after the second message.
    fn exchange(
        &self,
        connection: &service::Connection,
        open: &OpenCode,
    ) -> eyre::Result<service::Exchange> {
        let Bytes(state) = &self.service_state;
        let request = request(connection, &self.ke1)?;
        Ok(service::Exchange::resumed(
            open,
            request,
            fixed::service(state)?,
        ))
    }
}

/// The version of the viewer.
const OWN: Version = Version::new(1, 0, 0);

fn introduced(message: &str) -> eyre::Result<viewer::Introduction> {
    let introduction = viewer::Introduction::read(message, &OWN)?;
    introduction.ok_or_eyre("the message is unknown")
}

/// The step after a message that was due.
fn next<Next, Same>(read: Read<Next, Same>) -> eyre::Result<Next> {
    match read {
        Read::Next(next) => Ok(next),
        Read::Unknown(_) => Err(eyre::eyre!("the message is unknown")),
    }
}

/// Reads the introduction of a computer that the viewer knows.
fn known(introduction: &str, key: PublicKey) -> eyre::Result<viewer::Computer> {
    Ok(introduced(introduction)?.recognize(&key, None)?)
}

fn unchecked(
    connection: &service::Connection,
    message: &str,
) -> eyre::Result<service::UncheckedOffer> {
    match next(connection.clone().read(message)?)? {
        service::Message::Offer(offer) => Ok(offer),
        service::Message::Pair(request) => Err(eyre::eyre!("no offer: {request:?}")),
    }
}

/// Reads an offer on a computer without a password.
fn checked(
    connection: &service::Connection,
    message: &str,
    is_known: impl FnOnce(&PublicKey) -> bool,
) -> eyre::Result<service::Offer> {
    offered(unchecked(connection, message)?.check(is_known)?)
}

/// The offer that needs no password.
fn offered(checked: Checked) -> eyre::Result<service::Offer> {
    match checked {
        Checked::Offer(offer) => Ok(offer),
        other => Err(eyre::eyre!("no offer: {other:?}")),
    }
}

/// The answer to an offer that needs no password.
fn answered(read: Read<Reply, viewer::Offer>) -> eyre::Result<viewer::Answer> {
    match next(read)? {
        Reply::Answer(answer) => Ok(answer),
        Reply::Challenge(challenge) => Err(eyre::eyre!("no answer: {challenge:?}")),
    }
}

fn request(connection: &service::Connection, message: &str) -> eyre::Result<service::PairRequest> {
    match next(connection.clone().read(message)?)? {
        service::Message::Pair(request) => Ok(request),
        service::Message::Offer(offer) => Err(eyre::eyre!("no pairing: {offer:?}")),
    }
}

/// A connection on which a viewer pairs, up to its first message.
struct Attempt {
    connection: service::Connection,
    pairing: viewer::Pairing,
}

impl Attempt {
    fn new(code: &Code) -> eyre::Result<Self> {
        Self::at(None, &KeyPair::generate(), code)
    }

    /// The connection to a computer that has this `password`.
    fn at(
        password: Option<PasswordRegistration>,
        viewer: &KeyPair,
        code: &Code,
    ) -> eyre::Result<Self> {
        let office = Arc::new(KeyPair::generate());
        let connection = service::Connection::new(office, Name::new("office")?, "1.0.0", password);
        let introduction = introduced(connection.message())?;
        Ok(Self {
            pairing: introduction.pair(viewer, &Name::new("laptop")?, code),
            connection,
        })
    }

    fn request(&self) -> eyre::Result<service::PairRequest> {
        request(&self.connection, self.pairing.message())
    }

    /// The viewer's proof, which only one with the right code has.
    fn proof(self, exchange: &service::Exchange) -> eyre::Result<viewer::Proof> {
        next(self.pairing.read(exchange.message())?)
    }
}

/// A code that is not `code`.
fn wrong(code: &Code) -> eyre::Result<Code> {
    let first = if code.as_str().starts_with('1') {
        '2'
    } else {
        '1'
    };
    Ok(format!("{first}{}", &code.as_str()[1..]).parse()?)
}

/// Whether a message was taken as the one that was due.
fn counts<Next, Same, Error>(read: &std::result::Result<Read<Next, Same>, Error>) -> bool {
    matches!(read, Ok(Read::Next(_)))
}

/// Each text that differs from `text` in one character.
fn changed(text: &str) -> impl Iterator<Item = String> {
    text.char_indices().map(|(index, character)| {
        let other = if character == 'A' { 'B' } else { 'A' };
        let end = index + character.len_utf8();
        format!("{}{other}{}", &text[..index], &text[end..])
    })
}

/// Both roles write what another implementation of the text writes, and understand it.
#[gtest]
fn the_offers_and_answers_are_those_of_the_examples() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let (viewer, service) = (examples.viewer()?, examples.service()?);
    expect_that!(viewer.public().to_string(), eq(&examples.viewer_public));
    expect_that!(service.public().to_string(), eq(&examples.service_public));

    // Another viewer has the place.
    let example = &examples.occupied;
    let connection = examples.connection(&example.challenge)?;
    expect_that!(connection.message(), eq(&example.introduction));
    let sent = examples.sent()?;
    expect_that!(sent.message(), eq(&example.offer));
    let received = examples.received()?;
    expect_that!(received.sdp(), eq(&example.viewer_sdp));
    expect_that!(received.viewer(), eq(viewer.public()));
    let message::Occupied { name, key } = &examples.other;
    expect_that!(received.occupied(name.clone(), *key), eq(&example.answer));
    let answer = answered(sent.read(&example.answer)?)?;
    expect_that!(answer.paired, none());
    let Place::Occupied(other) = answer.place else {
        return Err(eyre::eyre!("the place is not occupied"));
    };
    expect_that!(other.name(), eq(name));

    // The viewer takes it.
    let example = &examples.take_over;
    let connection = examples.connection(&example.challenge)?;
    expect_that!(connection.message(), eq(&example.introduction));
    let sent = examples.sent_without_password(example, Some(*key))?;
    expect_that!(sent.message(), eq(&example.offer));
    let received = checked(&connection, &example.offer, |_| true)?;
    let sdp = example.service_sdp.clone().unwrap_or_default();
    expect_that!(received.answer(&sdp), eq(&example.answer));
    let answer = answered(sent.read(&example.answer)?)?;
    expect_that!(answer.place, eq(&Place::Given { sdp }));
    let computer = known(&example.introduction, service.public())?;
    let sent = computer.offer(&viewer, &example.viewer_sdp, Some(&other));
    let received = checked(&connection, sent.message(), |_| true)?;
    expect_that!(received.may_replace(key), eq(true));
    Ok(())
}

/// Each side of a pairing goes on from the fixed messages of the other one.
#[gtest]
fn the_pairing_is_that_of_the_examples() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.pairing;
    let connection = examples.connection(&example.challenge)?;
    expect_that!(connection.message(), eq(&example.introduction));
    let parts = [example.introduction.as_bytes(), example.ke1.as_bytes()];
    let context = BASE64.encode(message::joined(message::PAIR, &parts));
    expect_that!(context, eq(&example.context));

    // The viewer finishes with the last message of the example, and the service takes that.
    let pairing = || example.viewer(&example.introduction);
    let paired = || -> eyre::Result<(viewer::Offer, service::Offer)> {
        let proof = next(pairing()?.read(&example.ke2)?)?;
        expect_that!(proof.message, eq(&example.ke3));
        let mut open = example.open()?;
        let exchange = example.exchange(&connection, &open)?;
        let proven = next(exchange.read(&mut open, &example.ke3)?)?;
        let sent = proof.computer.offer(&examples.viewer()?, "sdp", None);
        let received = offered(next(proven.read(sent.message())?)?)?;
        Ok((sent, received))
    };

    // The service knows who that was.
    let (sent, received) = paired()?;
    let viewer = Paired {
        key: examples.viewer()?.public(),
        name: example.name.clone(),
    };
    expect_that!(received.paired(), some(eq(&viewer)));

    // The signed answer ends the pairing, also when the place is taken.
    let computer = Paired {
        key: examples.service()?.public(),
        name: examples.name.clone(),
    };
    let answer = answered(sent.read(&received.answer("sdp"))?)?;
    expect_that!(answer.paired, some(eq(&computer)));
    let (sent, received) = paired()?;
    let message::Occupied { name, key } = &examples.other;
    let answer = answered(sent.read(&received.occupied(name.clone(), *key))?)?;
    expect_that!(answer.paired, some(eq(&computer)));

    // What the service answers with random numbers of its own suits the viewer as well.
    let mut open = example.open()?;
    let exchange = open.answer(request(&connection, &example.ke1)?)?;
    let proof = next(pairing()?.read(exchange.message())?)?;
    next(exchange.read(&mut open, &proof.message)?)?;
    Ok(())
}

/// The viewer that knows the code gets in, once.
#[gtest]
fn a_code_lets_one_viewer_in() -> eyre::Result<()> {
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let (first, second) = (Attempt::new(&code)?, Attempt::new(&code)?);
    let with_first = open.answer(first.request()?)?;
    let with_second = open.answer(second.request()?)?;
    let proof = first.proof(&with_first)?;
    let late_proof = second.proof(&with_second)?;
    next(with_first.read(&mut open, &proof.message)?)?;

    // The code is used now, for the one that had begun and for others.
    let late = with_second.read(&mut open, &late_proof.message);
    expect_that!(late, err(matches_pattern!(service::PairError::NotValid)));
    let later = Attempt::new(&code)?.request()?;
    expect_that!(open.answer(later).err(), some(eq(UsedUp)));
    Ok(())
}

/// The proof that somebody knows the code counts on one connection alone.
#[gtest]
fn a_proof_counts_for_one_connection() -> eyre::Result<()> {
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let (first, second) = (Attempt::new(&code)?, Attempt::new(&code)?);
    let with_first = open.answer(first.request()?)?;
    let with_second = open.answer(second.request()?)?;
    let proof = second.proof(&with_second)?;
    expect_that!(
        with_first.read(&mut open, &proof.message),
        err(matches_pattern!(service::PairError::NotValid))
    );
    Ok(())
}

/// Both sides see that the code is wrong, and each try counts, whether or not it ends.
#[gtest]
fn three_tries_are_all() -> eyre::Result<()> {
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let guess = Attempt::new(&wrong(&code)?)?;
    let again = guess.request()?;

    let exchange = open.answer(guess.request()?)?;
    expect_that!(
        guess.pairing.read(exchange.message()),
        err(matches_pattern!(viewer::PairError::WrongCode))
    );
    let made_up = message::Exchanged {
        message: Bytes([7; 64]),
    };
    expect_that!(
        exchange.read(&mut open, &message::encode(Kind::Pair, made_up)),
        err(matches_pattern!(service::PairError::NotValid))
    );

    // One that leaves without a word, and the last one, which may finish.
    open.answer(again)?;
    let last = Attempt::new(&code)?;
    let exchange = open.answer(last.request()?)?;
    let fourth = Attempt::new(&code)?.request()?;
    expect_that!(open.answer(fourth).err(), some(eq(UsedUp)));
    let proof = last.proof(&exchange)?;
    next(exchange.read(&mut open, &proof.message)?)?;
    Ok(())
}

/// Another code ends what goes on with the one before, even with the same digits.
#[gtest]
fn a_new_code_ends_the_tries_of_the_old_one() -> eyre::Result<()> {
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let attempt = Attempt::new(&code)?;
    let exchange = open.answer(attempt.request()?)?;
    let proof = attempt.proof(&exchange)?;
    open = OpenCode::new(&code);
    expect_that!(
        exchange.read(&mut open, &proof.message),
        err(matches_pattern!(service::PairError::NotValid))
    );
    // It has cost the new one nothing.
    for _ in 0..3 {
        open.answer(Attempt::new(&code)?.request()?)?;
    }
    Ok(())
}

/// Whoever sits in between can change no character of a pairing, such as one of the two keys.
#[gtest]
fn a_changed_pairing_does_not_count() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.pairing;
    let connection = examples.connection(&example.challenge)?;

    // The introduction, which has the key of the service.
    for introduction in changed(&example.introduction) {
        if let Ok(pairing) = example.viewer(&introduction) {
            let proof = pairing.read(&example.ke2);
            expect_that!(proof, err(anything()), "{introduction}");
        }
    }

    // The first message, which has the key of the viewer.
    let sent = || example.viewer(&example.introduction);
    for message in changed(&example.ke1) {
        let Ok(request) = request(&connection, &message) else {
            continue;
        };
        let exchange = example.open()?.answer(request)?;
        let proof = sent()?.read(exchange.message());
        expect_that!(proof, err(anything()), "{message}");
    }

    // The other two.
    for message in changed(&example.ke2) {
        let proof = sent()?.read(&message);
        expect_that!(counts(&proof), eq(false), "{message}");
    }
    for message in changed(&example.ke3) {
        let mut open = example.open()?;
        let exchange = example.exchange(&connection, &open)?;
        let proven = exchange.read(&mut open, &message);
        expect_that!(counts(&proven), eq(false), "{message}");
    }
    Ok(())
}

/// Whoever is in between cannot change a single character of an offer or its answer.
#[gtest]
fn a_changed_message_does_not_count() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let (viewer, service) = (examples.viewer()?, examples.service()?);
    let example = &examples.occupied;
    let connection = examples.connection(&example.challenge)?;

    // The introduction, which nothing but the viewer's offer protects.
    for introduction in changed(&example.introduction) {
        let Ok(computer) = known(&introduction, service.public()) else {
            continue;
        };
        let sent = computer.offer(&viewer, &example.viewer_sdp, None);
        let received = unchecked(&connection, sent.message())?.check(|_| true);
        expect_that!(received, err(anything()), "{introduction}");
    }

    // The offer, even if every key were known.
    for message in changed(&example.offer) {
        let Ok(offer) = unchecked(&connection, &message) else {
            continue;
        };
        expect_that!(offer.check(|_| true), err(anything()), "{message}");
    }

    // Both kinds of answer.
    let accepted = examples.received()?.answer("sdp");
    for message in changed(&accepted).chain(changed(&example.answer)) {
        let answer = examples.sent()?.read(&message);
        expect_that!(counts(&answer), eq(false), "{message}");
    }
    Ok(())
}

/// A viewer that is not known, and one that says it is another, hear the same.
#[gtest]
fn a_stranger_gets_no_offer_through() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.occupied;
    let connection = examples.connection(&example.challenge)?;
    let owner = examples.viewer()?.public();
    let stranger = KeyPair::generate();
    let computer = known(&example.introduction, examples.service()?.public())?;
    let sent = computer.offer(&stranger, "sdp", None);

    let refused = unchecked(&connection, sent.message())?.check(|key| *key == owner);
    expect_that!(refused, err(matches_pattern!(OfferError::NotKnown)));

    // With the key of the known viewer in place of its own.
    let own = stranger.public().to_string();
    let claimed = sent.message().replace(&own, &owner.to_string());
    let refused = unchecked(&connection, &claimed)?.check(|key| *key == owner);
    expect_that!(refused, err(matches_pattern!(OfferError::NotKnown)));
    Ok(())
}

/// Whoever passes a pairing on and then offers with a key of their own gets nowhere.
#[gtest]
fn whoever_relays_a_pairing_gains_nothing() -> eyre::Result<()> {
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let attempt = Attempt::new(&code)?;
    let exchange = open.answer(attempt.request()?)?;
    let proof = attempt.proof(&exchange)?;
    let proven = next(exchange.read(&mut open, &proof.message)?)?;
    let own = proof.computer.offer(&KeyPair::generate(), "sdp", None);
    expect_that!(
        proven.read(own.message()),
        err(matches_pattern!(OfferError::NotKnown))
    );
    Ok(())
}

/// A known message at the place of another one ends the connection, whoever reads it.
#[gtest]
fn each_message_has_its_place() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let (pairing, connecting) = (&examples.pairing, &examples.occupied);
    let connection = examples.connection(&pairing.challenge)?;
    let exchange = || -> eyre::Result<_> {
        let open = pairing.open()?;
        Ok((pairing.exchange(&connection, &open)?, open))
    };
    let proven = || -> eyre::Result<service::Proven> {
        let (exchange, mut open) = exchange()?;
        next(exchange.read(&mut open, &pairing.ke3)?)
    };
    for (message, places) in [
        (&connecting.introduction, [true, false, false, false, false]),
        (&pairing.ke1, [false, true, true, true, false]),
        (&connecting.offer, [false, true, false, false, true]),
        (&connecting.answer, [false; 5]),
    ] {
        let (exchange, mut open) = exchange()?;
        let is_order = |error: &MessageError| matches!(error, MessageError::Order);
        let out_of_order = [
            matches!(
                viewer::Introduction::read(message, &OWN),
                Err(IntroductionError::Message(MessageError::Order))
            ),
            connection
                .clone()
                .read(message)
                .err()
                .as_ref()
                .is_some_and(is_order),
            matches!(
                pairing.viewer(&pairing.introduction)?.read(message),
                Err(viewer::PairError::Message(MessageError::Order))
            ),
            matches!(
                exchange.read(&mut open, message),
                Err(service::PairError::Message(MessageError::Order))
            ),
            matches!(
                proven()?.read(message),
                Err(OfferError::Message(MessageError::Order))
            ),
        ];
        expect_that!(out_of_order, eq(places.map(|place| !place)), "{message}");
        let answered = examples.sent()?.read(message);
        let has_place = message == &connecting.answer;
        expect_that!(answered.is_ok(), eq(has_place), "{message}");
    }
    Ok(())
}

/// What was recorded on one connection is worth nothing on another one.
#[gtest]
fn an_offer_counts_for_one_connection() -> eyre::Result<()> {
    let office = Arc::new(KeyPair::generate());
    let connect = |service: &Arc<KeyPair>| -> eyre::Result<service::Connection> {
        let name = Name::new("office")?;
        Ok(service::Connection::new(
            Arc::clone(service),
            name,
            "1.0.0",
            None,
        ))
    };
    let connection = connect(&office)?;
    let computer = known(connection.message(), office.public())?;
    let recorded = computer.offer(&KeyPair::generate(), "sdp", None);
    unchecked(&connection, recorded.message())?.check(|_| true)?;

    let elsewhere = Arc::new(KeyPair::generate());
    for connection in [connect(&office)?, connect(&elsewhere)?] {
        let refused = unchecked(&connection, recorded.message())?.check(|_| true);
        expect_that!(refused, err(matches_pattern!(OfferError::NotKnown)));
    }
    Ok(())
}

/// An answer counts for one offer, of one viewer, by the computer it went to.
#[gtest]
fn an_answer_counts_for_one_offer() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.occupied;
    let service = examples.service()?.public();
    let answer = examples.received()?.answer("sdp");
    let offer = |viewer: &KeyPair, sdp| -> eyre::Result<viewer::Offer> {
        Ok(known(&example.introduction, service)?.offer(viewer, sdp, None))
    };

    // Somebody who answers in place of the computer, and repeats its introduction.
    let impostor = Arc::new(KeyPair::generate());
    let impostor = service::Connection::repeating(impostor, example.introduction.clone());
    let forged = checked(&impostor, &example.offer, |_| true)?;

    for (sent, answer) in [
        (offer(&examples.viewer()?, "another sdp")?, &answer),
        (offer(&KeyPair::generate(), &example.viewer_sdp)?, &answer),
        (examples.sent()?, &forged.answer("sdp")),
    ] {
        expect_that!(
            sent.read(answer),
            err(matches_pattern!(MessageError::Signature))
        );
    }
    Ok(())
}

/// The viewer makes no offer to a computer with another key than the known one.
#[gtest]
fn another_key_is_not_recognized() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let introduction = introduced(&examples.occupied.introduction)?;
    let key = examples.service()?.public();
    expect_that!(introduction.key(), eq(key));
    expect_that!(introduction.name(), eq(&examples.name));
    let remembered = KeyPair::generate().public();
    expect_that!(
        introduction.recognize(&remembered, None).err(),
        some(eq(viewer::AnotherKey { key }))
    );
    Ok(())
}

/// Another major version is told from everything else, whatever that has beside its version.
#[gtest]
fn the_version_comes_before_the_rest() -> eyre::Result<()> {
    let metadata = |data: &str| {
        let message = format!(r#"{{"type":"device-metadata","data":{{{data}}}}}"#);
        viewer::Introduction::read(&message, &OWN)
    };
    let newer = metadata(r#""deviceVersion":"2.1.0","source":"guest","key":7"#);
    expect_that!(
        newer,
        err(matches_pattern!(IntroductionError::AnotherMajor {
            version: eq(&Version::new(2, 1, 0))
        }))
    );
    for version in [r#""deviceVersion":"new","#, ""] {
        let unreadable = metadata(&format!(r#"{version}"source":"guest""#));
        expect_that!(
            unreadable,
            err(matches_pattern!(IntroductionError::NoVersion))
        );
    }
    for source in [r#","source":"hdmi""#, ""] {
        let jetkvm = metadata(&format!(r#""deviceVersion":"0.5.12"{source}"#));
        expect_that!(
            jetkvm,
            err(matches_pattern!(IntroductionError::AnotherSource))
        );
    }
    let without_key = metadata(r#""deviceVersion":"1.9.0","source":"guest""#);
    expect_that!(
        without_key,
        err(matches_pattern!(IntroductionError::Message(anything())))
    );

    let examples = Examples::read()?;
    let introduction = introduced(&examples.occupied.introduction)?;
    expect_that!(introduction.version().to_string(), eq(&examples.version));
    Ok(())
}

/// A viewer gets its own place back, and that of another one only when it named that one.
#[gtest]
fn a_viewer_replaces_only_whom_it_was_told_about() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let own = examples.viewer()?.public();
    let other = examples.other.key;
    let third = KeyPair::generate().public();

    let plain = examples.received()?;
    expect_that!(plain.may_replace(&own), eq(true));
    expect_that!(plain.may_replace(&other), eq(false));

    let connection = examples.connection(&examples.take_over.challenge)?;
    let told = checked(&connection, &examples.take_over.offer, |_| true)?;
    expect_that!(told.may_replace(&own), eq(true));
    expect_that!(told.may_replace(&other), eq(true));
    expect_that!(told.may_replace(&third), eq(false));

    // Asking only if the place is free leaves it to everyone, even another viewer with the same key.
    let connection = examples.connection(&examples.occupied.challenge)?;
    let computer = known(
        &examples.occupied.introduction,
        examples.service()?.public(),
    )?;
    let sent = computer.offer_if_free(&examples.viewer()?, &examples.occupied.viewer_sdp);
    expect_that!(sent.message(), contains_substring(r#"\"ifFree\":true"#));
    expect_that!(examples.occupied.offer, not(contains_substring("ifFree")));
    let gentle = checked(&connection, sent.message(), |key| *key == own)?;
    expect_that!(gentle.may_replace(&own), eq(false));
    expect_that!(gentle.may_replace(&other), eq(false));
    let message::Occupied { name, key } = &examples.other;
    let answer = answered(sent.read(&gentle.occupied(name.clone(), *key))?)?;
    expect_that!(answer.place, matches_pattern!(Place::Occupied(anything())));
    Ok(())
}

/// A later minor version can add fields and messages.
#[gtest]
fn what_is_unknown_is_ignored() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.occupied;
    let connection = examples.connection(&example.challenge)?;
    let sent = examples.sent()?;
    let news = r#"{"type":"news","data":{"key":1}}"#;
    expect_that!(viewer::Introduction::read(news, &OWN)?, none());
    let Read::Unknown(connection) = connection.read(news)? else {
        return Err(eyre::eyre!("the message is known"));
    };
    let Read::Unknown(sent) = sent.read(news)? else {
        return Err(eyre::eyre!("the message is known"));
    };
    // Both go on.
    let offer = unchecked(&connection, sent.message())?.check(|_| true);
    expect_that!(offer, ok(anything()));

    // A field beside the known ones, in the message and in what is signed.
    let wide = example
        .offer
        .replacen(r#""data":{"#, r#""data":{"more":[1],"#, 1);
    let offer = unchecked(&connection, &wide)?.check(|_| true);
    expect_that!(offer, ok(anything()));
    let answered: message::Answered = serde_json::from_str(r#"{"sdp":"v=0","more":true}"#)?;
    expect_that!(answered.sdp, some(eq("v=0")));
    Ok(())
}

/// Messages that are too long, cut off, or not complete.
#[gtest]
fn what_is_no_message_ends_the_connection() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.occupied;
    let connection = examples.connection(&example.challenge)?;

    // The first two messages have less room than the others.
    let long = |length| format!(r#"{{"type":"news","data":"{}"}}"#, "x".repeat(length));
    let padded = |text: &str| format!("{text}{}", " ".repeat(4096));
    expect_that!(connection.clone().read(&long(60_000)), ok(anything()));
    for too_long in [
        connection.clone().read(&long(70_000)).err(),
        examples.sent()?.read(&long(70_000)).err(),
        connection
            .clone()
            .read(&padded(&examples.pairing.ke1))
            .err(),
    ] {
        expect_that!(too_long, some(matches_pattern!(MessageError::TooLong)));
    }
    expect_that!(
        viewer::Introduction::read(&padded(&example.introduction), &OWN),
        err(matches_pattern!(IntroductionError::Message(
            matches_pattern!(MessageError::TooLong)
        )))
    );

    // Cut off at each character
    let cut = |text: &str| -> Vec<String> {
        let ends = text.char_indices().map(|(end, _)| end);
        ends.map(|end| text[..end].to_owned()).collect()
    };
    for text in cut(&example.offer)
        .iter()
        .chain(&cut(&examples.pairing.ke1))
    {
        expect_that!(connection.clone().read(text), err(anything()), "{text}");
    }
    for text in cut(&example.answer) {
        expect_that!(examples.sent()?.read(&text), err(anything()), "{text}");
    }
    for text in cut(&example.introduction) {
        expect_that!(introduced(&text), err(anything()), "{text}");
    }

    // A field that is there twice, or not at all
    let key = format!(r#""key":"{}""#, examples.viewer_public);
    let twice = example.offer.replacen(&key, &format!("{key},{key}"), 1);
    expect_that!(connection.clone().read(&twice), err(anything()));
    let without = example.offer.replacen(&format!("{key},"), "", 1);
    expect_that!(connection.clone().read(&without), err(anything()));
    Ok(())
}

/// An answer that the computer signed still has to say exactly one thing.
#[gtest]
fn an_answer_says_one_thing() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let message::Occupied { name, key } = &examples.other;
    let nothing = message::Answered::default();
    let both = message::Answered {
        sdp: Some("v=0".into()),
        occupied: Some(message::Occupied {
            name: name.clone(),
            key: *key,
        }),
        ..message::Answered::default()
    };
    for answered in [nothing, both] {
        expect_that!(
            examples.sent()?.read(&examples.received()?.sign(&answered)),
            err(matches_pattern!(MessageError::Unclear))
        );
    }
    Ok(())
}

/// Damaged messages never panic, and whatever still counts is what was signed.
#[gtest]
fn noise_is_never_taken_for_a_message() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.occupied;
    let connection = examples.connection(&example.challenge)?;
    let code = Code::random();
    let pairing = &examples.pairing;
    let messages = [
        &example.introduction,
        &example.offer,
        &example.answer,
        &examples.pairing.ke1,
        &examples.pairing.ke2,
        &examples.pairing.ke3,
    ];
    let mut random = StdRng::seed_from_u64(38);
    for round in 0..2_000 {
        // Half of the rounds begin with a real message, and overwrite and cut some of it.
        let mut bytes = if round % 2 == 0 {
            let mut noise = vec![0; random.gen_range(0..200)];
            random.fill_bytes(&mut noise);
            noise
        } else {
            let index = random.gen_range(0..messages.len());
            messages[index].clone().into_bytes()
        };
        for _ in 0..random.gen_range(0..4) {
            if !bytes.is_empty() {
                let index = random.gen_range(0..bytes.len());
                bytes[index] = random.r#gen();
            }
        }
        if random.gen_range(0..4) == 0 {
            bytes.truncate(random.gen_range(0..=bytes.len()));
        }
        let text = String::from_utf8_lossy(&bytes);

        match connection.clone().read(&text) {
            Ok(Read::Next(service::Message::Offer(offer))) => {
                if let Ok(Checked::Offer(offer)) = offer.check(|_| true) {
                    expect_that!(offer.sdp(), eq(&example.viewer_sdp));
                }
            }
            Ok(Read::Next(service::Message::Pair(request))) => {
                let mut open = OpenCode::new(&code);
                let exchange = open.answer(request)?;
                let proven = exchange.read(&mut open, &pairing.ke3);
                expect_that!(proven, err(anything()));
            }
            Ok(Read::Unknown(_)) | Err(_) => {}
        }
        if let Ok(Read::Next(Reply::Answer(answer))) = examples.sent()?.read(&text) {
            expect_that!(answer.place, matches_pattern!(Place::Occupied(anything())));
        }
        if let Ok(Read::Next(proof)) = pairing.viewer(&pairing.introduction)?.read(&text) {
            expect_that!(proof.message, eq(&pairing.ke3));
        }
        if let Ok(introduction) = introduced(&text) {
            introduction.key().to_string().parse::<PublicKey>()?;
        }
        expect_that!(text.parse::<PublicKey>(), err(anything()));
    }
    Ok(())
}

/// Both keys come back from their text, the private one with a line end behind it as in a file.
#[gtest]
fn keys_come_back_from_their_text() -> eyre::Result<()> {
    for _ in 0..50 {
        let pair = KeyPair::generate();
        let file = format!("{}\n", *pair.to_text());
        let read: KeyPair = file.parse()?;
        expect_that!(read.public(), eq(pair.public()));
        expect_that!(*read.to_text(), eq(&*pair.to_text()));
        let text = pair.public().to_string();
        expect_that!(text.parse::<PublicKey>()?, eq(pair.public()));
        // A double click marks all of it.
        expect_that!(text, not(contains_substring("-")));
        expect_that!(text.len(), eq(48));
    }
    Ok(())
}

/// What a person can paste by mistake, and keys that prove nothing, are refused.
#[gtest]
fn other_texts_are_no_keys() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let public = &examples.viewer_public;
    let private = &examples.service;
    let refused = |text: &str| text.parse::<PublicKey>().err();
    expect_that!(refused(private), some(eq(KeyError::Private)));
    expect_that!(
        public.parse::<KeyPair>().err(),
        some(eq(KeyError::NotPrivate))
    );

    // The last character has two bits that belong to no byte, which only zeroes may fill.
    let (start, last) = public.split_at(public.len() - 1);
    expect_that!(last, eq("g"));
    for text in [
        "",
        "pair_",
        &public["pair_".len()..],
        start,
        &format!("{start}h"),
        &format!("{public}="),
        &format!("{public}A"),
        &format!(" {public}"),
        &format!("pair_{}", "+".repeat(43)),
        &format!("pair_{}", "é".repeat(43)),
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleExampleExampleExampleExampleExam user@host",
    ] {
        expect_that!(refused(text), some(eq(KeyError::NotPublic)), "{text}");
    }

    let text_of = |first: u8, between: u8, last: u8| {
        let mut bytes = [between; 32];
        (bytes[0], bytes[31]) = (first, last);
        format!("pair_{}", BASE64URL.encode(bytes))
    };
    for (text, why) in [
        (text_of(1, 0, 0), "anybody can sign for the neutral element"),
        (text_of(2, 0, 0), "it is no point"),
        // 2^255 - 19 + 3 is the same coordinate as 3.
        (text_of(0xf0, 0xff, 0x7f), "it is a second encoding"),
    ] {
        expect_that!(refused(&text), some(eq(KeyError::Unusable)), "{why}");
    }
    expect_that!(refused(&text_of(3, 0, 0)), none());
    Ok(())
}

/// No error and no log shows a private key or a code.
#[gtest]
fn a_secret_is_never_shown() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.pairing;
    let seed = &examples.service["private_pair_".len()..];
    let cut = &examples.service[..examples.service.len() - 2];
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let attempt = Attempt::new(&code)?;
    let request = attempt.request()?;
    let shown = [
        format!("{:?}", examples.service()?),
        format!("{:?}", examples.connection(&example.challenge)?),
        format!("{:?}", examples.received()?),
        format!("{:?}", cut.parse::<KeyPair>()),
        format!("{:?}", format!("{}x", code.as_str()).parse::<Code>()),
        format!("{code:?} {open:?} {:?} {request:?}", attempt.pairing),
        format!("{:?}", open.answer(request)?),
    ];
    for shown in shown {
        expect_that!(shown, not(contains_substring(&seed[..20])));
        expect_that!(shown, not(contains_substring(code.as_str())));
    }
    Ok(())
}

/// A code has eight digits, however a person groups them.
#[gtest]
fn a_code_is_eight_digits() -> eyre::Result<()> {
    for text in ["00427183", "0042 7183", "0042-7183\n", " 00 42 71 83 "] {
        let code: Code = text.parse()?;
        expect_that!(code.as_str(), eq("00427183"), "{text:?}");
    }
    for text in [
        "",
        "0042718",
        "004271833",
        "0042718x",
        "٠٠٤٢٧١٨٣",
        "0042\t7183",
    ] {
        let refused = text.parse::<Code>().err();
        expect_that!(refused, some(eq(CodeError)), "{text:?}");
    }
    let code = Code::random();
    expect_that!(code.as_str().parse::<Code>()?.as_str(), eq(code.as_str()));
    Ok(())
}

#[gtest]
fn a_name_is_short_and_safe_to_print() {
    let name = Name::new(" Anna's laptop ü ");
    expect_that!(name, ok(displays_as(eq(" Anna's laptop ü "))));
    expect_that!(Name::new(&"x".repeat(64)), ok(anything()));
    for text in ["", "a\u{1b}[2Jb", "a\n", &"x".repeat(65)] {
        expect_that!(Name::new(text), err(anything()), "{text:?}");
    }
}
