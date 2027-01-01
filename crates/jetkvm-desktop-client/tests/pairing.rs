//! What a viewer and a computer make of each other's keys, with a stand-in for the computer.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt as _, StreamExt as _};
use googletest::prelude::*;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::auth;
use jetkvm_desktop_client::pairing::{Code, KeyPair, Name};
use jetkvm_desktop_client::session::{
    Acquaintance, Cipher, CloseReason, ConnectError, Destination, Expected, PairError, PairOptions,
    PairedAt, Session, SessionEvent, SessionOptions, VideoCodecs, pair,
};
use jetkvm_desktop_device::{Computer, Device, DeviceOptions};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::{self, protocol::CloseFrame};

type Events = UnboundedReceiver<SessionEvent>;

/// A viewer that knows no computer yet.
fn viewer() -> Acquaintance {
    Acquaintance {
        own: Some(Arc::new(KeyPair::generate())),
        ..Acquaintance::default()
    }
}

fn options(destination: Destination, acquaintance: &Acquaintance) -> SessionOptions {
    SessionOptions {
        destination,
        acquaintance: acquaintance.clone(),
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        // A computer that sends video is given up after two seconds without a word, which this process can stand
        // still for too.
        video_from_computer: None,
        cipher: Cipher::default(),
        login: None,
        statistics: false,
        tap: None,
    }
}

async fn connect(
    mut options: SessionOptions,
) -> std::result::Result<(Session, Events), ConnectError> {
    let (video, _) = std::sync::mpsc::sync_channel(1);
    Session::connect(&mut options, video, None).await
}

/// Starts OS Services on a computer.
async fn start(computer: Computer) -> googletest::Result<Device> {
    let options = DeviceOptions {
        computer: Some(computer),
        ..DeviceOptions::default()
    };
    Ok(Device::start(options).await?)
}

fn address_of(device: &Device) -> googletest::Result<DeviceAddress> {
    Ok(device.address().to_string().parse()?)
}

async fn pair_with(
    addresses: &[DeviceAddress],
    viewer: &Acquaintance,
    code: &Code,
) -> googletest::Result<std::result::Result<PairedAt, PairError>> {
    let options = PairOptions {
        addresses,
        known: None,
        code,
        own: viewer.own.as_ref().or_fail()?,
        name: &Name::new("laptop")?,
    };
    Ok(pair(options).await)
}

async fn closed(events: &mut Events) -> googletest::Result<CloseReason> {
    let reason = async {
        loop {
            if let SessionEvent::Closed(reason) = events.recv().await.or_fail()? {
                return Ok(reason);
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), reason).await?
}

/// A code makes the two known to each other, after which each connection goes without one.
#[gtest]
#[tokio::test]
async fn a_code_pairs_once() -> googletest::Result<()> {
    let code = Code::random();
    let device = start(Computer {
        viewers: Some(HashMap::new()),
        code: Some(code.clone()),
        ..Computer::default()
    })
    .await?;
    let address = address_of(&device)?;
    let mut viewer = viewer();

    // Strangers to each other
    let refused = connect(options(Destination::any(address.clone()), &viewer)).await;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::NotPaired))
    );

    let paired = pair_with(std::slice::from_ref(&address), &viewer, &code).await??;
    expect_that!(paired.address, eq(&address));
    let paired = paired.computer;
    expect_that!(Some(paired.key()), eq(device.key()));
    expect_that!(paired.name().as_str(), eq("office"));

    // By an address that was typed, and by the key that the computer has to have
    viewer.known.push(paired.key());
    for expected in [
        Expected::Any,
        Expected::Computer(None),
        Expected::Computer(Some(paired.key())),
    ] {
        let destination = Destination {
            addresses: vec![address.clone()],
            expected,
        };
        let (session, _events) = connect(options(destination, &viewer)).await?;
        expect_that!(session.computer(), some(eq(paired.key())));
        let version = session.os_services_version();
        expect_that!(version, some(eq(env!("CARGO_PKG_VERSION"))));
    }

    // The code is used.
    let again = pair_with(&[address], &self::viewer(), &code).await?;
    expect_that!(again.err(), some(matches_pattern!(PairError::NoCode)));
    Ok(())
}

/// A wrong code and a computer that shows none are told apart, and neither pairs.
#[gtest]
#[tokio::test]
async fn a_wrong_code_does_not_pair() -> googletest::Result<()> {
    let code = Code::random();
    let wrong = loop {
        let other = Code::random();
        if other.as_str() != code.as_str() {
            break other;
        }
    };
    let shows = start(Computer {
        code: Some(code.clone()),
        ..Computer::default()
    })
    .await?;
    let shows_none = start(Computer::default()).await?;
    let jetkvm = Device::start(DeviceOptions::default()).await?;

    let refused = pair_with(&[address_of(&shows)?], &viewer(), &wrong).await?;
    expect_that!(
        refused.err(),
        some(matches_pattern!(PairError::WrongCode { .. }))
    );
    let refused = pair_with(&[address_of(&shows_none)?], &viewer(), &code).await?;
    expect_that!(refused.err(), some(matches_pattern!(PairError::NoCode)));
    let refused = pair_with(&[address_of(&jetkvm)?], &viewer(), &code).await?;
    expect_that!(
        refused.err(),
        some(matches_pattern!(PairError::Connect(matches_pattern!(
            ConnectError::NoComputer
        ))))
    );
    Ok(())
}

/// A computer that forgot the viewer says so, and one with another key is not connected to, whatever it
/// is.
#[gtest]
#[tokio::test]
async fn both_have_to_know_the_other() -> googletest::Result<()> {
    let device = start(Computer {
        viewers: Some(HashMap::new()),
        ..Computer::default()
    })
    .await?;
    let mut viewer = viewer();
    let to = |device: &Device, expected| -> googletest::Result<_> {
        Ok(Destination {
            addresses: vec![address_of(device)?],
            expected,
        })
    };
    let expected = Expected::Computer(device.key());
    let refused = connect(options(to(&device, expected)?, &viewer)).await;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::Ended(eq(
            &CloseReason::NotKnown
        ))))
    );

    // Another computer, also one that this viewer knows, and a JetKVM with and without a password
    let another = start(Computer::default()).await?;
    viewer.known.extend(another.key());
    let jetkvm = Device::start(DeviceOptions::default()).await?;
    let locked = Device::start(DeviceOptions {
        password: Some("open sesame".into()),
        ..DeviceOptions::default()
    })
    .await?;
    for device in [&another, &jetkvm, &locked] {
        let refused = connect(options(to(device, expected)?, &viewer)).await;
        expect_that!(
            refused.err(),
            some(matches_pattern!(ConnectError::AnotherKey))
        );
    }

    // What the user says is there has to be there.
    let refused = connect(options(to(&another, Expected::JetKvm)?, &viewer)).await;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::NoJetKvm))
    );
    let refused = connect(options(to(&locked, Expected::Computer(None))?, &viewer)).await;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::NoComputer))
    );
    Ok(())
}

/// A login never goes to where a computer has to be, although it is the one of the device there.
#[gtest]
#[tokio::test]
async fn a_computer_is_sent_no_login() -> googletest::Result<()> {
    let device = Device::start(DeviceOptions {
        password: Some("open sesame".into()),
        ..DeviceOptions::default()
    })
    .await?;
    let address = address_of(&device)?;
    let asked = connect(options(Destination::any(address.clone()), &viewer())).await;
    let Err(ConnectError::PasswordRequired { device: asking }) = asked else {
        return fail!("expected to be asked for the password");
    };
    let login = auth::login(&asking, "open sesame").await?;
    let to = |expected| SessionOptions {
        login: Some(login.clone()),
        ..options(
            Destination {
                addresses: vec![address.clone()],
                expected,
            },
            &viewer(),
        )
    };
    expect_that!(
        connect(to(Expected::Computer(None))).await.err(),
        some(matches_pattern!(ConnectError::NoComputer))
    );
    connect(to(Expected::Any)).await?;
    Ok(())
}

/// Whoever is connected stays until another viewer names them, and then hears who that was.
#[gtest]
#[tokio::test]
async fn a_viewer_is_replaced_only_by_name() -> googletest::Result<()> {
    let code = Code::random();
    let (mut laptop, mut tablet) = (viewer(), viewer());
    let names = [(&laptop, "laptop"), (&tablet, "tablet")];
    let names = names.map(|(viewer, name)| {
        let own = viewer.own.as_ref().or_fail()?;
        googletest::Result::Ok((own.public(), Name::new(name)?))
    });
    let device = start(Computer {
        viewers: Some(names.into_iter().collect::<googletest::Result<_>>()?),
        code: Some(code.clone()),
        ..Computer::default()
    })
    .await?;
    for viewer in [&mut laptop, &mut tablet] {
        viewer.known.extend(device.key());
    }
    let destination = Destination::any(address_of(&device)?);
    let (_session, mut events) = connect(options(destination.clone(), &laptop)).await?;

    let refused = connect(options(destination.clone(), &tablet)).await;
    let Err(ConnectError::Occupied(by)) = refused else {
        return fail!("expected to hear who is connected");
    };
    expect_that!(by.name().as_str(), eq("laptop"));

    // Pairing is complete although the place is taken, and takes it from nobody.
    let paired = pair_with(&destination.addresses, &viewer(), &code).await?;
    expect_that!(paired, ok(anything()));
    expect_that!(
        events.try_recv().ok(),
        not(some(matches_pattern!(SessionEvent::Closed(_))))
    );

    tablet.take_over = Some(by);
    let _taken = connect(options(destination, &tablet)).await?;
    let by = Some(Name::new("tablet")?);
    expect_that!(
        closed(&mut events).await?,
        eq(&CloseReason::TakenOver { by })
    );
    Ok(())
}

/// The consent to replace somebody is good for one offer, also when its answer gets lost and the computer has
/// another address.
#[gtest]
#[tokio::test]
async fn somebody_who_came_back_is_not_replaced_again() -> googletest::Result<()> {
    let (mut laptop, mut tablet) = (viewer(), viewer());
    let names = [(&laptop, "laptop"), (&tablet, "tablet")];
    let names = names.map(|(viewer, name)| {
        let own = viewer.own.as_ref().or_fail()?;
        googletest::Result::Ok((own.public(), Name::new(name)?))
    });
    let device = start(Computer {
        viewers: Some(names.into_iter().collect::<googletest::Result<_>>()?),
        ..Computer::default()
    })
    .await?;
    for viewer in [&mut laptop, &mut tablet] {
        viewer.known.extend(device.key());
    }
    let destination = Destination::any(address_of(&device)?);
    let (_session, mut events) = connect(options(destination.clone(), &laptop)).await?;
    let place = async |viewer: &Acquaintance| {
        let refused = connect(options(destination.clone(), viewer)).await;
        let by = match refused {
            Err(ConnectError::Occupied(by)) => Some(by),
            _ => None,
        };
        by.or_fail()
    };

    // The tablet replaces the laptop at the first address, and does not hear of it.
    tablet.take_over = Some(place(&tablet).await?);
    let (relay, cut) = relay(&device).await?;
    let (later, answers) = held_back(&device).await?;
    let both = Destination {
        addresses: vec![relay, later],
        expected: Expected::Computer(device.key()),
    };
    let takes = tokio::spawn(connect(options(both, &tablet)));
    let replaced = closed(&mut events).await?;
    expect_that!(replaced, matches_pattern!(CloseReason::TakenOver { .. }));

    // The laptop takes its place back before the tablet gets to the second one.
    laptop.take_over = Some(place(&laptop).await?);
    let (_session, mut events) = connect(options(destination.clone(), &laptop)).await?;
    cut.send(()).ok();
    answers.send(()).ok();
    let refused = takes.await?;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::Occupied(_)))
    );
    expect_that!(
        events.try_recv().ok(),
        not(some(matches_pattern!(SessionEvent::Closed(_))))
    );
    Ok(())
}

/// Starts something that hands one offer to `device` and never the answer back, until it is told to go.
async fn relay(device: &Device) -> googletest::Result<(DeviceAddress, oneshot::Sender<()>)> {
    let url = format!("ws://{}/webrtc/signaling/client", device.address());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?.to_string().parse()?;
    let (cut, is_cut) = oneshot::channel();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut viewer = tokio_tungstenite::accept_async(stream).await?;
        let (mut computer, _) = tokio_tungstenite::connect_async(url).await?;
        if let Some(first) = computer.next().await {
            viewer.send(first?).await?;
        }
        if let Some(offer) = viewer.next().await {
            computer.send(offer?).await?;
        }
        is_cut.await.ok();
        Ok::<_, tungstenite::Error>(())
    });
    Ok((address, cut))
}

/// Where any known computer would do, the first that answers is meant, and no other stands in for it.
#[gtest]
#[tokio::test]
async fn the_first_known_computer_is_the_one() -> googletest::Result<()> {
    let forgetful = start(Computer::default()).await?;
    let other = start(Computer::default()).await?;
    let mut viewer = viewer();
    let known = [forgetful.key(), other.key()];
    viewer.known.extend(known.into_iter().flatten());
    for expected in [Expected::Any, Expected::Computer(None)] {
        let (at_forgetful, mut heard) = turning_away(&forgetful).await?;
        let (at_other, answers) = held_back(&other).await?;
        let destination = Destination {
            addresses: vec![at_forgetful, at_other],
            expected,
        };
        let (video, _) = std::sync::mpsc::sync_channel(1);
        let mut options = options(destination, &viewer);
        let (refused, ()) = tokio::join!(Session::connect(&mut options, video, None), async move {
            heard.recv().await;
            answers.send(()).ok();
        });
        let expected = Expected::Computer(forgetful.key());
        expect_that!(options.destination.expected, eq(expected));
        expect_that!(
            refused.err().or_fail()?,
            matches_pattern!(ConnectError::Ended(eq(&CloseReason::NotKnown)))
        );
    }
    Ok(())
}

/// What a stranger says before a known computer answers is over with that: a failure is then the known
/// one's.
#[gtest]
#[tokio::test]
async fn a_stranger_does_not_speak_for_a_known_computer() -> googletest::Result<()> {
    let stranger = start(Computer::default()).await?;
    let forgetful = start(Computer {
        viewers: Some(HashMap::new()),
        ..Computer::default()
    })
    .await?;
    let mut viewer = viewer();
    viewer.known.extend(forgetful.key());
    let (at_stranger, mut heard) = turning_away(&stranger).await?;
    let (at_forgetful, answers) = held_back(&forgetful).await?;
    let destination = Destination {
        addresses: vec![at_stranger, at_forgetful],
        expected: Expected::Computer(None),
    };
    let mut options = options(destination, &viewer);
    let (video, _) = std::sync::mpsc::sync_channel(1);
    let (refused, ()) = tokio::join!(Session::connect(&mut options, video, None), async {
        heard.recv().await;
        answers.send(()).ok();
    });
    expect_that!(
        refused.err().or_fail()?,
        matches_pattern!(ConnectError::Ended(eq(&CloseReason::NotKnown)))
    );
    let expected = Expected::Computer(forgetful.key());
    expect_that!(options.destination.expected, eq(expected));
    Ok(())
}

/// Who only says that they have the key gets neither the viewer nor the last word.
#[gtest]
#[tokio::test]
async fn who_cannot_prove_a_key_is_passed_over() -> googletest::Result<()> {
    let code = Code::random();
    let office = start(Computer {
        code: Some(code.clone()),
        ..Computer::default()
    })
    .await?;
    let (liar, mut heard) = turning_away(&office).await?;
    let mut viewer = viewer();

    let (at_office, answers) = held_back(&office).await?;
    let addresses = [liar.clone(), at_office.clone()];
    let (paired, was_heard) = tokio::join!(pair_with(&addresses, &viewer, &code), async {
        let was_heard = heard.recv().await.is_some();
        answers.send(()).ok();
        was_heard
    });
    expect_that!(was_heard, eq(true));
    let paired = paired??;
    expect_that!(paired.address, eq(&at_office));
    expect_that!(Some(paired.computer.key()), eq(office.key()));

    viewer.known.extend(office.key());
    while heard.try_recv().is_ok() {}
    let (at_office, answers) = held_back(&office).await?;
    let destination = Destination {
        addresses: vec![liar, at_office.clone()],
        expected: Expected::Computer(office.key()),
    };
    let mut options = options(destination, &viewer);
    let (video, _) = std::sync::mpsc::sync_channel(1);
    let (connected, was_heard) = tokio::join!(Session::connect(&mut options, video, None), async {
        let was_heard = heard.recv().await.is_some();
        answers.send(()).ok();
        was_heard
    });
    expect_that!(was_heard, eq(true));
    let (session, _events) = connected?;
    expect_that!(session.computer(), eq(office.key()));
    expect_that!(options.acquaintance.proved_at, some(eq(&at_office)));
    Ok(())
}

/// Starts something that says what `device` says of itself, and turns every viewer away after that.
///
/// Returns its address, and what tells of each viewer that has made an offer or left.
async fn turning_away(
    device: &Device,
) -> googletest::Result<(DeviceAddress, UnboundedReceiver<()>)> {
    let url = format!("ws://{}/webrtc/signaling/client", device.address());
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await?;
    let first = socket.next().await.or_fail()??;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?.to_string().parse()?;
    let (tell, heard) = unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mut socket = tokio_tungstenite::accept_async(stream).await?;
            socket.send(first.clone()).await?;
            socket.next().await;
            tell.send(()).ok();
            let frame = CloseFrame {
                code: 4401.into(),
                reason: "".into(),
            };
            socket.close(Some(frame)).await?;
        }
        Ok::<_, tungstenite::Error>(())
    });
    Ok((address, heard))
}

/// Starts something that takes one connection and passes it on to `device` once it is told to, so that
/// another device answers before this one on any computer.
async fn held_back(device: &Device) -> googletest::Result<(DeviceAddress, oneshot::Sender<()>)> {
    let device = device.address();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?.to_string().parse()?;
    let (answers, is_to_answer) = oneshot::channel();
    tokio::spawn(async move {
        let (mut viewer, _) = listener.accept().await?;
        if is_to_answer.await.is_ok() {
            let mut device = TcpStream::connect(device).await?;
            tokio::io::copy_bidirectional(&mut viewer, &mut device).await?;
        }
        std::io::Result::Ok(())
    });
    Ok((address, answers))
}

/// Of several addresses, the first where the right computer answers counts.
#[gtest]
#[tokio::test]
async fn addresses_are_tried_in_order() -> googletest::Result<()> {
    // The port is taken, so no other test gets it, and refuses every connection.
    let unused = TcpSocket::new_v4()?;
    unused.bind("127.0.0.1:0".parse()?)?;
    let nobody: DeviceAddress = unused.local_addr()?.to_string().parse()?;
    let (first, second) = (
        start(Computer::default()).await?,
        start(Computer::default()).await?,
    );
    let mut viewer = viewer();
    viewer
        .known
        .extend([first.key(), second.key()].into_iter().flatten());
    let to = |addresses: [&DeviceAddress; 3], expected| Destination {
        addresses: addresses.map(DeviceAddress::clone).into(),
        expected,
    };
    let (at_first, at_second) = (address_of(&first)?, address_of(&second)?);
    let (later, _answers) = held_back(&second).await?;
    let addresses = [&nobody, &at_first, &later];
    let (session, _events) = connect(options(to(addresses, Expected::Any), &viewer)).await?;
    expect_that!(session.computer(), eq(first.key()));

    // Somebody else has the first one now, or a JetKVM.
    let expected = Expected::Computer(second.key());
    let jetkvm = Device::start(DeviceOptions::default()).await?;
    for other in [&first, &jetkvm] {
        let (other, mut heard) = turning_away(other).await?;
        let (later, answers) = held_back(&second).await?;
        let to = to([&nobody, &other, &later], expected);
        let (connected, ()) = tokio::join!(connect(options(to, &viewer)), async move {
            heard.recv().await;
            answers.send(()).ok();
        });
        let (session, _events) = connected?;
        expect_that!(session.computer(), eq(second.key()));
        expect_that!(session.passed_over(), elements_are![eq(&other)]);
    }

    // Something that never answers, as an address of another network, has a head start and holds up nothing.
    let silent = TcpListener::bind("127.0.0.1:0").await?;
    let silent: DeviceAddress = silent.local_addr()?.to_string().parse()?;
    let to_silent = to([&silent, &silent, &at_second], expected);
    let connected = connect(options(to_silent, &viewer));
    let begun = Instant::now();
    let (session, _events) = tokio::time::timeout(Duration::from_secs(5), connected).await??;
    expect_that!(session.computer(), eq(second.key()));
    expect_that!(begun.elapsed(), ge(2 * Duration::from_millis(250)));

    // It is nowhere, and that somebody else answers says more than that nobody does.
    let refused = connect(options(
        to([&nobody, &at_first, &nobody], expected),
        &viewer,
    ))
    .await;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::AnotherKey))
    );

    let missing = connect(options(to([&nobody; 3], expected), &viewer)).await;
    expect_that!(
        missing.err(),
        some(matches_pattern!(ConnectError::Connect(_)))
    );
    Ok(())
}
