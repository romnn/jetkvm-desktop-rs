//! Power actions belong to the computer, the JetKVM or the local network.
//!
//! A confirmation ends with the offer it was opened for.
//! One power call at a time is in flight, never retried.

pub mod command;
mod console;
mod terminal;

cfg_select! {
    target_os = "macos" => {
        mod menu_bar;
        use menu_bar as menu;
    }
    _ => {
        mod no_menu_bar;
        use no_menu_bar as menu;
    }
}

use jetkvm_desktop_client::power::{
    Action, AtxState, DcState, DirectAction, Offer as HardwareOffer, Power, Reading, Wake,
};
use jetkvm_desktop_client::session::{CallError, Session};

use crate::audio::controls::Change;
use crate::computers::Go;
use crate::notices::Message;
use crate::press::Press;
use crate::tasks::Tasks;
use crate::{Hardware, UserEvent, WindowProxy};

pub use self::menu::{Menu, MenuPick, prepare_event_loop};

/// What the user picked in the menu bar.
#[derive(Debug)]
#[cfg_attr(
    not(target_os = "macos"),
    expect(dead_code, reason = "only macOS has a menu bar to pick from")
)]
pub enum Picked {
    Go(Go),
    Offer(Offer),
    SideWindow,
    Tvs,
    Audio(Change),
    Press(Press),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    JetKvm(HardwareOffer),
    Computer(DirectAction),
    Wake(Wake),
}

/// Only the local wake address outlives the direct session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direct {
    Connected(Option<Wake>),
    Disconnected(Option<Wake>),
}

impl Direct {
    pub fn offers(self) -> impl Iterator<Item = Offer> + Clone {
        use DirectAction::{Restart, Shutdown, Sleep};
        let (actions, wake): (&[DirectAction], _) = match self {
            Self::Connected(_) => (&[Restart, Sleep, Shutdown], None),
            Self::Disconnected(wake) => (&[], wake),
        };
        actions
            .iter()
            .copied()
            .map(Offer::Computer)
            .chain(wake.map(Offer::Wake))
    }
}

/// The power controls of the current computer, and what the user asked of them.
#[derive(Default)]
pub struct Machine {
    direct: Option<Direct>,
    /// What the device offers, once it has been read in the current session.
    offers: Option<Vec<HardwareOffer>>,
    /// The extension's latest report.
    reading: Option<Reading>,
    /// The action waiting for confirmation.
    pending: Option<Confirmation>,
    /// The ID of the next question.
    next_question: QuestionId,
    /// The last action sent.
    sent: Option<Sent>,
}

/// An action waiting for the user's answer.
struct Confirmation {
    id: QuestionId,
    offer: Offer,
}

/// Names one confirmation, so an answer never reaches another one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct QuestionId(pub u64);

/// The confirmation of an action, as the user reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: QuestionId,
    pub title: String,
    pub text: String,
    /// What the button that sends the action says.
    pub verb: String,
}

/// The power controls as the side window shows them.
#[derive(Debug, Clone)]
pub struct Controls {
    /// What the device offers, once it is known.
    pub offers: Option<Vec<HardwareOffer>>,
    pub direct: Option<Direct>,
    /// Whether they take clicks: not while a confirmation is open or a call is in flight.
    pub enabled: bool,
    pub question: Option<Question>,
    /// Whether the target's power is on, as far as the extension says.
    pub power: Option<bool>,
    /// What the extension reports, in words.
    pub state: &'static str,
    /// How the last action ended, or that it is being sent.
    pub last: Option<String>,
}

/// An action sent to the device.
pub struct Sent {
    pub label: String,
    /// `None` while the call is in flight, then the reason the outcome is unknown, if it is.
    pub outcome: Option<Result<(), String>>,
}

impl Machine {
    pub fn hardware_offers(&self) -> &[HardwareOffer] {
        self.offers.as_deref().unwrap_or_default()
    }

    pub fn set_direct(&mut self, direct: Option<Direct>) {
        if self.direct != direct {
            self.pending
                .take_if(|pending| !matches!(pending.offer, Offer::JetKvm(_)));
            self.direct = direct;
        }
    }

    pub fn disconnected(&mut self) {
        if let Some(Direct::Connected(wake)) = self.direct {
            self.set_direct(Some(Direct::Disconnected(wake)));
        }
    }

    /// Takes what the device offers, read once in a session.
    pub fn set_power(&mut self, power: &Power) {
        self.offers = Some(power.offers());
    }

    /// Takes the reading made as the session connected, unless the device pushed a newer
    /// one first.
    pub fn set_first_reading(&mut self, reading: Reading) {
        self.reading.get_or_insert(reading);
    }

    /// Takes a reading the device pushed.
    pub fn set_reading(&mut self, reading: Reading) {
        self.reading = Some(reading);
    }

    /// Forgets the session's controls, and closes its confirmation without sending.
    pub fn hardware_ended(&mut self) {
        self.offers = None;
        self.reading = None;
        self.pending
            .take_if(|pending| matches!(pending.offer, Offer::JetKvm(_)));
    }

    /// Only a current offer can open a question, and only while no other action is underway.
    pub fn ask(&mut self, offer: Offer) {
        let offered = match &offer {
            Offer::JetKvm(action) => self.hardware_offers().contains(action),
            _ => self
                .direct
                .is_some_and(|direct| direct.offers().any(|current| current == offer)),
        };
        if !offered || !self.enabled() {
            return;
        }
        let id = self.next_question;
        self.next_question = QuestionId(id.0 + 1);
        self.pending = Some(Confirmation { id, offer });
    }

    /// Returns the call that is in flight, as the user leaves.
    pub fn into_sending(self) -> Option<Sent> {
        self.sent.filter(|sent| sent.outcome.is_none())
    }

    /// Records how the call sent last ended.
    pub fn on_sent(&mut self, outcome: Result<(), String>) -> Option<Message> {
        let sent = self.sent.as_mut()?;
        let message = Message::power(&sent.label, outcome.is_ok());
        sent.outcome = Some(outcome);
        Some(message)
    }

    /// Takes the answer to `question`; returns the action to send once the user confirmed it.
    ///
    /// An answer to any other question than the open one does nothing.
    pub fn answer(&mut self, question: QuestionId, send: bool) -> Option<Offer> {
        let Confirmation { offer, .. } = self.pending.take_if(|pending| pending.id == question)?;
        send.then_some(offer)
    }

    /// Closes the confirmation, if one is open, without sending.
    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// Returns the controls as they are now.
    pub fn controls(&self, name: &str, address: &str) -> Controls {
        let (power, state) = match self.reading {
            None => (None, ""),
            Some(Reading::Atx(AtxState {
                responding: false, ..
            })) => (None, "Extension not responding"),
            Some(Reading::Atx(AtxState { power: true, .. })) => (Some(true), "Power LED on"),
            Some(Reading::Atx(AtxState { power: false, .. })) => (Some(false), "Power LED off"),
            Some(Reading::Dc(DcState { is_on: true })) => (Some(true), "Power supply on"),
            Some(Reading::Dc(DcState { is_on: false })) => (Some(false), "Power supply off"),
        };
        Controls {
            offers: self.offers.clone(),
            direct: self.direct,
            enabled: self.enabled(),
            question: self.pending.as_ref().map(|Confirmation { id, offer }| {
                let (title, text) = offer.question(name, address);
                Question {
                    id: *id,
                    title,
                    text,
                    verb: offer.label(),
                }
            }),
            power,
            state,
            last: self
                .sent
                .as_ref()
                .map(|Sent { label, outcome }| match outcome {
                    None => format!("{label}: sending"),
                    Some(Ok(())) => format!("{label}: sent"),
                    Some(Err(reason)) => {
                        format!("{label}: outcome unknown, check the computer. {reason}")
                    }
                }),
        }
    }

    /// Sends a confirmed action once and reports its outcome through [`UserEvent::PowerSent`].
    pub fn send(
        &mut self,
        offer: Offer,
        computer: Option<&Session>,
        hardware: Option<&Hardware>,
        tasks: &mut Tasks,
        window: &WindowProxy,
    ) {
        self.sent = Some(Sent {
            label: offer.label(),
            outcome: None,
        });
        let window = window.clone();
        let report = move |outcome| window.tell(UserEvent::PowerSent(outcome));
        match (offer, hardware, computer) {
            (Offer::JetKvm(action), Some(hardware), _) => {
                let session = hardware.session.clone();
                tasks.spawn_to_its_end(async move {
                    let result = action.take(&session).await;
                    report(result.map_err(|err| crate::connection::error_chain(&err)));
                });
            }
            (Offer::Computer(action), _, Some(session)) => {
                let session = session.clone();
                tasks.spawn_to_its_end(async move {
                    let result = action.take(&session).await;
                    report(result.map_err(|err| match err {
                        CallError::Rpc(reason) => reason.message,
                        _ => "No answer arrived from the computer.".into(),
                    }));
                });
            }
            (Offer::Wake(wake), _, _) => {
                tasks.spawn_to_its_end(async move {
                    let result = tokio::task::spawn_blocking(move || wake.send()).await;
                    report(
                        result
                            .map_err(std::io::Error::other)
                            .flatten()
                            .map_err(|err| err.to_string()),
                    );
                });
            }
            _ => report(Err("The connection ended.".into())),
        }
    }

    fn sending(&self) -> bool {
        self.sent
            .as_ref()
            .is_some_and(|sent| sent.outcome.is_none())
    }

    /// Whether the controls take clicks: not while a confirmation is open or a call is in
    /// flight.
    fn enabled(&self) -> bool {
        self.pending.is_none() && !self.sending()
    }
}

impl Offer {
    pub fn label(&self) -> String {
        match self {
            Self::JetKvm(offer) => label(offer),
            Self::Computer(DirectAction::Restart) => "Restart".into(),
            Self::Computer(DirectAction::Sleep) => "Sleep".into(),
            Self::Computer(DirectAction::Shutdown) => "Shut Down".into(),
            Self::Wake(_) => "Wake".into(),
        }
    }

    fn question(&self, name: &str, address: &str) -> (String, String) {
        match self {
            Self::JetKvm(offer) => question(offer, name, address),
            Self::Computer(DirectAction::Sleep) => (
                format!("Put {name} to sleep?"),
                "The connection will close. Make sure you can wake the computer.".into(),
            ),
            Self::Computer(_) => (
                format!("{} {name}?", self.label()),
                "The connection will close. Save your work on the computer first.".into(),
            ),
            Self::Wake(_) => (
                format!("Wake {name}?"),
                "This computer will send a Wake-on-LAN packet on the local network.".into(),
            ),
        }
    }
}

fn label(offer: &HardwareOffer) -> String {
    match offer.action() {
        Action::PowerButton => "Press Power Button".into(),
        Action::ForceOff => "Force Off".into(),
        Action::Reset => "Reset".into(),
        Action::DcOn => "Power On".into(),
        Action::DcOff => "Power Off".into(),
        Action::Wake(device) => format!("Wake {}", device.name),
    }
}

/// The confirmation question for `offer`, and what the user should know before answering it.
fn question(offer: &HardwareOffer, name: &str, address: &str) -> (String, String) {
    let (title, text) = match offer.action() {
        Action::PowerButton => (
            format!("Press the power button of {name}?"),
            "Depending on its state, this starts it, puts it to sleep or shuts it down.".into(),
        ),
        Action::ForceOff => (
            format!("Force off {name}?"),
            "This holds its power button for 5 seconds. Unsaved work on it is lost. \
             On some computers, the hold starts a computer that is off."
                .into(),
        ),
        Action::Reset => (
            format!("Reset {name}?"),
            "Unsaved work on it is lost.".into(),
        ),
        Action::DcOn => (
            format!("Switch on {name}?"),
            "This turns its power supply on.".into(),
        ),
        Action::DcOff => (
            format!("Switch off {name}?"),
            "This cuts its power at once, and unsaved work on it is lost.".into(),
        ),
        Action::Wake(device) => (
            format!("Wake {}?", device.name),
            format!("This sends a Wake-on-LAN packet to {}.", device.mac_address),
        ),
    };
    (
        title,
        format!("{text} The command goes to the JetKVM at {address}."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::power::{Extension, WakeOnLanDevice};

    fn power(extension: Option<Extension>, names: &[&str]) -> Power {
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
    }

    #[test]
    fn direct_power_asks_once_and_only_while_offered() -> googletest::Result<()> {
        let mut machine = Machine::default();
        let restart = Offer::Computer(DirectAction::Restart);
        machine.ask(restart.clone());
        assert_that!(machine.controls("Computer", "Device").question, none());

        machine.set_direct(Some(Direct::Connected(None)));
        machine.ask(restart.clone());
        let question = machine.controls("Computer", "Device").question.or_fail()?;
        assert_eq!(question.title, "Restart Computer?");
        machine.hardware_ended();
        assert_eq!(machine.answer(question.id, true), Some(restart.clone()));
        assert_eq!(machine.answer(question.id, true), None);

        machine.ask(restart);
        let id = machine
            .controls("Computer", "Device")
            .question
            .or_fail()?
            .id;
        machine.disconnected();
        assert_eq!(machine.direct, Some(Direct::Disconnected(None)));
        machine.set_direct(Some(Direct::Connected(None)));
        assert_eq!(machine.answer(id, true), None);
        machine.ask(Offer::Computer(DirectAction::Sleep));
        let sleep = machine.controls("Computer", "Device").question.or_fail()?;
        assert_eq!(sleep.title, "Put Computer to sleep?");
        assert_eq!(machine.answer(sleep.id, false), None);
        assert_eq!(machine.answer(sleep.id, true), None);
        Ok(())
    }

    #[test]
    fn direct_power_keeps_the_jetkvm_question_with_its_session() -> googletest::Result<()> {
        let mut machine = Machine::default();
        machine.set_power(&power(Some(Extension::Atx), &[]));
        let button = machine
            .hardware_offers()
            .iter()
            .find(|offer| *offer.action() == Action::ForceOff)
            .cloned()
            .or_fail()?;
        let button = Offer::JetKvm(button);
        machine.ask(button.clone());
        let question = machine
            .controls("the computer", "jetkvm.local")
            .question
            .or_fail()?;
        assert_eq!(question.title, "Force off the computer?");
        assert_that!(
            question.text,
            contains_substring("the JetKVM at jetkvm.local")
        );
        machine.set_direct(Some(Direct::Connected(None)));
        machine.disconnected();
        assert_eq!(machine.answer(question.id, true), Some(button.clone()));
        machine.ask(button);
        machine.hardware_ended();
        assert_that!(machine.controls("Computer", "Device").question, none());
        Ok(())
    }

    /// The menu names each action for what the hardware does.
    #[test]
    fn labels_name_what_the_hardware_does() {
        let labels = |power: Power| -> Vec<String> { power.offers().iter().map(label).collect() };
        assert_that!(
            labels(power(Some(Extension::Atx), &["nas"])),
            elements_are![
                eq("Press Power Button"),
                eq("Force Off"),
                eq("Reset"),
                eq("Wake nas")
            ]
        );
        assert_that!(
            labels(power(Some(Extension::Dc), &[])),
            elements_are![eq("Power On"), eq("Power Off")]
        );
    }

    /// Every question names the computer and the JetKVM address, and a destructive one says what is lost.
    #[test]
    fn questions_name_the_device_and_the_risk() {
        let address = "192.168.1.50";
        let questions: Vec<String> = power(Some(Extension::Atx), &["nas"])
            .offers()
            .iter()
            .map(|offer| {
                let (title, text) = question(offer, "workbench", address);
                assert!(text.contains(address), "{title} {text}");
                format!("{title} {text}")
            })
            .collect();
        assert_that!(
            questions,
            elements_are![
                all![
                    contains_substring("Press the power button of workbench?"),
                    contains_substring("puts it to sleep or shuts it down")
                ],
                all![
                    contains_substring("Force off workbench?"),
                    contains_substring("Unsaved work on it is lost")
                ],
                all![
                    contains_substring("Reset workbench?"),
                    contains_substring("Unsaved work on it is lost")
                ],
                all![
                    contains_substring("Wake nas?"),
                    contains_substring("00:11:22:33:44:55")
                ],
            ]
        );
    }
}
