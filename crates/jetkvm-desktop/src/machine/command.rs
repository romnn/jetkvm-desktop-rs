//! `jetkvm-desktop machine`: one power action from the command line, confirmed on a
//! terminal or by `--yes`, or the target's shell in the local terminal.

use std::io::{IsTerminal as _, Write as _};

use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_desktop_client::address::Endpoint;
use jetkvm_desktop_client::auth::{self, Login, LoginError};
use jetkvm_desktop_client::pairing::Code;
use jetkvm_desktop_client::pairing::viewer::Occupied;
use jetkvm_desktop_client::power::{Action, Offer, Power};
use jetkvm_desktop_client::session::{
    Acquaintance, Cipher, CloseReason, ConnectError, Destination, Expected, NoSession, Session,
    SessionEvent, SessionOptions, VideoCodecs,
};
use tokio::sync::mpsc;

use super::{question, terminal};
use crate::config::{Config, Target};
use crate::pairing::{Before, Failure, Keyring, KnownBy, KnownKey, PairOptions, Partner};
use crate::password_file::PasswordFile;
use crate::route::{Goal, Whom};

/// Powers the machine behind a JetKVM, or opens the shell of a target.
///
/// Connecting takes over from a window connected to the same device, even when a power
/// action is then cancelled.
#[derive(Debug, clap::Args)]
pub struct MachineOptions {
    #[command(subcommand)]
    command: MachineCommand,
}

#[derive(Debug, clap::Subcommand)]
enum MachineCommand {
    /// Presses the ATX extension's power button briefly, which starts the machine, puts it to
    /// sleep or shuts it down.
    PowerButton(ActionOptions),
    /// Holds the ATX extension's power button for 5 seconds, which cuts the machine's power.
    ForceOff(ActionOptions),
    /// Presses the ATX extension's reset button.
    Reset(ActionOptions),
    /// Switches the DC extension's supply on.
    DcOn(ActionOptions),
    /// Switches the DC extension's supply off.
    DcOff(ActionOptions),
    /// Sends a Wake-on-LAN packet to a machine in the device's settings.
    Wake {
        #[command(flatten)]
        options: ActionOptions,
        /// The machine to wake, by its name in the device's settings; needed with `--yes`, or
        /// when the device has several.
        #[arg(long)]
        device: Option<String>,
    },
    /// Opens the target's shell in this terminal, which needs OS Services on the target.
    Terminal {
        /// The name of a connection in the settings file, or the address of a JetKVM or of a target
        /// that runs OS Services itself, such as `jetkvm.local` or `office`.
        address: String,
        /// Connects to a computer in the place of whoever is connected there.
        /// Without it, the command then fails and says who that is.
        #[arg(long)]
        take_over: bool,
    },
    /// Pairs this viewer with a computer that runs OS Services, by the code that the computer shows.
    /// Whoever is connected there stays.
    Pair {
        /// The computer's address, such as `office`, or the name of its connection in the settings file.
        address: String,
        /// The 8 digits that the computer shows.
        code: Code,
    },
}

#[derive(Debug, clap::Args)]
struct ActionOptions {
    /// The name of a connection in the settings file, or the device's address, such as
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
        eyre::bail!("wake with --yes needs --device to name the machine");
    }
    let session = open(target, interactive, false, runtime)
        .wrap_err_with(|| format!("connecting to {} failed", target.route.name))?;
    let result = confirm_and_send(
        action,
        &target.route.address(),
        yes,
        device,
        &session,
        runtime,
    );
    session.close();
    runtime.block_on(session.closed());
    result
}

/// Opens a session for a machine command, logging in to a device with a password, and waits until it
/// takes calls.
///
/// Whoever is connected to a computer stays, unless this is to `take_over`.
pub(super) fn open(
    target: &Target,
    interactive: bool,
    take_over: bool,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<Session> {
    let attempt = Attempt {
        destination: target.route.main.destination()?,
        cipher: target.settings.cipher.unwrap_or_default(),
        login: None,
        replaces: None,
    };
    let keyring = &target.route.keyring;
    let connected = match runtime.block_on(connect(attempt.clone(), keyring)) {
        Err(Failure::NoSession(NoSession { reason, computer })) => match *reason {
            ConnectError::PasswordRequired { device } => {
                let file = target.route.password_file.as_ref();
                let login = log_in(&device, file, interactive, runtime)?;
                let destination = Destination {
                    addresses: vec![device.into()],
                    // Only a JetKVM asks for a password.
                    expected: Expected::JetKvm,
                };
                let attempt = Attempt {
                    destination,
                    login,
                    ..attempt
                };
                runtime.block_on(connect(attempt, keyring))
            }
            ConnectError::Occupied(by) if take_over => {
                let attempt = Attempt {
                    destination: Destination {
                        expected: Expected::Computer(computer),
                        ..attempt.destination
                    },
                    replaces: Some(by),
                    ..attempt
                };
                runtime.block_on(connect(attempt, keyring))
            }
            reason => Err(Failure::NoSession(NoSession {
                reason: Box::new(reason),
                computer,
            })),
        },
        connected => connected,
    };
    let (session, mut events) = connected.map_err(|failure| match failure {
        Failure::Files(err) => err,
        Failure::NoSession(NoSession { reason, .. }) => match *reason {
            ConnectError::NotPaired => not_paired("this viewer does not know the computer"),
            ConnectError::Ended(CloseReason::NotKnown) => {
                not_paired("the computer does not know this viewer")
            }
            reason @ ConnectError::Occupied(_) => {
                eyre::eyre!("{reason}, and --take-over connects in their place")
            }
            reason => reason.into(),
        },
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

/// One attempt to connect for a machine command.
#[derive(Debug, Clone)]
pub(super) struct Attempt {
    pub destination: Destination,
    pub cipher: Cipher,
    pub login: Option<Login>,
    /// Who has to leave for it.
    pub replaces: Option<Occupied>,
}

pub(super) async fn connect(
    attempt: Attempt,
    keyring: &Keyring,
) -> Result<(Session, mpsc::UnboundedReceiver<SessionEvent>), Failure> {
    let Attempt {
        destination,
        cipher,
        login,
        replaces,
    } = attempt;
    // A closed receiver makes the session discard the video.
    let (video, _) = std::sync::mpsc::sync_channel(1);
    let options = SessionOptions {
        cipher,
        acquaintance: Acquaintance {
            take_over: replaces,
            ..Acquaintance::default()
        },
        destination,
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        video_from_computer: false,
        login,
        statistics: false,
        tap: None,
    };
    keyring.connect(options, video, None).await
}

/// Pairs with the computer at `address` by the `code` that it shows.
fn pair(
    config: &Config,
    address: &str,
    code: Code,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let route = config.find(address)?.route;
    let Goal { addresses, whom } = route.to_computer().clone();
    let before = match whom {
        Whom::Unclear(reason) => eyre::bail!("{reason}"),
        Whom::Anybody | Whom::JetKvm | Whom::Computer(None) => Before::Nothing,
        Whom::Computer(Some(KnownKey { key, by })) => match by {
            KnownBy::Code => Before::Replaced(key),
            // That this viewer knows the computer does not mean that the computer knows this viewer.
            KnownBy::Settings { .. } => Before::Same(key),
        },
    };
    let options = PairOptions {
        partner: Partner { addresses, before },
        code,
    };
    let paired = runtime
        .block_on(route.keyring.pair(options))
        .wrap_err_with(|| format!("pairing with {address} failed"))?;
    println!("paired with {}", paired.name);
    Ok(())
}

/// Logs in to the device with the password from its file, or else asks for it on the terminal, without
/// echo.
fn log_in(
    device: &Endpoint,
    file: Option<&PasswordFile>,
    interactive: bool,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<Option<Login>> {
    let log_in = |password: String| match runtime.block_on(auth::login(device, &password)) {
        Ok(login) => Ok(Some(login)),
        // A device whose password was removed meanwhile needs no login.
        Err(LoginError::NoPassword) => Ok(None),
        Err(err) => Err(err),
    };
    if let Some(file) = file {
        let problem = match file.read() {
            Ok(password) => match log_in(password) {
                Err(LoginError::Refused(refusal)) => {
                    eyre::eyre!("the password file did not work: {refusal}")
                }
                outcome => return outcome.wrap_err("logging in failed"),
            },
            Err(err) => err,
        };
        if !interactive {
            return Err(problem);
        }
        eprintln!("{problem:#}");
    }
    if !interactive {
        eyre::bail!(
            "the device requires a password, which this command takes from the `password-file` of a \
             connection, or asks for on a terminal"
        );
    }
    let password = rpassword::prompt_password(format!("Password for {device}: "))
        .wrap_err("reading the password failed")?;
    log_in(password).wrap_err("logging in failed")
}

fn confirm_and_send(
    action: MachineAction,
    address: &str,
    yes: bool,
    device: Option<&str>,
    session: &Session,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let power = runtime
        .block_on(Power::fetch(session))
        .wrap_err("reading the device's power controls failed")?;
    let offer = choose(&power.offers(), action, device)?;
    let (title, text) = question(&offer, address);
    if !yes && !confirmed(&format!("{title} {text}"))? {
        eyre::bail!("cancelled, nothing was sent");
    }
    runtime.block_on(offer.take(session)).wrap_err(
        "the outcome is unknown: the action may have been taken, check the machine before \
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
            "the device does not offer {}, only: {}",
            action.name(),
            offered(offers)
        ),
        ([], Some(name)) => eyre::bail!(
            "no machine to wake is named {name}, only: {}",
            wake_names(offers)
        ),
        (_, None) => eyre::bail!(
            "the device wakes several machines, name one with --device: {}",
            wake_names(offers)
        ),
        (_, Some(name)) => eyre::bail!("several machines to wake are named {name}"),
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
    use googletest::prelude::*;
    use indoc::formatdoc;
    use jetkvm_desktop_client::pairing::KeyPair;
    use jetkvm_desktop_client::power::{Extension, WakeOnLanDevice};
    use jetkvm_desktop_device::{Computer, Device, DeviceOptions};
    use std::collections::HashMap;
    use std::sync::Arc;
    use tempfile::TempDir;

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
        assert_that!(another.connections().paired, is_empty());

        let own = config(&key, &data)?;
        pair(&own, "office", code, &runtime).or_fail()?;
        assert_that!(own.connections().paired, elements_are![eq(&key.public())]);
        Ok(())
    }

    /// An action the hardware does not have is refused with what it has.
    #[test]
    fn refuses_what_is_not_offered() {
        let atx = offers(Some(Extension::Atx), &[]);
        assert_that!(
            choose(&atx, MachineAction::DcOff, None),
            err(displays_as(eq(
                "the device does not offer dc-off, only: power-button, force-off, reset"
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
                "the device does not offer reset, only: nothing"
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
                "the device wakes several machines, name one with --device: nas, desk, lab, lab"
            )))
        );
        assert_that!(
            choose(&several, MachineAction::Wake, Some("desk")).map(|offer| woken(&offer)),
            ok(eq("desk"))
        );
        assert_that!(
            choose(&several, MachineAction::Wake, Some("printer")),
            err(displays_as(eq(
                "no machine to wake is named printer, only: nas, desk, lab, lab"
            )))
        );
        assert_that!(
            choose(&several, MachineAction::Wake, Some("lab")),
            err(displays_as(eq("several machines to wake are named lab")))
        );
    }
}
