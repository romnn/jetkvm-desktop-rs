//! Whole sessions with a stand-in for the device.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::{SinkExt as _, StreamExt as _};
use googletest::prelude::*;
use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::audio::UsbIdentity;
use jetkvm_desktop_client::auth::{self, Login, LoginError, Refusal};
use jetkvm_desktop_client::discovery::{Kind, identify};
use jetkvm_desktop_client::display::{self, GuestDisplay};
use jetkvm_desktop_client::guest::{
    ClipboardStatus, FileDropError, FileOutcome, Progress, Terminal, TerminalOutput, clipboard_get,
    clipboard_set, drop_file,
};
use jetkvm_desktop_client::hid::{ClientMessage, KeyUsage, MediaKey};
use jetkvm_desktop_client::microphone::{self, Offer, Voice, VoiceCodec, VoicePacket};
use jetkvm_desktop_client::numbers;
use jetkvm_desktop_client::pairing::service::PasswordRegistration;
use jetkvm_desktop_client::pairing::{Code, KeyPair, MessageError, Name, Password};
use jetkvm_desktop_client::pointer::{self, Look, Shape};
use jetkvm_desktop_client::rpc::RpcError;
use jetkvm_desktop_client::session::{
    Acquaintance, Audio, CallError, Cipher, CloseReason, ConnectError, Destination, EncodedFrame,
    PairOptions, Session, SessionEvent, SessionOptions, VideoCodecs, pair,
};
use jetkvm_desktop_client::state::GuestInput;
use jetkvm_desktop_device::{
    Call, Computer, Device, DeviceOptions, Event, FILE_CHANNEL, HidInput, VideoFrame, Viewer,
};
use nanoaudio_g722::G722Encoder;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

/// How long a step of a test may take before it counts as failed.
///
/// It only ends a test that hangs, as a busy computer can take many seconds to hash a password.
const STEP_LIMIT: Duration = Duration::from_secs(60);

fn session_options(
    acquaintance: Acquaintance,
    address: &DeviceAddress,
    login: Option<Login>,
) -> SessionOptions {
    SessionOptions {
        destination: Destination::any(address.clone()),
        acquaintance,
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        video_from_computer: None,
        cipher: Cipher::default(),
        login,
        statistics: false,
        tap: None,
    }
}

/// The client's side of a session.
struct Client {
    session: Session,
    events: UnboundedReceiver<SessionEvent>,
    video: Receiver<EncodedFrame>,
}

impl Client {
    async fn connect(
        address: &DeviceAddress,
        login: Option<Login>,
    ) -> std::result::Result<Self, ConnectError> {
        Self::connect_as(Acquaintance::default(), address, login).await
    }

    async fn connect_as(
        acquaintance: Acquaintance,
        address: &DeviceAddress,
        login: Option<Login>,
    ) -> std::result::Result<Self, ConnectError> {
        Self::connect_with(&mut session_options(acquaintance, address, login)).await
    }

    async fn connect_with(options: &mut SessionOptions) -> std::result::Result<Self, ConnectError> {
        let (frames, video) = std::sync::mpsc::sync_channel(8);
        // The stand-in sends no sound, but takes the user's voice on the same line.
        let (sound, _) = std::sync::mpsc::sync_channel(1);
        let (session, events) = Session::connect(options, frames, Some(Audio::Both(sound))).await?;
        Ok(Self {
            session,
            events,
            video,
        })
    }

    /// Waits until input reaches the device.
    async fn ready(&mut self) -> googletest::Result<()> {
        loop {
            if matches!(
                within(self.events.recv()).await?.or_fail()?,
                SessionEvent::InputReady
            ) {
                return Ok(());
            }
        }
    }

    /// Waits for the reason the session ended for.
    async fn closed(&mut self) -> googletest::Result<CloseReason> {
        loop {
            if let SessionEvent::Closed(reason) = within(self.events.recv()).await?.or_fail()? {
                return Ok(reason);
            }
        }
    }

    fn key(&self, key: u8, pressed: bool) {
        self.session.send_hid(ClientMessage::Keypress {
            key: KeyUsage(key),
            pressed,
        });
    }
}

async fn within<T>(step: impl Future<Output = T>) -> googletest::Result<T> {
    Ok(tokio::time::timeout(STEP_LIMIT, step).await?)
}

/// Starts a session with `device` and returns both sides of it, ready for input.
async fn session(device: &mut Device) -> googletest::Result<(Client, Viewer)> {
    let mut options = options_for(device, None)?;
    session_with(device, &mut options).await
}

/// The same with these `options`.
async fn session_with(
    device: &mut Device,
    options: &mut SessionOptions,
) -> googletest::Result<(Client, Viewer)> {
    let mut client = Client::connect_with(options).await?;
    let mut viewer = within(device.accept()).await?.or_fail()?;
    client.ready().await?;
    assert_that!(
        within(viewer.next()).await?,
        some(matches_pattern!(Event::Ready))
    );
    Ok((client, viewer))
}

/// Waits for the next input other than a keep-alive.
async fn input(viewer: &mut Viewer) -> googletest::Result<HidInput> {
    within(async {
        loop {
            match viewer.next().await.or_fail()? {
                Event::Input(HidInput::KeepAlive) => {}
                Event::Input(input) => return Ok(input),
                other => fail!("expected input and got {other:?}")?,
            }
        }
    })
    .await?
}

/// Has the device say that it holds `keys`, and waits until the client has heard it.
///
/// A key that the device does not hold half a second after its press is pressed again.
async fn hold(client: &Client, viewer: &Viewer, keys: &[u8]) -> googletest::Result<()> {
    viewer.keys_down(0, keys);
    // What is sent after that arrives after it.
    viewer.notify("videoInputState", &json!({"ready": true}));
    let mut states = client.session.device_state();
    within(states.wait_for(|state| state.video.ready)).await??;
    Ok(())
}

/// Returns the input other than keep-alives until the viewer left.
async fn rest(viewer: &mut Viewer) -> googletest::Result<Vec<HidInput>> {
    let mut inputs = Vec::new();
    while let Some(event) = within(viewer.next()).await? {
        match event {
            Event::Input(HidInput::KeepAlive) => {}
            Event::Input(input) => inputs.push(input),
            other => fail!("expected input and got {other:?}")?,
        }
    }
    Ok(inputs)
}

const NOTHING_HELD: HidInput = HidInput::Keyboard {
    modifiers: 0,
    keys: Vec::new(),
};

/// A device lets go of a held key when it hears nothing for a moment, as during a stall.
/// Only that key is pressed again, and leaving releases both.
#[gtest]
#[tokio::test]
async fn a_key_the_device_let_go_of_is_pressed_again() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    // The window that holds the keys never stands still.
    assert_that!(client.session.confirm_keys(unhurried()), none());
    let [held, lost] = [0x04, 0x05];
    hold(&client, &viewer, &[held, lost]).await?;
    for key in [held, lost] {
        client.key(key, true);
        assert_that!(
            input(&mut viewer).await?,
            eq(&HidInput::Key { key, pressed: true })
        );
    }

    viewer.keys_down(0, &[held]);
    assert_that!(
        input(&mut viewer).await?,
        eq(&HidInput::Key {
            key: lost,
            pressed: true
        })
    );

    client.session.close();
    let rest = rest(&mut viewer).await?;
    let (last, before) = rest.split_last().or_fail()?;
    expect_that!(last, eq(&NOTHING_HELD));
    // Until the device says that it holds the lost key, that is pressed once more, and the other one never.
    let again = HidInput::Key {
        key: lost,
        pressed: true,
    };
    expect_that!(before, each(eq(&again)));
    Ok(())
}

/// While the window stands still and says nothing, the device lets go of a key by itself, and gets it
/// again when the window is back and the key still down.
#[gtest]
#[tokio::test]
async fn a_window_that_stands_still_holds_no_key() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let key = 0x04;
    let [down, up] = [true, false].map(|pressed| HidInput::Key { key, pressed });
    hold(&client, &viewer, &[key]).await?;
    client.key(key, true);
    assert_that!(input(&mut viewer).await?, eq(&down));
    assert_that!(input(&mut viewer).await?, eq(&up));

    let asks_again = client.session.confirm_keys(unhurried());
    assert_that!(asks_again, some(anything()));
    assert_that!(input(&mut viewer).await?, eq(&down));
    client.key(key, false);
    assert_that!(input(&mut viewer).await?, eq(&up));
    Ok(())
}

/// A second viewer ends the first one's session, which lets go of its keys before it leaves.
#[gtest]
#[tokio::test]
async fn a_second_viewer_takes_over() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (mut first, mut first_viewer) = session(&mut device).await?;
    // Shift, which stays down although no window confirms it, however long this takes
    first.key(0xe1, true);
    input(&mut first_viewer).await?;

    let (second, mut second_viewer) = session(&mut device).await?;
    assert_that!(
        first.closed().await?,
        eq(&CloseReason::TakenOver { by: None })
    );
    assert_that!(
        rest(&mut first_viewer).await?,
        elements_are![eq(&NOTHING_HELD)]
    );

    second.key(0x05, true);
    assert_that!(
        input(&mut second_viewer).await?,
        eq(&HidInput::Key {
            key: 0x05,
            pressed: true
        })
    );
    Ok(())
}

/// A device that cannot go on says why, on one line, and one that says nothing leaves no words of a
/// library.
#[gtest]
#[tokio::test]
async fn a_device_says_why_it_ends_the_session() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let lost = "the connection was lost";
    for (reason, expected) in [
        ("the screen is\r\n  gone\u{1b}", "the screen is gone"),
        ("\t", lost),
        ("DTLS error: crypto error: decryption failed", lost),
        ("", lost),
    ] {
        let (mut client, viewer) = session(&mut device).await?;
        viewer.fail(reason);
        expect_that!(client.closed().await?, displays_as(eq(expected)));
    }
    Ok(())
}

/// A device with a password lets nobody in without a login, and once that login expired, not
/// with it either.
#[gtest]
#[tokio::test]
async fn an_expired_login_needs_the_password_again() -> googletest::Result<()> {
    let options = DeviceOptions {
        password: Some("open sesame".into()),
        ..DeviceOptions::default()
    };
    let mut device = Device::start(options).await?;
    let address = device.address().to_string().parse()?;
    let refused = Client::connect(&address, None).await.err();
    let Some(ConnectError::PasswordRequired { device: asking }) = refused else {
        return fail!("expected to be asked for the password and got {refused:?}");
    };
    assert_that!(
        auth::login(&asking, "open says me").await,
        err(matches_pattern!(LoginError::Refused(matches_pattern!(
            Refusal::WrongPassword
        ))))
    );

    let login = auth::login(&asking, "open sesame").await?;
    let mut client = Client::connect(&address, Some(login.clone())).await?;
    let viewer = within(device.accept()).await?.or_fail()?;
    client.ready().await?;
    viewer.expire_login();
    assert_that!(client.closed().await?, eq(&CloseReason::SessionExpired));

    let refused = Client::connect(&address, Some(login)).await;
    assert_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::PasswordRequired { .. }))
    );
    Ok(())
}

/// Registers a password away from the test's own thread, as this takes a while.
async fn registered(password: &Password) -> googletest::Result<PasswordRegistration> {
    let password = password.clone();
    let registers = move || PasswordRegistration::new(&password);
    Ok(tokio::task::spawn_blocking(registers).await?)
}

async fn start(computer: Computer) -> googletest::Result<Device> {
    let options = DeviceOptions {
        computer: Some(computer),
        ..DeviceOptions::default()
    };
    Ok(Device::start(options).await?)
}

/// Starts a computer with a password, which knows every viewer.
async fn locked(password: &Password) -> googletest::Result<Device> {
    let password = Some(registered(password).await?);
    start(Computer {
        password,
        ..Computer::default()
    })
    .await
}

/// What a new viewer that knows the computer connects with.
fn options_for(device: &Device, password: Option<&Password>) -> googletest::Result<SessionOptions> {
    let acquaintance = Acquaintance {
        own: Some(Arc::new(KeyPair::generate())),
        known: device.key().into_iter().collect(),
        password: password.cloned(),
        ..Acquaintance::default()
    };
    let address = device.address().to_string().parse()?;
    Ok(session_options(acquaintance, &address, None))
}

/// Connects within the limit of a step.
async fn connect_with(
    options: &mut SessionOptions,
) -> googletest::Result<std::result::Result<Client, ConnectError>> {
    within(Box::pin(Client::connect_with(options))).await
}

/// A computer lets nobody in without its password, and says who is connected only to a viewer that has it.
#[gtest]
#[tokio::test]
async fn a_computer_asks_for_its_password() -> googletest::Result<()> {
    let password = Password::new("open sesame")?;
    let mut device = locked(&password).await?;
    let mut client = connect_with(&mut options_for(&device, Some(&password))?).await??;
    within(device.accept()).await?.or_fail()?;
    client.ready().await?;

    let mut tablet = options_for(&device, None)?;
    let refused = connect_with(&mut tablet).await?;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::ComputerPasswordRequired))
    );
    tablet.acquaintance.password = Some(password);
    let refused = connect_with(&mut tablet).await?;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::Occupied(_)))
    );
    expect_that!(tablet.acquaintance.password, some(anything()));
    Ok(())
}

/// A password that did not work is forgotten, and after five of them the viewer has to wait, which says
/// nothing against the next one.
#[gtest]
#[tokio::test]
async fn wrong_passwords_slow_down_their_viewer() -> googletest::Result<()> {
    let password = Password::new("open sesame")?;
    let device = locked(&password).await?;
    let mut laptop = options_for(&device, None)?;
    for _ in 0..5 {
        laptop.acquaintance.password = Some(Password::new("open says me")?);
        let refused = connect_with(&mut laptop).await?;
        expect_that!(
            refused.err(),
            some(matches_pattern!(ConnectError::WrongComputerPassword))
        );
        expect_that!(laptop.acquaintance.password, none());
        expect_that!(laptop.acquaintance.proved_at, some(anything()));
    }
    laptop.acquaintance.password = Some(password.clone());
    let refused = connect_with(&mut laptop).await?;
    let Some(ConnectError::PasswordTooEarly { wait }) = refused.err() else {
        return fail!("expected to have to wait");
    };
    expect_that!(wait, le(Duration::from_secs(5)));
    expect_that!(laptop.acquaintance.password, some(anything()));

    // Another viewer does not have to wait.
    connect_with(&mut options_for(&device, Some(&password))?).await??;
    Ok(())
}

/// What somebody between the viewer and the computer does with their messages about the password.
#[derive(Clone, Copy)]
enum Between {
    /// They put another signature on the first one of the computer.
    SignsChallenge,
    /// They put another signature on its answer to the viewer's proof.
    SignsAnswer,
    /// They close the connection after that proof.
    Closes,
}

/// Starts somebody between one viewer and `device`, who passes on all that comes before, and is done once the
/// viewer has left.
async fn start_between(
    device: &Device,
    between: Between,
) -> googletest::Result<(DeviceAddress, JoinHandle<googletest::Result<()>>)> {
    let url = format!("ws://{}/webrtc/signaling/client", device.address());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?.to_string().parse()?;
    Ok((address, tokio::spawn(relay(listener, url, between))))
}

async fn relay(listener: TcpListener, url: String, between: Between) -> googletest::Result<()> {
    let (stream, _) = listener.accept().await?;
    let mut viewer = tokio_tungstenite::accept_async(stream).await?;
    let (mut computer, _) = tokio_tungstenite::connect_async(url).await?;
    let introduction = computer.next().await.or_fail()??;
    viewer.send(introduction).await?;
    let offer = viewer.next().await.or_fail()??;
    computer.send(offer).await?;
    let challenge = computer.next().await.or_fail()??;
    match between {
        Between::SignsChallenge => viewer.send(signed_by_another(&challenge)?).await?,
        Between::SignsAnswer => {
            viewer.send(challenge).await?;
            let proof = viewer.next().await.or_fail()??;
            computer.send(proof).await?;
            let answer = computer.next().await.or_fail()??;
            viewer.send(signed_by_another(&answer)?).await?;
        }
        Between::Closes => {
            viewer.send(challenge).await?;
            viewer.next().await.or_fail()??;
            let frame = CloseFrame {
                code: CloseCode::Error,
                reason: "the computer goes to sleep".into(),
            };
            viewer.close(Some(frame)).await?;
        }
    }
    // The viewer closes its side.
    while viewer.next().await.is_some() {}
    Ok(())
}

/// Returns the `message` of a computer with a signature that does not fit.
fn signed_by_another(message: &Message) -> googletest::Result<Message> {
    let mut message: Value = serde_json::from_str(message.to_text()?)?;
    *message.pointer_mut("/data/signature").or_fail()? = BASE64.encode([1; 64]).into();
    Ok(Message::text(message.to_string()))
}

/// Only who cannot prove the key of the computer is passed over: once that is proved, a failure is that of
/// the computer, and its address is known.
#[gtest]
#[tokio::test]
async fn a_computer_that_proved_its_key_is_the_one() -> googletest::Result<()> {
    let password = Password::new("open sesame")?;
    let device = locked(&password).await?;
    let mut options = options_for(&device, Some(&password))?;
    let at_device = options.destination.addresses.clone();
    let mut through = async |first: Between| -> googletest::Result<_> {
        let (first, relay) = start_between(&device, first).await?;
        options.destination.addresses = vec![first.clone()];
        options.destination.addresses.extend(at_device.clone());
        let connected = connect_with(&mut options).await?;
        // They have passed on all that they were to.
        within(relay).await???;
        let Acquaintance {
            proved_at,
            password,
            ..
        } = &options.acquaintance;
        expect_that!(password, some(anything()));
        Ok((first, connected, proved_at.clone()))
    };

    let (_, connected, proved_at) = through(Between::SignsChallenge).await?;
    connected?;
    expect_that!(proved_at.as_ref(), eq(at_device.first()));

    let (first, connected, proved_at) = through(Between::SignsAnswer).await?;
    expect_that!(
        connected.err(),
        some(matches_pattern!(ConnectError::Pairing(matches_pattern!(
            MessageError::Signature
        ))))
    );
    expect_that!(proved_at, some(eq(&first)));

    let (first, connected, proved_at) = through(Between::Closes).await?;
    let reason = CloseReason::Disconnected("the computer goes to sleep".into());
    expect_that!(
        connected.err(),
        some(matches_pattern!(ConnectError::Ended(eq(&reason))))
    );
    expect_that!(proved_at, some(eq(&first)));
    Ok(())
}

/// A viewer that still has a password gets in without one where the computer has none any more.
#[gtest]
#[tokio::test]
async fn a_removed_password_is_not_asked_for() -> googletest::Result<()> {
    let password = Password::new("open sesame")?;
    let locked = Computer {
        password: Some(registered(&password).await?),
        ..Computer::default()
    };
    // OS Services starts anew in between, with the same key.
    let open = Computer {
        password: None,
        ..locked.clone()
    };
    for computer in [locked, open] {
        let device = start(computer).await?;
        connect_with(&mut options_for(&device, Some(&password))?).await??;
    }
    Ok(())
}

/// A code pairs with a computer that has a password as with any other, and leaves the password to be asked
/// for.
#[gtest]
#[tokio::test]
async fn a_code_pairs_despite_a_password() -> googletest::Result<()> {
    let password = Password::new("open sesame")?;
    let code = Code::random();
    let device = start(Computer {
        viewers: Some(HashMap::new()),
        code: Some(code.clone()),
        password: Some(registered(&password).await?),
        ..Computer::default()
    })
    .await?;
    let mut options = options_for(&device, None)?;
    let own = options.acquaintance.own.clone().or_fail()?;
    let name = Name::new("laptop")?;
    let paired = pair(PairOptions {
        addresses: &options.destination.addresses,
        known: None,
        code: &code,
        own: &own,
        name: &name,
    });
    let paired = within(Box::pin(paired)).await??;
    expect_that!(Some(paired.computer.key()), eq(device.key()));

    let refused = connect_with(&mut options).await?;
    expect_that!(
        refused.err(),
        some(matches_pattern!(ConnectError::ComputerPasswordRequired))
    );
    options.acquaintance.password = Some(password);
    connect_with(&mut options).await??;
    Ok(())
}

/// Answers find their calls in any order, and a method the device does not know is an error.
#[gtest]
#[tokio::test]
async fn answers_find_their_calls() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let session = &client.session;
    let (first, second, unknown, answered) = tokio::join!(
        session.call("testEcho", json!({"text": "first"})),
        session.call("testEcho", json!({"text": "second"})),
        session.call("testUnknown", json!({})),
        echo_the_last_first(&mut viewer, 3),
    );
    answered?;
    assert_that!(first, ok(eq(&json!({"text": "first"}))));
    assert_that!(second, ok(eq(&json!({"text": "second"}))));
    assert_that!(
        unknown,
        err(matches_pattern!(CallError::Rpc(matches_pattern!(
            RpcError {
                code: eq(&-32601),
                ..
            }
        ))))
    );
    Ok(())
}

/// Only a computer that says so is no USB device; one that knows no such call may be a JetKVM.
#[gtest]
#[tokio::test]
async fn a_refused_call_tells_no_usb_identity() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let (says_so, ()) = tokio::join!(UsbIdentity::fetch(&client.session), async {
        if let Some(Event::Call(call)) = viewer.next().await {
            call.succeed(&json!(null));
        }
    });
    assert_that!(says_so, ok(none()));
    // Dropping the call refuses it.
    let (refused, ()) = tokio::join!(UsbIdentity::fetch(&client.session), async {
        drop(viewer.next().await);
    });
    assert_that!(refused, err(matches_pattern!(CallError::Rpc(_))));
    Ok(())
}

/// A computer without a JetKVM.
fn computer() -> DeviceOptions {
    DeviceOptions {
        computer: Some(Computer::default()),
        ..DeviceOptions::default()
    }
}

/// A device says whether its setting lets the target hear a voice, and the answer to the offer says
/// in which codec.
/// A computer that has none yet says what to do.
/// Only an unknown method means that there is no microphone; an answer that nobody understands is
/// told.
#[gtest]
#[tokio::test]
async fn a_device_says_whether_it_takes_a_voice() -> googletest::Result<()> {
    for (options, codec) in [
        (computer(), VoiceCodec::Opus),
        (DeviceOptions::default(), VoiceCodec::G722),
    ] {
        let mut device = Device::start(options).await?;
        let (client, mut viewer) = session(&mut device).await?;
        let mut ask = async |answer: &dyn Fn(Call)| {
            let (offer, ()) = tokio::join!(microphone::offer(&client.session), async {
                if let Some(Event::Call(call)) = viewer.next().await {
                    answer(call);
                }
            });
            offer
        };
        assert_that!(client.session.voice_codec(), some(eq(codec)));
        for (answer, offer) in [
            (json!({"enabled": true}), Offer::Takes),
            (json!({"enabled": true, "active": true}), Offer::Takes),
            (json!({"enabled": true, "active": false}), Offer::Inactive),
            (json!({"enabled": false, "active": false}), Offer::Off),
        ] {
            assert_that!(ask(&|call| call.succeed(&answer)).await, ok(eq(&offer)));
        }
        let needs = ask(&|call| call.fail(microphone::NO_MICROPHONE, "Install the driver")).await;
        // Only a computer says there what to do.
        if codec == VoiceCodec::Opus {
            assert_that!(needs, ok(eq(&Offer::Needs("Install the driver".into()))));
        } else {
            assert_that!(needs, err(anything()));
        }
        // Dropping the call refuses it.
        assert_that!(ask(&drop).await, ok(eq(&Offer::Nothing)));
        assert_that!(
            ask(&|call| call.succeed(&json!(null))).await,
            err(anything())
        );
    }
    Ok(())
}

/// The samples of a packet that is told by its `number`, a tone that gets louder with it.
fn samples(codec: VoiceCodec, number: i16) -> googletest::Result<Vec<f32>> {
    let count = usize::try_from(codec.samples(codec.packet_time()))?;
    let level = f32::from(number * 500) / 32_768.0;
    Ok([level, level, -level, -level]
        .into_iter()
        .cycle()
        .take(count)
        .collect())
}

/// Returns a time that is not over while a test runs, however slow the computer is.
///
/// Packets that count as recorded then are never too old to be sent and come without a gap, and keys
/// that count as held until then are not let go of.
fn unhurried() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

/// Sends a packet for each of `numbers`, `recorded` then, which all wait at once.
fn speak(
    voice: &Voice,
    numbers: std::ops::Range<i16>,
    recorded: Instant,
) -> googletest::Result<()> {
    for number in numbers {
        voice.send(VoicePacket {
            samples: samples(voice.codec(), number)?,
            recorded,
        });
    }
    Ok(())
}

/// Returns the next packet of the voice and its position.
async fn heard(viewer: &mut Viewer) -> googletest::Result<(Vec<u8>, u64)> {
    let voice = match within(viewer.next()).await?.or_fail()? {
        Event::Voice(voice) => Some(voice),
        _ => None,
    };
    let voice = voice.or_fail()?;
    Ok((voice.data.to_vec(), voice.position))
}

/// A JetKVM hears the voice in G.722, and what still waits as it ends never arrives.
/// The next one follows on it in time and in the encoder's state, as the JetKVM goes on with one decoder
/// that has heard nothing of what was not sent.
/// A computer whose programs lost the microphone ends the voice, and says why.
#[gtest]
#[tokio::test]
async fn a_computer_can_end_a_voice() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let voice = client.session.open_voice().or_fail()?;
    // The session knows the voice once it has sent something of it.
    speak(&voice, 1..2, unhurried())?;
    while !matches!(within(viewer.next()).await?, Some(Event::Voice(_))) {}
    assert_that!(voice.problem(), none());
    let reason = json!({"reason": "The driver is gone"});
    viewer.notify("guestMicrophoneEnded", &reason);
    within(voice.ended()).await?;
    assert_that!(voice.problem(), some(eq("The driver is gone")));
    Ok(())
}

/// Turning the microphone on asks nothing of the JetKVM.
#[gtest]
#[tokio::test]
async fn a_jetkvm_hears_one_voice_after_the_other() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    microphone::switch(&client.session, true).await?;
    let mut encoder = G722Encoder::default();
    let mut encode = |number| -> googletest::Result<Vec<u8>> {
        let samples = samples(VoiceCodec::G722, number)?;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the samples are whole numbers of 16 bits, scaled exactly"
        )]
        let pcm: Vec<i16> = samples
            .iter()
            .map(|sample| (sample * 32_768.0) as i16)
            .collect();
        let (pairs, _) = pcm.as_chunks();
        Ok(pairs
            .iter()
            .map(|&[first, second]| encoder.encode_pair(first, second))
            .collect())
    };

    let recorded = unhurried();
    let voice = client.session.open_voice().or_fail()?;
    speak(&voice, 1..6, recorded)?;
    let (first, start) = heard(&mut viewer).await?;
    assert_that!(first, eq(&encode(1)?));
    for number in 2..6 {
        let position = start + 320 * u64::try_from(number - 1)?;
        assert_that!(heard(&mut viewer).await?, eq(&(encode(number)?, position)));
    }

    // The session's task does not run before the next await.
    speak(&voice, 20..25, recorded)?;
    voice.end();
    let next = client.session.open_voice().or_fail()?;
    speak(&next, 40..41, recorded)?;
    assert_that!(
        heard(&mut viewer).await?,
        eq(&(encode(40)?, start + 5 * 320))
    );
    Ok(())
}

/// The session ends the voice with it, whether or not anybody hears of its end.
#[gtest]
#[tokio::test]
async fn the_voice_ends_with_the_session() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, viewer) = session(&mut device).await?;
    let voice = client.session.open_voice().or_fail()?;
    assert_that!(voice.is_open(), eq(true));
    drop((device, viewer));
    within(client.session.closed()).await?;
    assert_that!(voice.is_open(), eq(false));
    assert_that!(client.session.open_voice().or_fail()?.is_open(), eq(false));
    Ok(())
}

/// Another voice ends the one before, and begins as the first one did: a computer has a new decoder for
/// it.
#[gtest]
#[tokio::test]
async fn there_is_one_voice_at_a_time() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let recorded = unhurried();
    let before = client.session.open_voice().or_fail()?;
    speak(&before, 1..3, recorded)?;
    let (first, start) = heard(&mut viewer).await?;
    let (second, _) = heard(&mut viewer).await?;
    let voice = client.session.open_voice().or_fail()?;
    speak(&voice, 1..3, recorded)?;
    assert_that!(heard(&mut viewer).await?, eq(&(first, start + 2 * 480)));
    assert_that!(heard(&mut viewer).await?, eq(&(second, start + 3 * 480)));
    assert_that!(before.is_open(), eq(false));
    Ok(())
}

/// Waits for `count` calls, then answers those of `testEcho` from the last to the first.
async fn echo_the_last_first(viewer: &mut Viewer, count: usize) -> googletest::Result<()> {
    let mut calls = Vec::new();
    while calls.len() < count {
        match within(viewer.next()).await?.or_fail()? {
            Event::Call(call) => calls.push(call),
            other => fail!("expected a call and got {other:?}")?,
        }
    }
    while let Some(call) = calls.pop() {
        if call.method() == "testEcho" {
            let params = call.params().clone();
            call.succeed(&params);
        }
    }
    Ok(())
}

/// What the device reports about its video reaches the client's state.
#[gtest]
#[tokio::test]
async fn the_state_of_the_video_is_followed() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, viewer) = session(&mut device).await?;
    let mut state = client.session.device_state();
    let video = json!({"ready": true, "width": 1920, "height": 1080, "fps": 60, "source": "guest"});
    viewer.notify("videoInputState", &video);
    let state = within(state.wait_for(|state| state.video.ready)).await??;
    assert_that!(state.video.source, eq("guest"));
    assert_that!(state.video.height, eq(1080));
    Ok(())
}

/// A JetKVM tells the version of OS Services, which counts only while that is connected.
#[gtest]
#[tokio::test]
async fn a_jetkvm_tells_the_version_of_os_services() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, viewer) = session(&mut device).await?;
    expect_that!(client.session.os_services_version(), none());
    let mut state = client.session.device_state();
    for (connected, version) in [(true, Some("0.4.6")), (false, None)] {
        let services = json!({"connected": connected, "sender": {"version": "0.4.6"}});
        viewer.notify("videoInputState", &json!({"osServices": services}));
        within(state.wait_for(|state| {
            let services = state.video.os_services.as_ref();
            services.is_some_and(|services| services.connected == connected)
        }))
        .await??;
        let told = client.session.os_services_version();
        expect_that!(told.as_deref(), eq(version));
    }
    Ok(())
}

/// Direct video limits send only the set values and ignore older services that refuse the call.
#[gtest]
#[tokio::test]
async fn direct_video_limits_send_set_fields_and_ignore_older_services() -> googletest::Result<()> {
    use jetkvm_desktop_client::video::{self, Bitrate, DirectVideo, Resolution};

    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let wish = DirectVideo {
        resolution: Some(Resolution {
            width: 3840,
            height: 2160,
        }),
        frame_rate: None,
        bitrate: Some(Bitrate::from_kbps(100_000)),
    };
    for (wish, expected, supported) in [
        (
            wish,
            json!({"width": 3840, "height": 2160, "kbps": 100_000}),
            true,
        ),
        (DirectVideo::default(), json!({}), false),
    ] {
        let session = client.session.clone();
        let task = tokio::spawn(async move { video::set(&session, wish).await });
        {
            let Event::Call(call) = within(viewer.next()).await?.or_fail()? else {
                return fail!("expected guestVideoSet call");
            };
            expect_that!(call.method(), eq("guestVideoSet"));
            expect_that!(*call.params(), eq(&expected));
            if supported {
                call.succeed(&json!(null));
            }
        }
        expect_that!(within(task).await??, ok(eq(&supported)));
    }
    Ok(())
}

/// A viewer can choose a display on a computer that knows the call.
#[gtest]
#[tokio::test]
async fn a_display_request_names_the_choice() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    for (id, choice, supported) in [(None, 0, false), (Some("studio"), 1, true)] {
        let answer = async {
            loop {
                if let Event::Call(call) = viewer.next().await.or_fail()?
                    && call.method() == "guestDisplaySet"
                {
                    expect_that!(*call.params(), eq(&json!({"id": id, "choice": choice})));
                    if supported {
                        call.succeed(&json!(true));
                    }
                    return googletest::Result::<()>::Ok(());
                }
            }
        };
        let (shown, answered) =
            tokio::join!(display::show(&client.session, id, choice), within(answer));
        answered??;
        expect_that!(shown?, eq(supported));
    }

    let mut state = client.session.device_state();
    viewer.notify(
        "videoInputState",
        &json!({"ready": true, "source": "guest", "guestDisplays": [
            {"id": "studio", "name": "Studio", "width": 3840, "height": 2160, "shown": true, "new": 1},
        ]}),
    );
    let state = within(state.wait_for(|state| state.video.ready)).await??;
    let studio = GuestDisplay {
        id: "studio".into(),
        name: "Studio".into(),
        width: 3840,
        height: 2160,
        shown: true,
        ..GuestDisplay::default()
    };
    expect_that!(state.video.guest_displays, elements_are![eq(&studio)]);
    Ok(())
}

/// Waits for the next call of `guestPointerSet` and answers it, or refuses it like an OS Services that
/// does not know it; returns what it asked for.
async fn answer_pointer(viewer: &mut Viewer, known: bool) -> googletest::Result<bool> {
    loop {
        if let Event::Call(call) = within(viewer.next()).await?.or_fail()?
            && call.method() == "guestPointerSet"
        {
            let drawn = call.params()["drawn"].as_bool().or_fail()?;
            if known {
                call.succeed(&json!(null));
            }
            return Ok(drawn);
        }
    }
}

/// The viewer keeps the last reported shape even when a TV asks for the pointer in the video.
/// An unreadable shape counts as unknown.
#[gtest]
#[tokio::test]
async fn the_look_of_the_pointer_is_followed() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let mut pointer = client.session.pointer();
    assert_that!(*pointer.borrow_and_update(), eq(&Look::Unknown));
    let (drawn, asked) = tokio::join!(
        pointer::draw(&client.session, true),
        answer_pointer(&mut viewer, true)
    );
    assert_that!((drawn?, asked?), eq((true, true)));

    let shape = Look::Shape(Shape {
        png: b"image".to_vec(),
        hot_spot: (5, 7),
    });
    for (message, look) in [
        (json!({"x": 5, "y": 7, "png": "aW1hZ2U="}), &shape),
        (json!({"hidden": true}), &Look::Hidden),
        (json!({"hidden": true, "caught": true}), &Look::Caught),
        (json!({"png": "?"}), &Look::Unknown),
        (json!({"hidden": true}), &Look::Hidden),
        (json!({"hidden": true, "caught": true}), &Look::Caught),
        (json!({}), &Look::Unknown),
        (json!({"x": 5, "y": 7, "png": "aW1hZ2U=", "new": 1}), &shape),
    ] {
        viewer.notify("guestPointer", &message);
        within(pointer.changed()).await??;
        assert_that!(*pointer.borrow_and_update(), eq(look));
    }

    let (drawn, asked) = tokio::join!(
        pointer::draw(&client.session, false),
        answer_pointer(&mut viewer, true)
    );
    assert_that!((drawn?, asked?), eq((true, false)));
    assert_that!(*pointer.borrow(), eq(&shape));
    Ok(())
}

#[gtest]
#[tokio::test]
async fn a_consumer_key_is_one_tap_between_keyboard_reports() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    client.key(0x80, true);
    client
        .session
        .send_hid(ClientMessage::TapMediaKey(MediaKey::PlayPause));
    client.key(0x80, false);
    for expected in [
        HidInput::Key {
            key: 0x80,
            pressed: true,
        },
        HidInput::MediaKey { usage: 0xCD },
        HidInput::Key {
            key: 0x80,
            pressed: false,
        },
    ] {
        assert_that!(input(&mut viewer).await?, eq(&expected));
    }
    Ok(())
}

/// An older OS Services, or one that cannot leave the pointer out, goes on as before.
#[gtest]
#[tokio::test]
async fn an_older_computer_keeps_the_pointer_in_the_picture() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let (drawn, asked) = tokio::join!(
        pointer::draw(&client.session, true),
        answer_pointer(&mut viewer, false)
    );
    assert_that!((drawn?, asked?), eq((false, true)));
    assert_that!(*client.session.pointer().borrow(), eq(&Look::Unknown));
    Ok(())
}

/// What a newer OS Services adds is ignored, what it leaves out is not there, and an outcome that this
/// client does not know is a failure.
#[gtest]
#[tokio::test]
async fn a_newer_service_is_understood() -> googletest::Result<()> {
    let options = DeviceOptions {
        computer: Some(Computer::default()),
        ..DeviceOptions::default()
    };
    let mut device = Device::start(options).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let mut state = client.session.device_state();
    viewer.notify("monitorsChanged", &json!({"monitors": ["left", "right"]}));
    let video = json!({
        "ready": true, "source": "guest", "monitor": {"name": "left"},
        "guestInput": {"keyboard": true, "touch": true}
    });
    viewer.notify("videoInputState", &video);
    let video = within(state.wait_for(|state| state.video.ready))
        .await??
        .video
        .clone();
    let keyboard_alone = GuestInput {
        keyboard: true,
        ..GuestInput::default()
    };
    expect_that!(video.guest_input, some(eq(keyboard_alone)));
    expect_that!(video.guest_clipboard, none());
    expect_that!(video.guest_file, none());
    expect_that!(video.offers_terminal(), eq(false));

    let (content, ()) = tokio::join!(clipboard_get(&client.session), async {
        if let Some(Event::Call(call)) = viewer.next().await {
            call.succeed(&json!({"status": "picture", "format": "png"}));
        }
    });
    expect_that!(content?.status, eq(ClipboardStatus::Failed));
    Ok(())
}

/// OS Services itself gets credit for the terminal output that was read, and a JetKVM, which does not
/// know it, gets none.
#[gtest]
#[tokio::test]
async fn only_a_terminal_that_waits_for_credit_gets_it() -> googletest::Result<()> {
    let size = r#"{"cols":80,"rows":24}"#;
    let credit = r#"{"credit":40000}"#;
    for (offer, expected) in [
        ("guestTerminal", vec![size]),
        ("guestCreditTerminal", vec![size, credit]),
    ] {
        let mut device = Device::start(DeviceOptions::default()).await?;
        let (client, mut viewer) = session(&mut device).await?;
        let mut state = client.session.device_state();
        viewer.notify("videoInputState", &json!({offer: true}));
        within(state.wait_for(|state| state.video.offers_terminal())).await??;

        let mut terminal = within(Terminal::open(&client.session, 24, 80)).await??;
        let (writer, mut reader) = terminal.split();
        for output in [vec![b'a'; 40_000], vec![b'b'; 40_000]] {
            viewer.print(&output);
            let read = within(reader.recv()).await?;
            let Some(TerminalOutput::Bytes(bytes)) = read else {
                return fail!("expected output and got {read:?}");
            };
            assert_that!(bytes.bytes() == output, eq(true));
        }
        writer.write(b"typed").await?;

        // The texts come before what was typed after them.
        let mut texts = Vec::new();
        let typed = loop {
            match within(viewer.next()).await?.or_fail()? {
                Event::TerminalText(text) => texts.push(String::from_utf8(text)?),
                Event::TerminalInput(typed) => break typed,
                _ => {}
            }
        };
        expect_that!(texts, eq(&expected));
        expect_that!(typed, eq(b"typed"));
    }
    Ok(())
}

/// The number the target gives a dropped file.
const TRANSFER: u32 = 7;

/// Takes the client's call that drops the file at `path`, which has these `contents`.
async fn announced_file(
    viewer: &mut Viewer,
    path: &Path,
    contents: &[u8],
) -> googletest::Result<()> {
    let Event::Call(call) = within(viewer.next()).await?.or_fail()? else {
        return fail!("expected a call");
    };
    assert_that!(call.method(), eq("guestFileDrop"));
    let name = path.file_name().or_fail()?.to_string_lossy();
    let file = json!({"name": name, "size": contents.len()});
    assert_that!(call.params(), eq(&json!({"drop": {"files": [file]}})));
    call.succeed(&json!({"channel": FILE_CHANNEL, "transfers": [TRANSFER]}));
    Ok(())
}

/// Lets the client send `credit` more bytes of the file, and returns them.
async fn file_data(viewer: &mut Viewer, credit: usize) -> googletest::Result<Vec<u8>> {
    let message = json!({"type": "credit", "transfer": TRANSFER, "bytes": credit});
    viewer.tell_of_file(&message);
    let mut data = Vec::new();
    while data.len() < credit {
        match within(viewer.next()).await?.or_fail()? {
            Event::FileData(message) => {
                let (transfer, bytes) = message.split_first_chunk().or_fail()?;
                assert_that!(u32::from_le_bytes(*transfer), eq(TRANSFER));
                data.extend_from_slice(bytes);
            }
            other => fail!("expected data of the file and got {other:?}")?,
        }
    }
    // No message goes beyond the credit.
    assert_that!(data, len(eq(credit)));
    Ok(data)
}

/// A dropped file arrives whole when the target grants its credit in two parts, and the client
/// learns where that saved it.
#[gtest]
#[tokio::test]
async fn a_file_arrives_whole_with_credit_in_two_parts() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("notes.txt");
    let contents: Vec<u8> = (0..=250).cycle().take(100_000).collect();
    std::fs::write(&path, &contents)?;

    let mut progress = Progress::default();
    let (outcome, received): (_, googletest::Result<_>) = tokio::join!(
        drop_file(&client.session, &path, |now| progress = now),
        async {
            announced_file(&mut viewer, &path, &contents).await?;
            // The second part takes several messages, of which the last is not full.
            let mut received = file_data(&mut viewer, 1_000).await?;
            received.extend(file_data(&mut viewer, 99_000).await?);
            let saved = json!({
                "type": "done", "transfer": TRANSFER, "status": "ok", "path": "/home/me/notes.txt"
            });
            viewer.tell_of_file(&saved);
            Ok(received)
        }
    );
    let saved = FileOutcome {
        status: "ok".into(),
        path: Some("/home/me/notes.txt".into()),
    };
    expect_that!(outcome, ok(eq(&saved)));
    expect_that!(received? == contents, eq(true));
    let whole = Progress {
        sent: 100_000,
        size: 100_000,
    };
    expect_that!(progress, eq(whole));
    Ok(())
}

/// A file whose target goes away before all of it arrived counts as failed.
#[gtest]
#[tokio::test]
async fn a_file_that_is_cut_off_fails() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("notes.txt");
    let contents = vec![b'a'; 100_000];
    std::fs::write(&path, &contents)?;

    let (outcome, received): (_, googletest::Result<_>) =
        tokio::join!(within(drop_file(&client.session, &path, |_| {})), async {
            announced_file(&mut viewer, &path, &contents).await?;
            file_data(&mut viewer, 60_000).await?;
            drop(device);
            Ok(())
        });
    received?;
    expect_that!(
        outcome?,
        err(matches_pattern!(FileDropError::ChannelClosed))
    );
    Ok(())
}

/// Pictures arrive whole, and the client's request for a keyframe reaches the device.
#[gtest]
#[tokio::test]
async fn pictures_arrive_as_they_were_sent() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    // The parameter sets and a keyframe of several packets.
    let sets = [
        0, 0, 0, 1, 0x40, 1, 1, 0, 0, 0, 1, 0x42, 1, 1, 0, 0, 0, 1, 0x44, 1, 1,
    ];
    let slice = [&[0, 0, 0, 1, 0x26, 1, 0xaf][..], &[0x55; 5000]].concat();
    let picture: Arc<[u8]> = [&sets[..], &slice].concat().into();
    viewer.send_video(VideoFrame {
        time_90khz: 0,
        data: Arc::clone(&picture),
        loses_last_packet: false,
    });
    let Client { session, video, .. } = client;
    let received = tokio::task::spawn_blocking(move || video.recv_timeout(STEP_LIMIT)).await??;
    assert_that!(received.data.as_ref(), eq(picture.as_ref()));

    session.request_keyframe();
    loop {
        if matches!(
            within(viewer.next()).await?.or_fail()?,
            Event::KeyframeRequest
        ) {
            return Ok(());
        }
    }
}

/// Only the paste key waits for the target to acknowledge the text.
#[gtest]
#[tokio::test]
async fn a_paste_arrives_after_its_text() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let press = |key| ClientMessage::Keypress { key, pressed: true };
    let (control, v) = (KeyUsage(0xE0), KeyUsage(0x19));

    client.session.send_hid(press(control));
    let paste = client.session.paste(v);
    let shared = async {
        let status = clipboard_set(&client.session, "dictated").await;
        paste.go();
        status
    };
    let target = async {
        let mut keys = Vec::new();
        while keys.len() < 2 {
            match within(viewer.next()).await?.or_fail()? {
                Event::Input(HidInput::Key { key, .. }) => keys.push(key),
                Event::Call(call) => {
                    expect_that!(call.method(), eq("guestClipboardSet"));
                    expect_that!(call.params(), eq(&json!({"text": "dictated"})));
                    expect_that!(keys, not(contains(eq(&v.0))));
                    call.succeed(&json!({"status": "ok"}));
                }
                _ => {}
            }
        }
        Ok(keys)
    };
    let (status, keys): (_, googletest::Result<_>) = tokio::join!(shared, target);
    expect_that!(status?, eq(ClipboardStatus::Ok));
    expect_that!(keys?, eq(&vec![control.0, v.0]));
    Ok(())
}

/// OS Services says of an empty clipboard whether it holds nothing, which a JetKVM leaves out.
#[gtest]
#[tokio::test]
async fn only_an_empty_clipboard_can_hold_nothing() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    for (answer, holds_nothing) in [
        (json!({"status": "empty", "nothing": true}), true),
        (json!({"status": "empty", "nothing": false}), false),
        (json!({"status": "empty"}), false),
        (json!({"status": "denied", "nothing": true}), false),
        (
            json!({"status": "empty", "nothing": true, "text": "theirs"}),
            false,
        ),
    ] {
        let (content, ()) = tokio::join!(clipboard_get(&client.session), async {
            if let Some(Event::Call(call)) = viewer.next().await {
                call.succeed(&answer);
            }
        });
        expect_that!(content?.holds_nothing(), eq(holds_nothing), "{answer}");
    }
    Ok(())
}

/// A picture that lost a packet for good is left out, and the one after it says that.
#[gtest]
#[tokio::test]
async fn a_picture_says_that_one_before_it_is_missing() -> googletest::Result<()> {
    let mut device = Device::start(DeviceOptions::default()).await?;
    let (client, viewer) = session(&mut device).await?;
    // Slices of several packets, whose content the client does not look at.
    let slice = |content| Arc::from([&[0, 0, 0, 1, 0x26, 1, 0xaf][..], &[content; 5000]].concat());
    for (picture, loses_last_packet) in [(0x11, false), (0x22, true), (0x33, false)] {
        viewer.send_video(VideoFrame {
            time_90khz: u64::from(picture) * 1500,
            data: slice(picture),
            loses_last_packet,
        });
    }
    let [first, last] = tokio::task::spawn_blocking(move || {
        [(); 2].map(|()| client.video.recv_timeout(STEP_LIMIT))
    })
    .await?;
    for (received, picture, after_loss) in [(first?, 0x11, false), (last?, 0x33, true)] {
        expect_that!(received.data == slice(picture), eq(true));
        expect_that!(received.after_loss, eq(after_loss));
    }
    Ok(())
}

/// A device says what it is before any login, and one that is gone says nothing.
#[gtest]
#[tokio::test]
async fn a_device_is_recognized() -> googletest::Result<()> {
    let device = Device::start(DeviceOptions {
        password: Some("secret".into()),
        ..DeviceOptions::default()
    })
    .await?;
    let address = device.address().to_string().parse()?;
    let kind = identify(&address).await.map(|machine| machine.kind);
    expect_that!(kind, some(eq(Kind::JetKvm)));
    drop(device);
    expect_that!(identify(&address).await, none());
    Ok(())
}

/// A computer that says nothing for as long as it may is given up, and that time begins anew with each word;
/// a JetKVM may have nothing to say.
#[gtest]
#[tokio::test]
async fn a_silent_computer_is_given_up() -> googletest::Result<()> {
    const LIMIT: Duration = Duration::from_secs(1);

    let connect = |options, limit| {
        Box::pin(async move {
            let mut device = Device::start(options).await?;
            let mut options = options_for(&device, None)?;
            options.video_from_computer = Some(limit);
            let (client, viewer) = session_with(&mut device, &mut options).await?;
            googletest::Result::<_>::Ok((device, client, viewer))
        })
    };
    let (_patient, mut to_patient, patient) = connect(computer(), STEP_LIMIT).await?;
    let (_jetkvm, mut to_jetkvm, jetkvm) = connect(DeviceOptions::default(), LIMIT).await?;
    patient.fall_silent();
    jetkvm.fall_silent();

    // The time runs as soon as the computer is there.
    let mut last_word = Instant::now();
    let (_computer, mut client, viewer) = connect(computer(), LIMIT).await?;
    let mut states = client.session.device_state();
    let begun = Instant::now();
    let mut word = 0;
    while last_word < begun + LIMIT * 5 / 4 {
        word += 1;
        let said = Instant::now();
        viewer.notify("videoInputState", &json!({"height": word}));
        tokio::select! {
            arrived = states.wait_for(|state| state.video.height == word) => arrived.map(drop)?,
            // This process stood still, and the computer with it, which the check below allows for.
            () = client.session.closed() => break,
        }
        last_word = said;
        tokio::time::sleep(LIMIT / 20).await;
    }
    viewer.fall_silent();
    let reason = client.closed().await?;
    // However long that took, it was not up before the time after the last word that arrived.
    expect_that!(last_word.elapsed(), ge(LIMIT));
    let silence = CloseReason::Disconnected("nothing arrives from it any more".into());
    expect_that!(reason, eq(&silence));
    for other in [&mut to_patient, &mut to_jetkvm] {
        expect_that!(other.events.try_recv().is_err(), eq(true));
    }
    Ok(())
}

async fn request_for_numbers(viewer: &mut Viewer) -> googletest::Result<Call> {
    within(async {
        loop {
            if let Event::Call(call) = viewer.next().await.or_fail()? {
                assert_that!(call.method(), eq("guestNumbers"));
                return Ok(call);
            }
        }
    })
    .await?
}

/// The computer may supply other numbers alongside the load or miss a reading.
#[gtest]
#[tokio::test]
async fn the_load_of_the_computer_is_followed() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let mut told = client.session.load();
    assert_that!(*told.borrow_and_update(), none());
    let readings = async {
        for (report, share) in [
            (json!({"load": 0.25}), 0.25),
            (json!({"load": 1, "of-a-later-one": 7}), 1.0),
        ] {
            request_for_numbers(&mut viewer).await?.succeed(&report);
            within(told.changed()).await??;
            let load = told.borrow_and_update().or_fail()?;
            assert_that!(load.at(Instant::now()), some(eq(share)));
        }
        request_for_numbers(&mut viewer)
            .await?
            .succeed(&json!({"load": null}));
        let _next = request_for_numbers(&mut viewer).await?;
        expect_that!(told.has_changed()?, eq(false));
        Ok(())
    };
    tokio::select! {
        result = readings => result,
        done = numbers::follow(&client.session) => fail!("stopped asking for the load: {done:?}"),
    }
}

/// A reliable answer can spend seconds in transit, and is out of date then.
#[gtest]
#[tokio::test]
async fn a_delayed_load_never_reaches_the_window() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let mut told = client.session.load();
    let delayed = async {
        let late = request_for_numbers(&mut viewer).await?;
        let transit = Duration::from_millis(3_100);
        let another = tokio::time::timeout(transit, viewer.next()).await;
        assert_that!(another.is_err(), eq(true));
        late.succeed(&json!({"load": 0.97}));
        let next = request_for_numbers(&mut viewer).await?;
        assert_that!(*told.borrow_and_update(), none());
        next.succeed(&json!({"load": 0.07}));
        within(told.changed()).await??;
        let load = told.borrow_and_update().or_fail()?;
        expect_that!(load.at(Instant::now()), some(eq(0.07)));
        Ok(())
    };
    tokio::select! {
        result = delayed => result,
        done = numbers::follow(&client.session) => fail!("stopped asking for the load: {done:?}"),
    }
}

/// OS Services 1.0.0 does not know the call, and the session goes on without the numbers.
#[gtest]
#[tokio::test]
async fn an_older_computer_tells_no_numbers() -> googletest::Result<()> {
    let mut device = Device::start(computer()).await?;
    let (client, mut viewer) = session(&mut device).await?;
    let (ended, refused) = tokio::join!(within(numbers::follow(&client.session)), async {
        request_for_numbers(&mut viewer).await.map(drop)
    });
    refused?;
    ended??;
    assert_that!(*client.session.load().borrow(), none());
    Ok(())
}
