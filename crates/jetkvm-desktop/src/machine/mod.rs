//! Powering the target on and off: what the device offers, and the confirmation every action
//! asks for.
//!
//! No power action has a keyboard shortcut, as every key goes to the target.
//! The controls offer what the device's hardware allows; the state it reports is shown and
//! decides nothing.
//! A confirmation belongs to the session it was opened in and ends with it, and one power
//! call at a time is in flight, never retried.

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

use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::power::{Action, AtxState, DcState, Offer, Power, Reading};
use jetkvm_desktop_client::session::Session;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

pub use self::menu::{MenuPick, prepare_event_loop};

/// What the user picked in the menu bar.
#[derive(Debug)]
#[cfg_attr(
    not(target_os = "macos"),
    expect(dead_code, reason = "only macOS has a menu bar to pick from")
)]
pub enum Picked {
    Offer(Offer),
    SideWindow,
    Quit,
}

/// The power controls of the current session, and what the user asked of them.
pub struct Machine {
    /// The device's address, which names the machine in the confirmation.
    address: DeviceAddress,
    /// What the device offers, once it has been read in the current session.
    offers: Option<Vec<Offer>>,
    /// The extension's latest report.
    reading: Option<Reading>,
    /// The action waiting for confirmation.
    pending: Option<Confirmation>,
    /// The ID of the next question.
    next_question: QuestionId,
    /// The last action sent.
    sent: Option<Sent>,
    menu: menu::Menu,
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
    pub offers: Option<Vec<Offer>>,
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
struct Sent {
    label: String,
    /// `None` while the call is in flight, then the reason the outcome is unknown, if it is.
    outcome: Option<Result<(), String>>,
}

impl Machine {
    pub fn new(address: DeviceAddress, proxy: &EventLoopProxy<UserEvent>) -> Self {
        Self {
            address,
            offers: None,
            reading: None,
            pending: None,
            next_question: QuestionId::default(),
            sent: None,
            menu: menu::Menu::new(proxy),
        }
    }

    /// Puts the menu in place, once the event loop runs.
    pub fn install_menu(&self) {
        self.menu.install();
    }

    /// Takes what the device offers, read once in a session.
    pub fn set_power(&mut self, power: &Power) {
        let offers = power.offers();
        self.menu.set_offers(&offers);
        self.offers = Some(offers);
        self.update_menu();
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
    pub fn session_ended(&mut self) {
        self.offers = None;
        self.reading = None;
        self.pending = None;
        self.menu.set_offers(&[]);
        self.update_menu();
    }

    /// What the user picked in the menu bar, if it is still on offer.
    pub fn picked(&self, pick: MenuPick) -> Option<Picked> {
        self.menu.picked(pick)
    }

    /// Asks for confirmation of `offer`, unless a confirmation is open or a call is in
    /// flight.
    pub fn ask(&mut self, offer: Offer) {
        let offered = self
            .offers
            .as_ref()
            .is_some_and(|offers| offers.contains(&offer));
        if !offered || !self.enabled() {
            return;
        }
        let id = self.next_question;
        self.next_question = QuestionId(id.0 + 1);
        self.pending = Some(Confirmation { id, offer });
        self.update_menu();
    }

    /// Records how the call sent last ended.
    pub fn on_sent(&mut self, outcome: Result<(), String>) {
        if let Some(sent) = &mut self.sent {
            sent.outcome = Some(outcome);
        }
        self.update_menu();
    }

    /// Takes the answer to `question`; returns the action to send once the user confirmed it.
    ///
    /// An answer to any other question than the open one does nothing.
    pub fn answer(&mut self, question: QuestionId, send: bool) -> Option<Offer> {
        let Confirmation { offer, .. } = self.pending.take_if(|pending| pending.id == question)?;
        self.update_menu();
        send.then_some(offer)
    }

    /// Closes the confirmation, if one is open, without sending.
    pub fn cancel(&mut self) {
        self.pending = None;
        self.update_menu();
    }

    /// Returns the controls as they are now.
    pub fn controls(&self) -> Controls {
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
            enabled: self.enabled(),
            question: self.pending.as_ref().map(|Confirmation { id, offer }| {
                let (title, text) = question(offer, &self.address);
                Question {
                    id: *id,
                    title,
                    text,
                    verb: label(offer),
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
                        format!("{label}: outcome unknown, check the machine. {reason}")
                    }
                }),
        }
    }

    /// Sends a confirmed action once; its outcome arrives as [`UserEvent::PowerSent`].
    pub fn send(
        &mut self,
        offer: Offer,
        session: &Session,
        runtime: &tokio::runtime::Handle,
        proxy: &EventLoopProxy<UserEvent>,
    ) {
        self.sent = Some(Sent {
            label: label(&offer),
            outcome: None,
        });
        self.update_menu();
        runtime.spawn({
            let session = session.clone();
            let proxy = proxy.clone();
            async move {
                let outcome = offer
                    .take(&session)
                    .await
                    .map_err(|err| crate::connection::error_chain(&err));
                if let Err(reason) = &outcome {
                    tracing::warn!(%reason, action = ?offer.action(), "power action outcome unknown");
                }
                if proxy.send_event(UserEvent::PowerSent(outcome)).is_err() {
                    tracing::debug!("power action ended after the window closed");
                }
            }
        });
    }

    fn sending(&self) -> bool {
        self.sent
            .as_ref()
            .is_some_and(|sent| sent.outcome.is_none())
    }

    /// Whether the menu takes clicks: not while a confirmation is open or a call is in
    /// flight.
    fn enabled(&self) -> bool {
        self.pending.is_none() && !self.sending()
    }

    fn update_menu(&self) {
        self.menu.set_enabled(self.enabled());
    }
}

fn label(offer: &Offer) -> String {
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
fn question(offer: &Offer, address: &DeviceAddress) -> (String, String) {
    match offer.action() {
        Action::PowerButton => (
            format!("Press the power button of the machine at {address}?"),
            "Depending on its state, this starts it, puts it to sleep or shuts it down.".into(),
        ),
        Action::ForceOff => (
            format!("Force off the machine at {address}?"),
            "This holds its power button for 5 seconds. Unsaved work on it is lost. \
             On some machines, the hold starts a machine that is off."
                .into(),
        ),
        Action::Reset => (
            format!("Reset the machine at {address}?"),
            "Unsaved work on it is lost.".into(),
        ),
        Action::DcOn => (
            format!("Switch on the machine at {address}?"),
            "This turns its power supply on.".into(),
        ),
        Action::DcOff => (
            format!("Switch off the machine at {address}?"),
            "This cuts its power at once, and unsaved work on it is lost.".into(),
        ),
        Action::Wake(device) => (
            format!("Wake {}?", device.name),
            format!(
                "The JetKVM at {address} sends a Wake-on-LAN packet to {}.",
                device.mac_address
            ),
        ),
    }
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

    /// Every question names the device or the machine, and a destructive one says what is lost.
    #[test]
    fn questions_name_the_device_and_the_risk() -> googletest::Result<()> {
        let address = "http://192.168.1.50/".parse()?;
        let questions: Vec<String> = power(Some(Extension::Atx), &["nas"])
            .offers()
            .iter()
            .map(|offer| {
                let (title, text) = question(offer, &address);
                format!("{title} {text}")
            })
            .collect();
        assert_that!(
            questions,
            elements_are![
                all![
                    contains_substring("192.168.1.50?"),
                    contains_substring("puts it to sleep or shuts it down")
                ],
                all![
                    contains_substring("192.168.1.50?"),
                    contains_substring("Unsaved work on it is lost")
                ],
                all![
                    contains_substring("192.168.1.50?"),
                    contains_substring("Unsaved work on it is lost")
                ],
                all![
                    contains_substring("Wake nas?"),
                    contains_substring("00:11:22:33:44:55")
                ],
            ]
        );
        Ok(())
    }
}
