//! `jetkvm-desktop machine`: one power action from the command line, confirmed on a
//! terminal or by `--yes`, or the target's shell in the local terminal.

use std::io::{IsTerminal as _, Write as _};

use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::address::Endpoint;
use jetkvm_desktop_client::auth::{self, Login, LoginError};
use jetkvm_desktop_client::pairing::viewer::Occupied;
use jetkvm_desktop_client::pairing::{Code, Password};
use jetkvm_desktop_client::power::{Action, Offer, Power};
use jetkvm_desktop_client::session::{
    Acquaintance, Cipher, CloseReason, ConnectError, Destination, Expected, Session, SessionEvent,
    SessionOptions, VideoCodecs,
};
use tokio::sync::mpsc;

use super::{question, terminal};
use crate::config::{Config, Target};
use crate::pairing::{Failure, Keyring, PairOptions};
use crate::password_file::PasswordFile;
use crate::terminal_password::{self, Prompt};

/// Powers the computer behind a JetKVM, or opens the computer's shell.
///
/// Connecting takes over from a viewer connected to the same JetKVM, even when a power
/// action is then cancelled.
#[derive(Debug, clap::Args)]
pub struct MachineOptions {
    #[command(subcommand)]
    command: MachineCommand,
}

#[derive(Debug, clap::Subcommand)]
enum MachineCommand {
    /// Presses the ATX extension's power button briefly, which starts the computer, puts it to
    /// sleep or shuts it down.
    PowerButton(ActionOptions),
    /// Holds the ATX extension's power button for 5 seconds, which cuts the computer's power.
    ForceOff(ActionOptions),
    /// Presses the ATX extension's reset button.
    Reset(ActionOptions),
    /// Switches the DC extension's supply on.
    DcOn(ActionOptions),
    /// Switches the DC extension's supply off.
    DcOff(ActionOptions),
    /// Sends a Wake-on-LAN packet to a computer in the JetKVM's settings.
    Wake {
        #[command(flatten)]
        options: ActionOptions,
        /// The computer to wake, by its name in the JetKVM's settings.
        /// Needed with `--yes` or when the JetKVM has several.
        #[arg(long, value_name = "COMPUTER")]
        device: Option<String>,
    },
    /// Opens the computer's shell in this terminal, which needs OS Services on the computer.
    Terminal {
        /// The name of a connection in the settings file, or the address of a JetKVM or of a computer
        /// that runs OS Services itself, such as `jetkvm.local` or `office`.
        address: String,
        /// Connects to a computer in the place of whoever is connected there.
        /// Without it, the command then fails and says who that is.
        #[arg(long)]
        take_over: bool,
    },
    /// Pairs this viewer with a computer that runs OS Services, by the code that the computer shows.
    /// Whoever is connected there stays.
    ///
    /// It opens no session, so `--cipher` does not count here.
    Pair {
        /// The computer's address, such as `office`, or the name of its connection in the settings file.
        address: String,
        /// The 8 digits that the computer shows.
        code: Code,
    },
}

#[derive(Debug, clap::Args)]
struct ActionOptions {
    /// The name of a connection in the settings file, or the JetKVM's address, such as
    /// `jetkvm.local` or the URL of its web page, `http://jetkvm.local/`.
    address: String,
    /// Sends without asking, which is required without a terminal.
    #[arg(long)]
    yes: bool,
}

/// A power action, as the command line names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MachineAction {
    PowerButton,
    ForceOff,
    Reset,
    DcOn,
    DcOff,
    Wake,
}

impl MachineAction {
    fn of(action: &Action) -> Self {
        match action {
            Action::PowerButton => Self::PowerButton,
            Action::ForceOff => Self::ForceOff,
            Action::Reset => Self::Reset,
            Action::DcOn => Self::DcOn,
            Action::DcOff => Self::DcOff,
            Action::Wake(_) => Self::Wake,
        }
    }

    /// The name of its subcommand.
    fn name(self) -> &'static str {
        match self {
            Self::PowerButton => "power-button",
            Self::ForceOff => "force-off",
            Self::Reset => "reset",
            Self::DcOn => "dc-on",
            Self::DcOff => "dc-off",
            Self::Wake => "wake",
        }
    }
}

impl MachineOptions {
    /// Returns the name or the address that the command is for.
    #[cfg(test)]
    pub fn address(&self) -> &str {
        match &self.command {
            MachineCommand::PowerButton(options)
            | MachineCommand::ForceOff(options)
            | MachineCommand::Reset(options)
            | MachineCommand::DcOn(options)
            | MachineCommand::DcOff(options)
            | MachineCommand::Wake { options, .. } => &options.address,
            MachineCommand::Terminal { address, .. } | MachineCommand::Pair { address, .. } => {
                address
            }
        }
    }
}

/// Runs the subcommand on `runtime`, on a device `config` names or one at an address.
///
/// # Errors
///
/// Fails when the power action was not sent for certain, or the shell could not be opened.
pub fn run(
    options: &MachineOptions,
    config: &Config,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let MachineOptions { command } = options;
    let (action, options, device) = match command {
        MachineCommand::PowerButton(options) => (MachineAction::PowerButton, options, None),
        MachineCommand::ForceOff(options) => (MachineAction::ForceOff, options, None),
        MachineCommand::Reset(options) => (MachineAction::Reset, options, None),
        MachineCommand::DcOn(options) => (MachineAction::DcOn, options, None),
        MachineCommand::DcOff(options) => (MachineAction::DcOff, options, None),
        MachineCommand::Wake { options, device } => {
            (MachineAction::Wake, options, device.as_deref())
        }
        MachineCommand::Terminal { address, take_over } => {
            return terminal::run(&config.find(address)?, *take_over, runtime);
        }
        MachineCommand::Pair { address, code } => {
            return pair(config, address, code.clone(), runtime);
        }
    };
    let ActionOptions { address, yes } = options;
    act(action, &config.find(address)?, *yes, device, runtime)
}

/// Connects, asks, and sends the action once, on `runtime`.
///
/// # Errors
///
/// Fails when there is neither a terminal nor `--yes`, `--yes` would wake an unnamed
/// machine, the device cannot be reached or does not offer the action, the user does not
/// confirm, or the outcome is unknown.
fn act(
    action: MachineAction,
    target: &Target,
    yes: bool,
    device: Option<&str>,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    // The question goes to the terminal on stderr and the answer comes from stdin.
    let interactive = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    if !yes && !interactive {
        eyre::bail!("there is no terminal to confirm on, pass --yes to send without asking");
    }
    // Unattended, the machine to wake is named, never taken from the device's settings.
    if yes && action == MachineAction::Wake && device.is_none() {
        eyre::bail!("wake with --yes needs --device to name the computer");
    }
    let session = open(target, terminal_password::prompt(), false, runtime)
        .wrap_err_with(|| format!("connecting to {} failed", target.route.name))?;
    let result = confirm_and_send(action, target, yes, device, &session, runtime);
    session.close();
    runtime.block_on(session.closed());
    result
}

/// Opens a session for a machine command, and waits until it takes calls.
///
/// The `prompt` asks for the password of a JetKVM or a computer that has one, and there is none without a
/// terminal.
/// Whoever is connected to a computer stays, unless this is to `take_over`.
pub(super) fn open(
    target: &Target,
    prompt: Option<Prompt<'_>>,
    mut take_over: bool,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<Session> {
    let mut attempt = Attempt {
        destination: target.route.main.destination()?,
        cipher: target.settings.cipher.unwrap_or_default(),
        login: None,
        password: None,
        replaces: None,
    };
    let keyring = &target.route.keyring;
    let connected = loop {
        match runtime.block_on(connect(&mut attempt, keyring)) {
            Err(Failure::NoSession(ConnectError::PasswordRequired { device })) => {
                let file = target.route.password_file.as_ref();
                attempt.login = log_in(&device, file, prompt, runtime)?;
                attempt.destination = Destination {
                    addresses: vec![device.into()],
                    // Only a JetKVM asks for a login.
                    expected: Expected::JetKvm,
                };
                break runtime.block_on(connect(&mut attempt, keyring));
            }
            Err(Failure::NoSession(ConnectError::ComputerPasswordRequired)) => {
                attempt.password = Some(ask_for_password(&target.route.name, prompt)?);
            }
            // Whoever is there by the next attempt was not meant.
            Err(Failure::NoSession(ConnectError::Occupied(by))) if take_over => {
                take_over = false;
                attempt.replaces = Some(by);
            }
            connected => break connected,
        }
    };
    let (session, mut events) = connected.map_err(|failure| match failure {
        Failure::Files(err) => err,
        Failure::NoSession(ConnectError::NotPaired) => {
            not_paired("this viewer does not know the computer")
        }
        Failure::NoSession(ConnectError::Ended(CloseReason::NotKnown)) => {
            not_paired("the computer does not know this viewer")
        }
        Failure::NoSession(err @ ConnectError::Occupied(_)) => {
            eyre::eyre!("{err}, and --take-over connects in their place")
        }
        Failure::NoSession(err) => err.into(),
    })?;
    runtime.block_on(async {
        loop {
            match events.recv().await {
                Some(SessionEvent::InputReady) => return Ok(()),
                Some(SessionEvent::Closed(reason)) => {
                    eyre::bail!("the session ended: {reason}")
                }
                Some(_) => {}
                None => eyre::bail!("the session ended"),
            }
        }
    })?;
    Ok(session)
}

fn not_paired(what: &str) -> eyre::Report {
    eyre::eyre!(
        "{what}. Have it show a code, and pair with `jetkvm-desktop machine pair <address> <code>`"
    )
}

/// An attempt to connect for a machine command.
#[derive(Debug)]
pub(super) struct Attempt {
    pub destination: Destination,
    pub cipher: Cipher,
    pub login: Option<Login>,
    /// The password of the computer, until that refuses it.
    pub password: Option<Password>,
    /// Who has to leave for it.
    pub replaces: Option<Occupied>,
}

/// Connects, after which the `attempt` expects the computer that it was about.
pub(super) async fn connect(
    attempt: &mut Attempt,
    keyring: &Keyring,
) -> Result<(Session, mpsc::UnboundedReceiver<SessionEvent>), Failure> {
    // A closed receiver makes the session discard the video.
    let (video, _) = std::sync::mpsc::sync_channel(1);
    let mut options = SessionOptions {
        cipher: attempt.cipher,
        acquaintance: Acquaintance {
            take_over: attempt.replaces.take(),
            password: attempt.password.take(),
            ..Acquaintance::default()
        },
        destination: attempt.destination.clone(),
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        video_from_computer: false,
        login: attempt.login.clone(),
        statistics: false,
        tap: None,
    };
    let connected = keyring.connect(&mut options, video, None).await;
    attempt.destination = options.destination;
    attempt.password = options.acquaintance.password;
    connected
}

/// Pairs with the computer at `address` by the `code` that it shows.
fn pair(
    config: &Config,
    address: &str,
    code: Code,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let options = PairOptions {
        partner: config.partner(address)?,
        code,
    };
    let paired = runtime
        .block_on(config.keyring().pair(options))
        .wrap_err_with(|| format!("pairing with {address} failed"))?;
    println!("paired with {}", paired.name);
    Ok(())
}

/// Asks for the password of the computer called `name`.
fn ask_for_password(name: &str, prompt: Option<Prompt<'_>>) -> eyre::Result<Password> {
    let Some(prompt) = prompt else {
        eyre::bail!("the computer requires a password, which this command asks for on a terminal");
    };
    let typed = terminal_password::ask(prompt, &format!("Password for viewers of {name}: "))?;
    Ok(Password::new(&typed)?)
}

/// Logs in to the device with the password from its file, or else asks for it.
fn log_in(
    device: &Endpoint,
    file: Option<&PasswordFile>,
    prompt: Option<Prompt<'_>>,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<Option<Login>> {
    let log_in = |password: &str| match runtime.block_on(auth::login(device, password)) {
        Ok(login) => Ok(Some(login)),
        // A device whose password was removed meanwhile needs no login.
        Err(LoginError::NoPassword) => Ok(None),
        Err(err) => Err(err),
    };
    if let Some(file) = file {
        let problem = match file.read() {
            Ok(password) => match log_in(&password) {
                Err(LoginError::Refused(refusal)) => {
                    eyre::eyre!("the password file did not work: {refusal}")
                }
                outcome => return outcome.wrap_err("logging in failed"),
            },
            Err(err) => err,
        };
        if prompt.is_none() {
            return Err(problem);
        }
        eprintln!("{problem:#}");
    }
    let Some(prompt) = prompt else {
        eyre::bail!(
            "the JetKVM requires a password, which this command takes from the `password-file` of a \
             connection, or asks for on a terminal"
        );
    };
    let text = format!("Password for the JetKVM at {device}: ");
    let password = terminal_password::ask(prompt, &text)?;
    log_in(&password).wrap_err("logging in failed")
}

fn confirm_and_send(
    action: MachineAction,
    target: &Target,
    yes: bool,
    device: Option<&str>,
    session: &Session,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let power = runtime
        .block_on(Power::fetch(session))
        .wrap_err("reading the power controls failed. This command requires a JetKVM")?;
    let offer = choose(&power.offers(), action, device)?;
    let name = if target.route.names_computer() {
        &target.route.name
    } else {
        "the computer"
    };
    let (title, text) = question(&offer, name, &target.route.address());
    if !yes && !confirmed(&format!("{title} {text}"))? {
        eyre::bail!("cancelled, nothing was sent");
    }
    runtime.block_on(offer.take(session)).wrap_err(
        "the outcome is unknown: the action may have been taken, check the computer before \
         trying again",
    )?;
    println!("sent");
    Ok(())
}

/// Picks the offer of `action`, and for `wake` the machine named `device`, which may be
/// left out when the device wakes only one.
fn choose(offers: &[Offer], action: MachineAction, device: Option<&str>) -> eyre::Result<Offer> {
    let matching: Vec<&Offer> = offers
        .iter()
        .filter(|offer| MachineAction::of(offer.action()) == action)
        .filter(|offer| match (offer.action(), device) {
            (Action::Wake(candidate), Some(name)) => candidate.name == name,
            _ => true,
        })
        .collect();
    match (matching.as_slice(), device) {
        ([offer], _) => Ok((*offer).clone()),
        ([], None) => eyre::bail!(
            "the JetKVM does not offer {}, only: {}",
            action.name(),
            offered(offers)
        ),
        ([], Some(name)) => eyre::bail!(
            "no computer to wake is named {name}, only: {}",
            wake_names(offers)
        ),
        (_, None) => eyre::bail!(
            "the JetKVM wakes several computers, name one with --device: {}",
            wake_names(offers)
        ),
        (_, Some(name)) => eyre::bail!("several computers to wake are named {name}"),
    }
}

/// The command-line names of the offered actions.
fn offered(offers: &[Offer]) -> String {
    let mut names = Vec::new();
    for offer in offers {
        let name = MachineAction::of(offer.action()).name();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        "nothing".into()
    } else {
        names.join(", ")
    }
}

fn wake_names(offers: &[Offer]) -> String {
    offers
        .iter()
        .filter_map(|offer| match offer.action() {
            Action::Wake(device) => Some(device.name.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Asks `question` on stderr and reads the answer from stdin, both terminals; only `y` or
/// `yes` confirms, and anything else, an empty line or the end of input cancel.
fn confirmed(question: &str) -> eyre::Result<bool> {
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "yes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::pairing::{Folder, Key};
    use googletest::prelude::*;
    use indoc::formatdoc;
    use jetkvm_desktop_client::pairing::KeyPair;
    use jetkvm_desktop_client::pairing::service::PasswordRegistration;
    use jetkvm_desktop_client::power::{Extension, WakeOnLanDevice};
    use jetkvm_desktop_device::{Computer, Device, DeviceOptions};
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use zeroize::Zeroizing;

    fn offers(extension: Option<Extension>, names: &[&str]) -> Vec<Offer> {
        Power {
            extension,
            wake_on_lan: names
                .iter()
                .map(|&name| WakeOnLanDevice {
                    name: name.into(),
                    mac_address: "00:11:22:33:44:55".into(),
                    broadcast_ip: None,
                })
                .collect(),
        }
        .offers()
    }

    /// A computer whose key is in the settings may still have to get to know this viewer, and a code pairs with
    /// no other one there.
    #[test]
    fn a_declared_computer_pairs_as_itself() -> googletest::Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        let (key, code) = (Arc::new(KeyPair::generate()), Code::random());
        let options = DeviceOptions {
            computer: Some(Computer {
                key: Arc::clone(&key),
                viewers: Some(HashMap::new()),
                code: Some(code.clone()),
                ..Computer::default()
            }),
            ..DeviceOptions::default()
        };
        let device = runtime.block_on(Device::start(options))?;
        let config = |key: &KeyPair, data: &TempDir| {
            let text = formatdoc! {r#"
                [connections.office]
                direct = "{}"
                key = "{}"
            "#, device.address(), key.public()};
            Config::for_test(&text, data.path()).or_fail()
        };

        let data = tempfile::tempdir()?;
        let another = config(&KeyPair::generate(), &data)?;
        let refused = pair(&another, "office", code.clone(), &runtime);
        assert_that!(refused, err(anything()));
        let another = config(&KeyPair::generate(), &data)?;
        assert_that!(another.connections().paired, is_empty());

        let own = config(&key, &data)?;
        pair(&own, "office", code, &runtime).or_fail()?;
        let own = config(&key, &data)?;
        assert_that!(own.connections().paired, elements_are![eq(&key.public())]);
        Ok(())
    }

    /// A command asks for the password of a computer before it hears who is connected there, and once.
    #[gtest]
    fn a_command_asks_for_the_password_of_a_computer() -> googletest::Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        let key = Arc::new(KeyPair::generate());
        let options = DeviceOptions {
            computer: Some(Computer {
                key: Arc::clone(&key),
                password: Some(PasswordRegistration::new(&Password::new("open sesame")?)),
                ..Computer::default()
            }),
            ..DeviceOptions::default()
        };
        let mut device = runtime.block_on(Device::start(options))?;
        let address = device.address();
        runtime.spawn(async move {
            let mut viewer = device.accept().await;
            while let Some(current) = &mut viewer {
                while current.next().await.is_some() {}
                viewer = device.accept().await;
            }
        });
        let open_from =
            |data: &TempDir, prompt: Option<Prompt<'_>>, take_over| -> googletest::Result<_> {
                let text = formatdoc! {r#"
                [connections.office]
                direct = "{address}"
                key = "{}"
            "#, key.public()};
                let config = Config::for_test(&text, data.path()).or_fail()?;
                let target = config.find("office").or_fail()?;
                Ok(open(&target, prompt, take_over, &runtime).map_err(|err| format!("{err:#}")))
            };
        let asked = Cell::new(0);
        let types = |text: &'static str| {
            let asked = &asked;
            move |_: &str| {
                asked.set(asked.get() + 1);
                Ok(Zeroizing::new(text.into()))
            }
        };
        let (right, wrong) = (types("open sesame"), types("open says me"));

        let (laptop, tablet) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let _laptop = open_from(&laptop, Some(&right), false)?.or_fail()?;
        for (prompt, take_over, asks, refusal) in [
            (
                None,
                true,
                0,
                "requires a password, which this command asks for on a terminal",
            ),
            (
                Some(&wrong as Prompt<'_>),
                true,
                1,
                "the password of the computer did not work",
            ),
            (
                Some(&right),
                false,
                1,
                "--take-over connects in their place",
            ),
        ] {
            asked.set(0);
            let refused = open_from(&tablet, prompt, take_over)?.err();
            expect_that!(refused, some(contains_substring(refusal)));
            expect_that!(asked.get(), eq(asks), "{refusal}");
        }
        asked.set(0);
        expect_that!(open_from(&tablet, Some(&right), true)?.err(), none());
        expect_that!(asked.get(), eq(1));
        Ok(())
    }

    /// With a password of this viewer, a command asks for that first and calls each of the two something else,
    /// and before that is right, it reaches no computer.
    #[gtest]
    fn a_command_asks_for_the_password_of_the_viewer_first() -> googletest::Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        let key = Arc::new(KeyPair::generate());
        let options = DeviceOptions {
            computer: Some(Computer {
                key: Arc::clone(&key),
                password: Some(PasswordRegistration::new(&Password::new("open sesame")?)),
                ..Computer::default()
            }),
            ..DeviceOptions::default()
        };
        let mut device = runtime.block_on(Device::start(options))?;
        let data = tempfile::tempdir()?;
        let folder = Folder::for_test(data.path());
        folder
            .save_key(None, &KeyPair::generate(), Some("tulip"))
            .or_fail()?;
        let settings = data.path().join("config.toml");
        let text = formatdoc! {r#"
            [connections.office]
            direct = "{}"
            key = "{}"
        "#, device.address(), key.public()};
        std::fs::write(&settings, text)?;

        let asked = RefCell::new(Vec::new());
        let command = |own: &str, prompt: bool| {
            let types = |text: &str| {
                asked.borrow_mut().push(text.to_owned());
                let is_own = text.contains("on this computer");
                Ok(Zeroizing::new(
                    if is_own { own } else { "open sesame" }.to_owned(),
                ))
            };
            let prompt = prompt.then_some(&types as Prompt<'_>);
            let run = || -> eyre::Result<Session> {
                let unlocked = terminal_password::open(Key::find(folder.clone())?, prompt)?;
                let config = Config::read(Some(settings.clone()), unlocked, Settings::default())?;
                open(&config.find("office")?, prompt, false, &runtime)
            };
            run().map_err(|err| format!("{err:#}"))
        };
        expect_that!(
            command("tulip", false).err(),
            some(contains_substring(
                "the viewer on this computer has a password, which this command asks for on a terminal"
            ))
        );
        expect_that!(
            command("open sesame", true).err(),
            some(eq("the password of the viewer did not work"))
        );
        let reached = runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(100), device.accept()).await
        });
        expect_that!(reached.is_err(), eq(true));

        asked.borrow_mut().clear();
        runtime.spawn(async move {
            if let Some(mut viewer) = device.accept().await {
                while viewer.next().await.is_some() {}
            }
        });
        expect_that!(command("tulip", true).err(), none());
        expect_that!(
            *asked.borrow(),
            elements_are![
                eq("Password of the viewer on this computer: "),
                eq("Password for viewers of office: ")
            ]
        );
        Ok(())
    }

    /// A JetKVM that refuses signaling, and says that it has no password, is asked for a session once more and
    /// not for ever.
    #[gtest]
    fn a_command_logs_in_once() -> googletest::Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0"))?;
        let address = listener.local_addr()?;
        let requests = runtime.spawn(async move {
            let mut heads = Vec::new();
            // It gives up on a viewer that does not.
            while heads.len() < 8 {
                let accepted = tokio::time::timeout(Duration::from_secs(1), listener.accept());
                let Ok(accepted) = accepted.await else {
                    break;
                };
                let (mut stream, _) = accepted?;
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") && !request.ends_with(b"}") {
                    stream.read_buf(&mut request).await?;
                }
                let is_login = request.starts_with(b"POST");
                let status = if is_login {
                    "400 Bad Request"
                } else {
                    "401 Unauthorized"
                };
                let answer = format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\n\r\n");
                stream.write_all(answer.as_bytes()).await?;
                heads.push(if is_login { "login" } else { "session" });
            }
            std::io::Result::Ok(heads)
        });
        let data = tempfile::tempdir()?;
        let text = formatdoc! {r#"
            [connections.office]
            address = "{address}"
        "#};
        let config = Config::for_test(&text, data.path()).or_fail()?;
        let prompt: Prompt<'_> = &|_| Ok(Zeroizing::new("open sesame".into()));
        let opened = open(
            &config.find("office").or_fail()?,
            Some(prompt),
            false,
            &runtime,
        );
        let refused = opened.err().map(|err| format!("{err:#}"));
        expect_that!(
            refused,
            some(contains_substring("the JetKVM requires a password"))
        );
        let requests = runtime.block_on(requests)??;
        expect_that!(
            requests,
            elements_are![eq(&"session"), eq(&"login"), eq(&"session")]
        );
        Ok(())
    }

    /// An action the hardware does not have is refused with what it has.
    #[test]
    fn refuses_what_is_not_offered() {
        let atx = offers(Some(Extension::Atx), &[]);
        assert_that!(
            choose(&atx, MachineAction::DcOff, None),
            err(displays_as(eq(
                "the JetKVM does not offer dc-off, only: power-button, force-off, reset"
            )))
        );
        assert_that!(
            choose(&atx, MachineAction::ForceOff, None),
            ok(predicate(
                |offer: &Offer| *offer.action() == Action::ForceOff
            ))
        );
        assert_that!(
            choose(&offers(None, &[]), MachineAction::Reset, None),
            err(displays_as(eq(
                "the JetKVM does not offer reset, only: nothing"
            )))
        );
    }

    /// The command line takes each action under the name the messages use, `--device` only to
    /// wake, and the terminal without either flag.
    #[gtest]
    fn every_action_is_a_subcommand() {
        #[derive(Debug, clap::Parser)]
        struct Cli {
            #[command(flatten)]
            options: MachineOptions,
        }
        let parses = |arguments: &[&str]| {
            <Cli as clap::Parser>::try_parse_from([&["machine"], arguments].concat()).is_ok()
        };
        for action in [
            "power-button",
            "force-off",
            "reset",
            "dc-on",
            "dc-off",
            "wake",
        ] {
            expect_true!(parses(&[action, "192.168.1.50", "--yes"]));
            expect_that!(
                parses(&[action, "192.168.1.50", "--device", "nas"]),
                eq(action == "wake")
            );
        }
        expect_true!(parses(&["terminal", "192.168.1.50"]));
        expect_false!(parses(&["terminal", "192.168.1.50", "--yes"]));
    }

    /// One machine to wake needs no name; of several, `--device` picks one, and a name two
    /// of them share picks none.
    #[test]
    fn wake_needs_one_unambiguous_machine() {
        let woken = |offer: &Offer| match offer.action() {
            Action::Wake(device) => device.name.clone(),
            _ => String::new(),
        };
        let one = offers(None, &["nas"]);
        assert_that!(
            choose(&one, MachineAction::Wake, None).map(|offer| woken(&offer)),
            ok(eq("nas"))
        );

        let several = offers(Some(Extension::Atx), &["nas", "desk", "lab", "lab"]);
        assert_that!(
            choose(&several, MachineAction::Wake, None),
            err(displays_as(eq(
                "the JetKVM wakes several computers, name one with --device: nas, desk, lab, lab"
            )))
        );
        assert_that!(
            choose(&several, MachineAction::Wake, Some("desk")).map(|offer| woken(&offer)),
            ok(eq("desk"))
        );
        assert_that!(
            choose(&several, MachineAction::Wake, Some("printer")),
            err(displays_as(eq(
                "no computer to wake is named printer, only: nas, desk, lab, lab"
            )))
        );
        assert_that!(
            choose(&several, MachineAction::Wake, Some("lab")),
            err(displays_as(eq("several computers to wake are named lab")))
        );
    }
}
