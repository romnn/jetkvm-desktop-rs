//! The password of a computer, besides the key of the viewer.

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use color_eyre::eyre;
use googletest::prelude::*;
use serde::Deserialize;

use super::{
    Attempt, Examples, answered, changed, checked, counts, introduced, known, next, unchecked,
};
use crate::message::{self, Bytes};
use crate::opaque::{self, Profile, Step, fixed};
use crate::service::{
    self, Checked, OfferError, OpenCode, PasswordExchange, PasswordExchangeError,
    PasswordRegistration, PasswordRequest, PasswordRequired, PasswordTries,
};
use crate::viewer::{self, Challenge, PasswordProof, Place, Reply};
use crate::{Code, KeyPair, MessageError, Name, Password, Read};

/// A connection of a viewer that knows the password.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PasswordExample {
    challenge: Bytes<32>,
    introduction: String,
    viewer_sdp: String,
    service_sdp: String,
    offer: String,
    answer: String,
    /// The answer in place of KE2 when the viewer has to wait.
    retry_after: String,
    password: String,
    registration: String,
    ke1: Bytes<{ opaque::KE1 }>,
    ke2: String,
    ke3: String,
    /// What each side keeps between two messages, as `opaque-ke` writes it.
    viewer_state: Bytes<192>,
    service_state: Bytes<128>,
}

impl PasswordExample {
    /// The offer as the viewer has sent it.
    fn sent(&self, examples: &Examples) -> eyre::Result<viewer::Offer> {
        self.sent_after(&self.introduction, examples)
    }

    /// The offer of a viewer that got this `introduction`.
    fn sent_after(&self, introduction: &str, examples: &Examples) -> eyre::Result<viewer::Offer> {
        let computer = known(introduction, examples.service()?.public())?;
        let Bytes(state) = &self.viewer_state;
        let state = fixed::viewer(Profile::Password, state, self.password.as_bytes())?;
        let Bytes(ke1) = self.ke1;
        let offered = message::Offered {
            sdp: self.viewer_sdp.clone(),
            take_over: None,
            if_free: false,
            password: Some(message::OfferedPassword {
                message: Some(Bytes(ke1)),
            }),
        };
        let proof = PasswordProof::Begun(Box::new(state));
        Ok(computer.sign(&examples.viewer()?, &offered, proof))
    }

    /// The same offer as the service has checked it.
    fn request(&self, examples: &Examples) -> eyre::Result<PasswordRequest> {
        let connection = examples.connection(&self.challenge)?;
        let registration = self.registration.parse()?;
        let offer = unchecked(&connection, &self.offer)?;
        request(offer.check(|_| true, Some(&registration))?)
    }

    /// The service, after it has answered that.
    fn exchange(&self, examples: &Examples) -> eyre::Result<PasswordExchange> {
        #[derive(Deserialize)]
        struct Message {
            data: message::Challenge,
        }

        let Bytes(state) = &self.service_state;
        let state = fixed::service(state)?;
        let Message { data } = serde_json::from_str(&self.ke2)?;
        let message::Challenge {
            message: Bytes(message),
            ..
        } = data;
        Ok(self.request(examples)?.resumed(Step { message, state }))
    }
}

fn request(checked: Checked) -> eyre::Result<PasswordRequest> {
    match checked {
        Checked::Password(request) => Ok(*request),
        other => Err(eyre::eyre!("no password: {other:?}")),
    }
}

fn challenged(read: Read<Reply, viewer::Offer>) -> eyre::Result<Challenge> {
    match next(read)? {
        Reply::Challenge(challenge) => Ok(*challenge),
        Reply::Answer(answer) => Err(eyre::eyre!("no password: {answer:?}")),
    }
}

/// A computer with a password, and a viewer that it knows.
struct Office {
    key: Arc<KeyPair>,
    viewer: KeyPair,
    password: Password,
    registration: PasswordRegistration,
}

impl Office {
    fn new() -> eyre::Result<Self> {
        let password = Password::new("open sesame")?;
        Ok(Self {
            key: Arc::new(KeyPair::generate()),
            viewer: KeyPair::generate(),
            registration: PasswordRegistration::new(&password),
            password,
        })
    }

    fn connection(&self) -> eyre::Result<service::Connection> {
        let key = Arc::clone(&self.key);
        Ok(service::Connection::new(key, Name::new("office")?, "1.0.0"))
    }

    fn offer(
        &self,
        connection: &service::Connection,
        password: Option<&Password>,
    ) -> eyre::Result<viewer::Offer> {
        let introduction = introduced(connection.message())?;
        let computer = introduction.recognize(&self.key.public(), password.cloned())?;
        Ok(computer.offer(&self.viewer, "the viewer's SDP", None))
    }

    /// Reads an offer by the password of the computer.
    fn check(
        &self,
        connection: &service::Connection,
        message: &str,
    ) -> eyre::Result<std::result::Result<Checked, OfferError>> {
        let viewer = self.viewer.public();
        Ok(unchecked(connection, message)?.check(|key| *key == viewer, Some(&self.registration)))
    }

    /// Both sides after the service has answered the first try of this password.
    fn exchange(&self, password: &Password) -> eyre::Result<(viewer::Offer, PasswordExchange)> {
        let connection = self.connection()?;
        let sent = self.offer(&connection, Some(password))?;
        let request = request(self.check(&connection, sent.message())??)?;
        let exchange = request.answer(&mut PasswordTries::default(), Instant::now())?;
        Ok((sent, exchange))
    }
}

/// Both roles write what another implementation of the text writes, and understand it.
#[gtest]
fn the_password_is_proved_as_in_the_examples() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.password;
    let connection = examples.connection(&example.challenge)?;
    expect_that!(connection.message(), eq(&example.introduction));
    let sent = example.sent(&examples)?;
    expect_that!(sent.message(), eq(&example.offer));
    let exchange = example.exchange(&examples)?;
    expect_that!(exchange.message(), eq(&example.ke2));

    let sent = challenged(sent.read(&example.ke2)?)?.prove()?;
    expect_that!(sent.message(), eq(&example.ke3));
    let mut tries = PasswordTries::default();
    let offer = next(exchange.read(&mut tries, &example.ke3)?)?;
    expect_that!(offer.sdp(), eq(&example.viewer_sdp));
    expect_that!(offer.answer(&example.service_sdp), eq(&example.answer));
    let answer = answered(sent.read(&example.answer)?)?;
    let sdp = example.service_sdp.clone();
    expect_that!(answer.place, eq(&Place::Given { sdp }));

    // The registration comes back as it was, and suits the viewer with random numbers of the service too.
    let registration: PasswordRegistration = example.registration.parse()?;
    expect_that!(*registration.to_text(), eq(&example.registration));
    let exchange = example
        .request(&examples)?
        .answer(&mut tries, Instant::now())?;
    let sent = challenged(example.sent(&examples)?.read(exchange.message())?)?.prove()?;
    next(exchange.read(&mut tries, sent.message())?)?;
    Ok(())
}

/// The two answers that end a connection before the password was tried.
#[gtest]
fn the_refusals_are_those_of_the_examples() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.password;
    let registration: PasswordRegistration = example.registration.parse()?;

    // The viewer has no password.
    let without = &examples.password_required;
    let connection = examples.connection(&without.challenge)?;
    let computer = known(&without.introduction, examples.service()?.public())?;
    let sent = computer.offer(&examples.viewer()?, &without.viewer_sdp, None);
    expect_that!(sent.message(), eq(&without.offer));
    let refused = unchecked(&connection, &without.offer)?.check(|_| true, Some(&registration))?;
    let Checked::PasswordRequired(PasswordRequired { paired, message }) = refused else {
        return Err(eyre::eyre!("no password is required: {refused:?}"));
    };
    expect_that!(paired, none());
    expect_that!(message, eq(&without.answer));
    let answer = answered(sent.read(&message)?)?;
    expect_that!(answer.place, eq(&Place::PasswordRequired));

    // It has tried too often.
    let mut tries = PasswordTries::default();
    let now = Instant::now();
    for _ in 0..5 {
        example.request(&examples)?.answer(&mut tries, now)?;
    }
    let refused = example.request(&examples)?.answer(&mut tries, now);
    let message = refused.err().map(|early| early.message);
    expect_that!(message, some(eq(&example.retry_after)));
    let answer = answered(example.sent(&examples)?.read(&example.retry_after)?)?;
    let wait = Duration::from_secs(5);
    expect_that!(answer.place, eq(&Place::RetryAfter(wait)));

    // Each follows only the offer that it is an answer to.
    let sent = example.sent(&examples)?;
    let connection = examples.connection(&example.challenge)?;
    let offer = checked(&connection, sent.message(), |_| true)?;
    let required = offer.sign(&message::Answered {
        password_required: Some(true),
        ..message::Answered::default()
    });
    expect_that!(
        sent.read(&required),
        err(matches_pattern!(MessageError::Unclear))
    );
    Ok(())
}

/// The seconds to wait are a whole number from 1 to 300, for a viewer that tried.
#[gtest]
fn a_wait_has_its_bounds() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.password;
    let connection = examples.connection(&example.challenge)?;
    for (seconds, is_clear) in [(0, false), (1, true), (300, true), (301, false)] {
        let sent = example.sent(&examples)?;
        let offer = checked(&connection, sent.message(), |_| true)?;
        let answer = offer.sign(&message::Answered {
            retry_after: Some(seconds),
            ..message::Answered::default()
        });
        expect_that!(sent.read(&answer).is_ok(), eq(is_clear), "{seconds}");
    }

    let sent = examples.sent()?;
    let answer = examples.received()?.sign(&message::Answered {
        retry_after: Some(5),
        ..message::Answered::default()
    });
    expect_that!(
        sent.read(&answer),
        err(matches_pattern!(MessageError::Unclear))
    );
    Ok(())
}

/// The viewer learns of a wrong password from the computer's proof, and somebody who goes on without the
/// right one gets no offer through.
#[gtest]
fn a_wrong_password_ends_the_exchange() -> eyre::Result<()> {
    let office = Office::new()?;
    let (sent, exchange) = office.exchange(&Password::new("open says me")?)?;
    let challenge = challenged(sent.read(exchange.message())?)?;
    expect_that!(challenge.prove().err(), some(eq(viewer::WrongPassword)));

    // The proof of another exchange, with the right password
    let (sent, other) = office.exchange(&office.password)?;
    let sent = challenged(sent.read(other.message())?)?.prove()?;
    expect_that!(
        exchange.read(&mut PasswordTries::default(), sent.message()),
        err(matches_pattern!(PasswordExchangeError::NoProof))
    );
    Ok(())
}

/// Whatever somebody in between changes ends the exchange, for the viewer or for the service.
#[gtest]
fn a_changed_exchange_does_not_count() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.password;
    let registration: PasswordRegistration = example.registration.parse()?;

    // The introduction and the offer
    let connection = examples.connection(&example.challenge)?;
    for introduction in changed(&example.introduction) {
        let Ok(sent) = example.sent_after(&introduction, &examples) else {
            continue;
        };
        let offer = unchecked(&connection, sent.message())?;
        let refused = offer.check(|_| true, Some(&registration));
        expect_that!(refused, err(anything()), "{introduction}");
        expect_that!(sent.read(&example.ke2), err(anything()), "{introduction}");
    }
    for message in changed(&example.offer) {
        let Ok(offer) = unchecked(&connection, &message) else {
            continue;
        };
        let refused = offer.check(|_| true, Some(&registration));
        expect_that!(refused, err(anything()), "{message}");
    }

    // What proves that the computer has the password, and that the viewer does
    for message in changed(&example.ke2) {
        let read = example.sent(&examples)?.read(&message);
        expect_that!(counts(&read), eq(false), "{message}");
    }
    for message in changed(&example.ke3) {
        let exchange = example.exchange(&examples)?;
        let read = exchange.read(&mut PasswordTries::default(), &message);
        expect_that!(counts(&read), eq(false), "{message}");
    }
    Ok(())
}

/// A proof counts for one offer, also beside another one of the same viewer on the same connection.
#[gtest]
fn a_proof_counts_for_one_offer() -> eyre::Result<()> {
    let office = Office::new()?;
    let connection = office.connection()?;
    let mut tries = PasswordTries::default();
    let mut exchange = || -> eyre::Result<(viewer::Offer, PasswordExchange)> {
        let sent = office.offer(&connection, Some(&office.password))?;
        let request = request(office.check(&connection, sent.message())??)?;
        Ok((sent, request.answer(&mut tries, Instant::now())?))
    };
    let (first, with_first) = exchange()?;
    let (second, with_second) = exchange()?;
    expect_that!(
        second.read(with_first.message()),
        err(matches_pattern!(MessageError::Signature))
    );
    let sent = challenged(first.read(with_first.message())?)?.prove()?;
    expect_that!(
        with_second.read(&mut tries, sent.message()),
        err(matches_pattern!(PasswordExchangeError::NoProof))
    );
    expect_that!(
        counts(&with_first.read(&mut tries, sent.message())),
        eq(true)
    );
    Ok(())
}

/// A known message at the place of another one ends the connection, whoever reads it.
#[gtest]
fn each_message_of_the_password_has_its_place() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.password;
    let pairing = &examples.pairing;
    let connection = examples.connection(&example.challenge)?;

    // The two of the password, before an offer and in a pairing
    for message in [&example.ke2, &example.ke3] {
        expect_that!(introduced(message), err(anything()));
        expect_that!(
            connection.clone().read(message),
            err(matches_pattern!(MessageError::Order))
        );
        expect_that!(
            pairing.viewer(&pairing.introduction)?.read(message),
            err(matches_pattern!(viewer::PairError::Message(
                matches_pattern!(MessageError::Order)
            )))
        );
        let mut open = pairing.open()?;
        let exchange = pairing.exchange(&connection, &open)?;
        expect_that!(
            exchange.read(&mut open, message),
            err(matches_pattern!(service::PairError::Message(
                matches_pattern!(MessageError::Order)
            )))
        );
        // The viewer has said that it has no password.
        expect_that!(
            examples.sent()?.read(message),
            err(matches_pattern!(MessageError::Order))
        );
    }

    // The service waits for the proof alone.
    for message in [&example.offer, &example.answer, &pairing.ke1, &pairing.ke3] {
        let exchange = example.exchange(&examples)?;
        expect_that!(
            exchange.read(&mut PasswordTries::default(), message),
            err(matches_pattern!(PasswordExchangeError::Message(
                matches_pattern!(MessageError::Order)
            )))
        );
    }

    // After its proof, the viewer waits for who has the place.
    let proved = || -> eyre::Result<viewer::Offer> {
        Ok(challenged(example.sent(&examples)?.read(&example.ke2)?)?.prove()?)
    };
    expect_that!(
        proved()?.read(&example.ke2),
        err(matches_pattern!(MessageError::Order))
    );
    expect_that!(
        proved()?.read(&example.retry_after),
        err(matches_pattern!(MessageError::Unclear))
    );
    Ok(())
}

/// A viewer that nobody knows hears nothing of a password, and one that cannot send it is told to update.
#[gtest]
fn only_a_known_viewer_hears_of_the_password() -> eyre::Result<()> {
    let examples = Examples::read()?;
    let example = &examples.password;
    let registration = example.registration.parse()?;
    let connection = examples.connection(&example.challenge)?;
    let refused = unchecked(&connection, &example.offer)?.check(|_| false, Some(&registration));
    expect_that!(refused, err(matches_pattern!(OfferError::NotKnown)));

    let connection = examples.connection(&examples.occupied.challenge)?;
    let refused =
        unchecked(&connection, &examples.occupied.offer)?.check(|_| true, Some(&registration));
    expect_that!(
        refused,
        err(displays_as(eq(
            "This computer asks for a password. Update jetkvm-desktop to connect"
        )))
    );
    Ok(())
}

/// A code pairs on a computer with a password as well, and gives no access.
#[gtest]
fn a_code_does_not_replace_the_password() -> eyre::Result<()> {
    let registration = PasswordRegistration::new(&Password::new("open sesame")?);
    let code = Code::random();
    let laptop = KeyPair::generate();
    let paired = || -> eyre::Result<(viewer::Computer, service::Proven)> {
        let mut open = OpenCode::new(&code);
        let attempt = Attempt::with_viewer(&laptop, &code)?;
        let exchange = open.answer(attempt.request()?)?;
        let proof = attempt.proof(&exchange)?;
        let proven = next(exchange.read(&mut open, &proof.message)?)?;
        Ok((proof.computer, proven))
    };

    let (computer, proven) = paired()?;
    let sent = computer.offer(&laptop, "sdp", None);
    let checked = next(proven.read(sent.message(), Some(&registration))?)?;
    let Checked::PasswordRequired(PasswordRequired {
        paired: viewer,
        message,
    }) = checked
    else {
        return Err(eyre::eyre!("no password is required: {checked:?}"));
    };
    expect_that!(viewer.map(|viewer| viewer.key()), some(eq(laptop.public())));
    let answer = answered(sent.read(&message)?)?;
    expect_that!(answer.paired, some(anything()));
    expect_that!(answer.place, eq(&Place::PasswordRequired));

    // One from before there were passwords, and one that tries the password here
    let offered = |password| message::Offered {
        sdp: "sdp".into(),
        take_over: None,
        if_free: false,
        password,
    };
    let (computer, proven) = paired()?;
    let sent = computer.sign(&laptop, &offered(None), PasswordProof::NoPassword);
    expect_that!(
        proven.read(sent.message(), Some(&registration)),
        err(matches_pattern!(OfferError::Outdated))
    );
    let message = Some(Examples::read()?.password.ke1);
    let password = Some(message::OfferedPassword { message });
    let (computer, proven) = paired()?;
    let sent = computer.sign(&laptop, &offered(password), PasswordProof::NoPassword);
    expect_that!(
        proven.read(sent.message(), Some(&registration)),
        err(matches_pattern!(OfferError::Message(matches_pattern!(
            MessageError::Order
        ))))
    );
    Ok(())
}

/// A password is taken as it is, within its limits, and a broken registration is refused.
#[gtest]
fn a_password_and_its_registration_have_their_form() -> eyre::Result<()> {
    for text in [" ", "ü\n", &"x".repeat(1024)] {
        expect_that!(Password::new(text), ok(anything()), "{text:?}");
    }
    for text in ["", &"x".repeat(1025), &"ü".repeat(513)] {
        expect_that!(Password::new(text), err(anything()), "{text:?}");
    }

    let whole = Examples::read()?.password.registration;
    let bytes = BASE64.decode(&whole)?;
    let longer = [bytes.as_slice(), &[0]].concat();
    for text in [
        String::new(),
        format!("{whole}\n"),
        BASE64.encode(&bytes[..319]),
        BASE64.encode(longer),
        BASE64.encode([0xff; 320]),
    ] {
        let refused = text.parse::<PasswordRegistration>();
        expect_that!(refused, err(anything()), "{text}");
    }
    Ok(())
}

/// No log shows the password, or what it can be guessed with.
#[gtest]
fn a_password_is_never_shown() -> eyre::Result<()> {
    let office = Office::new()?;
    let connection = office.connection()?;
    let sent = office.offer(&connection, Some(&office.password))?;
    let sent_text = format!("{sent:?}");
    let request = request(office.check(&connection, sent.message())??)?;
    let request_text = format!("{request:?}");
    let exchange = request.answer(&mut PasswordTries::default(), Instant::now())?;
    let exchange_text = format!("{exchange:?}");
    let challenge = challenged(sent.read(exchange.message())?)?;
    let registration = office.registration.to_text();
    for shown in [
        format!("{:?} {:?}", office.password, office.registration),
        sent_text,
        request_text,
        exchange_text,
        format!("{challenge:?}"),
    ] {
        expect_that!(shown, not(contains_substring("open sesame")));
        expect_that!(shown, not(contains_substring(&registration[..20])));
    }
    Ok(())
}
