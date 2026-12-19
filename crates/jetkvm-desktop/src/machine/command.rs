//! `jetkvm-desktop machine`: one power action from the command line, confirmed on a
//! terminal or by `--yes`.

use std::io::{IsTerminal as _, Write as _};

use clap::ValueEnum as _;
use color_eyre::eyre::{self, WrapErr as _};
use jetkvm_client::power::{Action, Offer, Power};
use jetkvm_client::session::{Session, SessionEvent, SessionOptions, VideoCodecs};

use super::question;

/// Sends one power action to the machine behind a device, after confirmation.
///
/// Connecting takes over from a window connected to the same device, even when the action
/// is then cancelled.
#[derive(Debug, clap::Args)]
pub struct MachineOptions {
    /// The action: the ATX extension's `power-button` (a short press, which starts the
    /// machine, puts it to sleep or shuts it down), `force-off` (holding the power button)
    /// and `reset`, the DC extension's `dc-on` and `dc-off`, or a Wake-on-LAN `wake`.
    action: MachineAction,
    /// The device's address, such as `192.168.1.50` or `jetkvm.local`.
    address: String,
    /// The machine to wake, by its name in the device's settings; needed when the device
    /// has several.
    #[arg(long)]
    device: Option<String>,
    /// Sends without asking, which is required without a terminal.
    #[arg(long)]
    yes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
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

    /// The name it has on the command line.
    fn name(self) -> String {
        self.to_possible_value()
            .map(|value| value.get_name().to_owned())
            .unwrap_or_default()
    }
}

/// Connects, asks, and sends the action once, on `runtime`.
///
/// # Errors
///
/// Fails when there is neither a terminal nor `--yes`, the device cannot be reached or
/// does not offer the action, the user does not confirm, or the outcome is unknown.
pub fn run(options: &MachineOptions, runtime: &tokio::runtime::Runtime) -> eyre::Result<()> {
    if !options.yes && !std::io::stdin().is_terminal() {
        eyre::bail!("there is no terminal to confirm on, pass --yes to send without asking");
    }
    let session = runtime
        .block_on(connect(&options.address))
        .wrap_err_with(|| format!("connecting to {} failed", options.address))?;
    let result = confirm_and_send(options, &session, runtime);
    session.close();
    runtime.block_on(session.closed());
    result
}

/// Opens a session without video and waits until it takes calls.
async fn connect(address: &str) -> eyre::Result<Session> {
    // A closed receiver makes the session discard the video.
    let (video, _) = std::sync::mpsc::sync_channel(1);
    let options = SessionOptions {
        address: address.into(),
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        login: None,
    };
    let (session, mut events) = Session::connect(options, video).await?;
    loop {
        match events.recv().await {
            Some(SessionEvent::InputReady) => return Ok(session),
            Some(SessionEvent::Closed(reason)) => eyre::bail!("the session ended: {reason:?}"),
            Some(_) => {}
            None => eyre::bail!("the session ended"),
        }
    }
}

fn confirm_and_send(
    options: &MachineOptions,
    session: &Session,
    runtime: &tokio::runtime::Runtime,
) -> eyre::Result<()> {
    let MachineOptions {
        action,
        address,
        device,
        yes,
    } = options;
    let power = runtime
        .block_on(Power::fetch(session))
        .wrap_err("reading the device's power controls failed")?;
    let offer = choose(&power.offers(), *action, device.as_deref())?;
    if !yes && !confirmed(&question(&offer, address))? {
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
    if device.is_some() && action != MachineAction::Wake {
        eyre::bail!("--device names the machine to wake, and only goes with wake");
    }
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
    let mut names: Vec<String> = Vec::new();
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

/// Asks `question` on the terminal; only `y` or `yes` confirms, and anything else, an
/// empty line or the end of input cancel.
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
    use jetkvm_client::power::{Extension, WakeOnLanDevice};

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
            reading: None,
        }
        .offers()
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
        assert_that!(
            choose(&atx, MachineAction::Reset, Some("nas")),
            err(displays_as(contains_substring("only goes with wake")))
        );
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
