//! The exchange between the two roles, and what somebody in between or in place of one can try.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD as BASE64URL};
use color_eyre::eyre;
use googletest::prelude::*;
use rand::rngs::StdRng;
use rand::{Rng as _, RngCore as _, SeedableRng as _};
use serde::Deserialize;

use crate::message::{self, Bytes};
use crate::opaque::fixed;
use crate::service::{self, OfferError, OpenCode, UsedUp};
use crate::viewer::{self, Answer};
use crate::{Code, CodeError, KeyError, KeyPair, MessageError, Name, PublicKey};

/// Fixed exchanges, down to each byte.
///
/// Another program made them, from the text of ADR 38 and the RFCs that it names.
/// A change of this file is a change of the protocol, and so of the major version.
/// The descriptions are any text, as the crate never reads them.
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
    /// What the service has of the code, and what each side keeps between two messages.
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
            "../tests/examples.json"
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
            *challenge,
        ))
    }

    /// The offer of the first connection as the viewer has sent it.
    fn sent(&self) -> eyre::Result<viewer::Offer> {
        let computer = known(&self.occupied.introduction, self.service()?.public())?;
        Ok(computer.offer(&self.viewer()?, &self.occupied.viewer_sdp, None))
    }

    /// The same offer as the service has checked it.
    fn received(&self) -> eyre::Result<service::Offer> {
        let viewer = self.viewer()?.public();
        let connection = self.connection(&self.occupied.challenge)?;
        Ok(unchecked(&connection, &self.occupied.offer)?.check(|key| *key == viewer)?)
    }
}

impl PairingExample {
    /// The code as the service has it.
    fn open(&self) -> eyre::Result<OpenCode> {
        let (Bytes(setup), Bytes(record)) = (&self.setup, &self.record);
        let registration = fixed::registration(setup, record)?;
        Ok(OpenCode::with_registration(registration))
    }

    /// The viewer, after the first message on a connection that began with `introduction`.
    fn viewer(&self, introduction: &str) -> eyre::Result<viewer::Pairing> {
        let introduction = viewer::Introduction::read(introduction)?;
        let Bytes(state) = &self.viewer_state;
        let state = fixed::viewer(state, self.code.parse()?)?;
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

/// Reads the introduction of a computer that the viewer knows.
fn known(introduction: &str, key: PublicKey) -> eyre::Result<viewer::Computer> {
    Ok(viewer::Introduction::read(introduction)?.recognize(&key)?)
}

fn unchecked(
    connection: &service::Connection,
    message: &str,
) -> eyre::Result<service::UncheckedOffer> {
    match connection.clone().read(message)? {
        service::Message::Offer(offer) => Ok(offer),
        other => Err(eyre::eyre!("no offer: {other:?}")),
    }
}

fn request(connection: &service::Connection, message: &str) -> eyre::Result<service::PairRequest> {
    match connection.clone().read(message)? {
        service::Message::Pair(request) => Ok(request),
        other => Err(eyre::eyre!("no pairing: {other:?}")),
    }
}

/// A connection on which a viewer pairs, up to its first message.
struct Attempt {
    connection: service::Connection,
    pairing: viewer::Pairing,
    viewer: PublicKey,
}

impl Attempt {
    fn new(code: &Code) -> eyre::Result<Self> {
        let office = Arc::new(KeyPair::generate());
        let connection = service::Connection::new(office, Name::new("office")?, "1.0.0");
        let viewer = KeyPair::generate();
        let introduction = viewer::Introduction::read(connection.message())?;
        Ok(Self {
            pairing: introduction.pair(&viewer, &Name::new("laptop")?, code),
            connection,
            viewer: viewer.public(),
        })
    }

    fn request(&self) -> eyre::Result<service::PairRequest> {
        request(&self.connection, self.pairing.message())
    }

    /// The viewer's last message, which only one with the right code has.
    fn proof(&self, exchange: &service::Exchange) -> eyre::Result<String> {
        let paired = self.pairing.finish(exchange.message())?;
        paired
            .map(|paired| paired.message)
            .ok_or_else(|| eyre::eyre!("another message"))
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
    let Some(Answer::Occupied(other)) = sent.read_answer(&example.answer)? else {
        return Err(eyre::eyre!("the place is not occupied"));
    };
    expect_that!(other.name(), eq(name));

    // The viewer takes it.
    let example = &examples.take_over;
    let connection = examples.connection(&example.challenge)?;
    expect_that!(connection.message(), eq(&example.introduction));
    let computer = known(&example.introduction, service.public())?;
    let sent = computer.offer(&viewer, &example.viewer_sdp, Some(&other));
    expect_that!(sent.message(), eq(&example.offer));
    let received = unchecked(&connection, &example.offer)?.check(|_| true)?;
    let sdp = example.service_sdp.clone().unwrap_or_default();
    expect_that!(received.answer(&sdp), eq(&example.answer));
    expect_that!(
        sent.read_answer(&example.answer)?,
        some(eq(&Answer::Accepted { sdp }))
    );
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

    // The viewer finishes with the last message of the example.
    let pairing = example.viewer(&example.introduction)?;
    let paired = pairing.finish(&example.ke2)?;
    expect_that!(paired.map(|paired| paired.message), some(eq(&example.ke3)));

    // The service takes it, and knows who that was.
    let mut open = example.open()?;
    let exchange = example.exchange(&connection, &open)?;
    expect_that!(
        exchange.finish(&mut open, &example.ke3)?,
        some(eq(&service::Viewer {
            key: examples.viewer()?.public(),
            name: example.name.clone(),
        }))
    );

    // What the service answers with random numbers of its own suits the viewer as well.
    let mut open = example.open()?;
    let exchange = open.answer(request(&connection, &example.ke1)?)?;
    let paired = pairing.finish(exchange.message())?;
    let message = paired.map(|paired| paired.message).unwrap_or_default();
    expect_that!(exchange.finish(&mut open, &message)?, some(anything()));
    Ok(())
}

/// The viewer that knows the code gets in, once, and is the one that asked.
#[gtest]
fn a_code_lets_one_viewer_in() -> eyre::Result<()> {
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let (first, second) = (Attempt::new(&code)?, Attempt::new(&code)?);
    let with_first = open.answer(first.request()?)?;
    let with_second = open.answer(second.request()?)?;
    let (first_proof, second_proof) = (first.proof(&with_first)?, second.proof(&with_second)?);

    // The proof of one connection does not count for the other.
    expect_that!(with_first.finish(&mut open, &second_proof), err(anything()));

    let viewer = with_first.finish(&mut open, &first_proof)?;
    expect_that!(viewer.map(|viewer| viewer.key), some(eq(first.viewer)));

    // The code is used now: for the one that had begun, for the same proof again, and for others.
    expect_that!(
        with_second.finish(&mut open, &second_proof),
        err(anything())
    );
    expect_that!(with_first.finish(&mut open, &first_proof), err(anything()));
    let late = Attempt::new(&code)?.request()?;
    expect_that!(open.answer(late).err(), some(eq(UsedUp)));
    Ok(())
}

/// Both sides see that the code is wrong, and each try counts, whether or not it ends.
#[gtest]
fn three_tries_are_all() -> eyre::Result<()> {
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let guess = Attempt::new(&wrong(&code)?)?;

    let exchange = open.answer(guess.request()?)?;
    expect_that!(
        guess.pairing.finish(exchange.message()),
        err(matches_pattern!(viewer::PairError::WrongCode))
    );
    let made_up = message::Exchanged {
        message: Bytes([7; 64]),
    };
    expect_that!(
        exchange.finish(&mut open, &message::encode("pair", made_up)),
        err(matches_pattern!(service::PairError::NotValid))
    );

    // One that leaves without a word, and the last one, which may finish.
    open.answer(guess.request()?)?;
    let last = Attempt::new(&code)?;
    let exchange = open.answer(last.request()?)?;
    let fourth = Attempt::new(&code)?.request()?;
    expect_that!(open.answer(fourth).err(), some(eq(UsedUp)));
    let proof = last.proof(&exchange)?;
    expect_that!(exchange.finish(&mut open, &proof)?, some(anything()));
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
        exchange.finish(&mut open, &proof),
        err(matches_pattern!(service::PairError::NotValid))
    );
    // It has cost the new one nothing.
    for _ in 0..3 {
        open.answer(attempt.request()?)?;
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
            let paired = pairing.finish(&example.ke2);
            expect_that!(paired, err(anything()), "{introduction}");
        }
    }

    // The first message, which has the key of the viewer.
    let sent = example.viewer(&example.introduction)?;
    for message in changed(&example.ke1) {
        let Ok(service::Message::Pair(request)) = connection.clone().read(&message) else {
            continue;
        };
        let exchange = example.open()?.answer(request)?;
        let paired = sent.finish(exchange.message());
        expect_that!(paired, err(anything()), "{message}");
    }

    // The other two.
    for message in changed(&example.ke2) {
        if let Ok(paired) = sent.finish(&message) {
            expect_that!(paired, none(), "{message}");
        }
    }
    for message in changed(&example.ke3) {
        let mut open = example.open()?;
        let exchange = example.exchange(&connection, &open)?;
        if let Ok(viewer) = exchange.finish(&mut open, &message) {
            expect_that!(viewer, none(), "{message}");
        }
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
        let Ok(service::Message::Offer(offer)) = connection.clone().read(&message) else {
            continue;
        };
        expect_that!(offer.check(|_| true), err(anything()), "{message}");
    }

    // Both kinds of answer.
    let sent = examples.sent()?;
    let accepted = examples.received()?.answer("sdp");
    for message in changed(&accepted).chain(changed(&example.answer)) {
        if let Ok(answer) = sent.read_answer(&message) {
            expect_that!(answer, none(), "{message}");
        }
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

/// Whoever passes a pairing on and then offers with a key of their own gets nowhere, even if the
/// service asks only whether the pairing worked.
#[gtest]
fn whoever_relays_a_pairing_gains_nothing() -> eyre::Result<()> {
    let code = Code::random();
    let mut open = OpenCode::new(&code);
    let mut attempt = Attempt::new(&code)?;
    let service::Message::Pair(request) = attempt.connection.read(attempt.pairing.message())?
    else {
        return Err(eyre::eyre!("no pairing"));
    };
    let exchange = open.answer(request)?;
    let proof = attempt.proof(&exchange)?;
    let paired = exchange.finish(&mut open, &proof)?;
    expect_that!(paired, some(anything()));

    let in_between = KeyPair::generate();
    let introduction = viewer::Introduction::read(attempt.connection.message())?;
    let key = introduction.key();
    let own = introduction
        .recognize(&key)?
        .offer(&in_between, "sdp", None);
    let refused = unchecked(&attempt.connection, own.message())?.check(|_| paired.is_some());
    expect_that!(refused, err(matches_pattern!(OfferError::NotKnown)));
    Ok(())
}

/// A connection has one pairing at most, and then one offer.
#[gtest]
fn each_message_has_its_place() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let (pair, offer) = (&examples.pairing.ke1, &examples.occupied.offer);
    for (first, second) in [(pair, pair), (offer, offer), (offer, pair)] {
        let mut connection = examples.connection(&examples.occupied.challenge)?;
        connection.read(first)?;
        expect_that!(
            connection.read(second),
            err(matches_pattern!(MessageError::Order))
        );
    }
    let mut connection = examples.connection(&examples.occupied.challenge)?;
    connection.read(pair)?;
    expect_that!(connection.read(offer), ok(anything()));
    Ok(())
}

/// What was recorded on one connection is worth nothing on another one.
#[gtest]
fn an_offer_counts_for_one_connection() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let Bytes(challenge) = examples.occupied.challenge;
    let name = || examples.name.clone();
    let again = service::Connection::new(examples.service()?, name(), &examples.version);
    let elsewhere = service::Connection::with_challenge(
        Arc::new(KeyPair::generate()),
        name(),
        &examples.version,
        challenge,
    );
    for connection in [again, elsewhere] {
        let refused = unchecked(&connection, &examples.occupied.offer)?.check(|_| true);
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
    let forged = unchecked(&impostor, &example.offer)?.check(|_| true)?;

    for (sent, answer) in [
        (offer(&examples.viewer()?, "another sdp")?, &answer),
        (offer(&KeyPair::generate(), &example.viewer_sdp)?, &answer),
        (examples.sent()?, &forged.answer("sdp")),
    ] {
        expect_that!(
            sent.read_answer(answer),
            err(matches_pattern!(MessageError::Signature))
        );
    }
    Ok(())
}

/// The viewer makes no offer to a computer with another key than the known one.
#[gtest]
fn another_key_is_not_recognized() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let introduction = viewer::Introduction::read(&examples.occupied.introduction)?;
    let key = examples.service()?.public();
    expect_that!(introduction.key(), eq(key));
    expect_that!(introduction.name(), eq(&examples.name));
    let remembered = KeyPair::generate().public();
    expect_that!(
        introduction.recognize(&remembered).err(),
        some(eq(viewer::AnotherKey { key }))
    );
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
    let told = unchecked(&connection, &examples.take_over.offer)?.check(|_| true)?;
    expect_that!(told.may_replace(&own), eq(true));
    expect_that!(told.may_replace(&other), eq(true));
    expect_that!(told.may_replace(&third), eq(false));
    Ok(())
}

/// A later minor version can add fields and messages.
#[gtest]
fn what_is_unknown_is_ignored() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.occupied;
    let connection = examples.connection(&example.challenge)?;
    let sent = examples.sent()?;
    expect_that!(
        connection
            .clone()
            .read(r#"{"type":"news","data":{"key":1}}"#),
        ok(matches_pattern!(service::Message::Other))
    );
    expect_that!(sent.read_answer(r#"{"type":"news"}"#), ok(none()));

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

/// Messages that are too long, cut off, or of the other role.
#[gtest]
fn what_is_no_message_ends_the_connection() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.occupied;
    let connection = examples.connection(&example.challenge)?;
    let sent = examples.sent()?;

    // The first two messages have less room than the others.
    let long = |length| format!(r#"{{"type":"news","data":"{}"}}"#, "x".repeat(length));
    let padded = |text: &str| format!("{text}{}", " ".repeat(4096));
    expect_that!(connection.clone().read(&long(60_000)), ok(anything()));
    for too_long in [
        connection.clone().read(&long(70_000)).err(),
        sent.read_answer(&long(70_000)).err(),
        viewer::Introduction::read(&padded(&example.introduction)).err(),
        connection
            .clone()
            .read(&padded(&examples.pairing.ke1))
            .err(),
    ] {
        expect_that!(too_long, some(matches_pattern!(MessageError::TooLong)));
    }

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
        expect_that!(sent.read_answer(&text), err(anything()), "{text}");
    }
    for text in cut(&example.introduction) {
        expect_that!(viewer::Introduction::read(&text), err(anything()), "{text}");
    }

    // The order is wrong: an answer, or an offer, comes first.
    expect_that!(viewer::Introduction::read(&example.answer), err(anything()));
    expect_that!(viewer::Introduction::read(&example.offer), err(anything()));
    expect_that!(
        connection.clone().read(&example.answer),
        ok(matches_pattern!(service::Message::Other))
    );
    expect_that!(sent.read_answer(&example.introduction), ok(none()));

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
    let (sent, received) = (examples.sent()?, examples.received()?);
    let nothing = message::Answered::default();
    let both = message::Answered {
        sdp: Some("v=0".into()),
        occupied: Some(examples.other),
    };
    for answered in [nothing, both] {
        expect_that!(
            sent.read_answer(&received.sign(&answered)),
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
    let sent = examples.sent()?;
    let code = Code::random();
    let attempt = Attempt::new(&code)?;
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
            Ok(service::Message::Offer(offer)) => {
                if let Ok(offer) = offer.check(|_| true) {
                    expect_that!(offer.sdp(), eq(&example.viewer_sdp));
                }
            }
            Ok(service::Message::Pair(request)) => {
                let mut open = OpenCode::new(&code);
                let exchange = open.answer(request)?;
                let finished = exchange.finish(&mut open, &examples.pairing.ke3);
                expect_that!(finished, err(anything()));
            }
            Ok(service::Message::Other) | Err(_) => {}
        }
        if let Ok(Some(answer)) = sent.read_answer(&text) {
            expect_that!(answer, matches_pattern!(Answer::Occupied(anything())));
        }
        if let Ok(paired) = attempt.pairing.finish(&text) {
            expect_that!(paired, none());
        }
        if let Ok(introduction) = viewer::Introduction::read(&text) {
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
    let name = Name::new(" Anna's laptop ü\n");
    expect_that!(name, ok(displays_as(eq("Anna's laptop ü"))));
    expect_that!(Name::new(&"x".repeat(64)), ok(anything()));
    for text in ["", "  ", "a\u{1b}[2Jb", "a\nb", &"x".repeat(65)] {
        expect_that!(Name::new(text), err(anything()), "{text:?}");
    }
}
