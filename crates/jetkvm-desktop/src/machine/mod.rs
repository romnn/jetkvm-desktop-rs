//! Powering the target on and off: the Machine menu, the power state in the status panel,
//! and the confirmation every action asks for.
//!
//! No power action has a keyboard shortcut, as every key goes to the target.
//! The menu offers what the device's hardware allows; the state it reports is shown and
//! decides nothing.
//! A confirmation belongs to the session it was opened in and ends with it, and one power
//! call at a time is in flight, never retried.

pub mod command;

cfg_select! {
    target_os = "macos" => {
        mod menu_bar;
        use menu_bar as menu;
    }
    _ => {
        mod window_menu;
        use window_menu as menu;
    }
}

use jetkvm_client::power::{Action, AtxState, DcState, Offer, Power, Reading};
use jetkvm_client::session::Session;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

pub use self::menu::MenuPick;

/// The power controls of the current session, and what the user asked of them.
pub struct Machine {
    /// The device's address, which names the machine in the confirmation.
    address: String,
    /// What the device offers, `None` without a session or until it has been read.
    power: Option<Power>,
    /// The extension's latest report.
    reading: Option<Reading>,
    /// The action waiting for confirmation.
    pending: Option<Offer>,
    /// The last action sent.
    sent: Option<Sent>,
    menu: menu::Menu,
}

/// An action sent to the device.
struct Sent {
    label: String,
    /// `None` while the call is in flight, then the reason the outcome is unknown, if it is.
    outcome: Option<Result<(), String>>,
}

/// An item of the Machine menu, disabled without an offer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    label: String,
    offer: Option<Offer>,
}

impl Machine {
    pub fn new(address: String, proxy: &EventLoopProxy<UserEvent>) -> Self {
        let mut machine = Self {
            address,
            power: None,
            reading: None,
            pending: None,
            sent: None,
            menu: menu::Menu::new(proxy),
        };
        machine.refresh_menu();
        machine
    }

    /// Puts the menu in place, once the event loop runs.
    pub fn install_menu(&self) {
        self.menu.install();
    }

    /// Takes what the device offers, read once in a session; a reading pushed while it was
    /// read is newer than the one it carries.
    pub fn set_power(&mut self, power: Power) {
        self.reading = self.reading.or(power.reading);
        self.power = Some(power);
        self.refresh_menu();
    }

    /// Takes a reading the device pushed.
    pub fn set_reading(&mut self, reading: Reading) {
        self.reading = Some(reading);
    }

    /// Forgets the session's controls, and closes its confirmation without sending.
    pub fn session_ended(&mut self) {
        self.power = None;
        self.reading = None;
        self.pending = None;
        self.refresh_menu();
    }

    /// Opens the confirmation for a menu pick that is still on offer; returns whether it
    /// opened.
    pub fn on_menu(&mut self, pick: MenuPick) -> bool {
        if self.pending.is_some() || self.sending() {
            return false;
        }
        self.pending = self.menu.picked(pick);
        self.refresh_menu();
        self.pending.is_some()
    }

    /// Whether a confirmation is open, which keeps all input from the target.
    pub fn confirming(&self) -> bool {
        self.pending.is_some()
    }

    /// Records how the call sent last ended.
    pub fn on_sent(&mut self, outcome: Result<(), String>) {
        if let Some(sent) = &mut self.sent {
            sent.outcome = Some(outcome);
        }
        self.refresh_menu();
    }

    /// Draws the Machine part of the status panel: the menu, where the window has it, the
    /// power state and the last action.
    pub fn show_status(&self, ui: &mut egui::Ui) {
        self.menu.show(ui);
        ui.label(match self.reading {
            None => "Power state unknown".into(),
            Some(Reading::Atx(AtxState {
                responding: false, ..
            })) => "ATX power LED unknown: the extension does not respond".into(),
            Some(Reading::Atx(AtxState { power, .. })) => {
                format!("ATX power LED {}", on_off(power))
            }
            Some(Reading::Dc(DcState { is_on })) => format!("DC output {}", on_off(is_on)),
        });
        if let Some(Sent { label, outcome }) = &self.sent {
            ui.label(match outcome {
                None => format!("{label}: sending"),
                Some(Ok(())) => format!("{label}: sent"),
                Some(Err(reason)) => format!("{label}: outcome unknown, {reason}"),
            });
        }
    }

    /// Draws the confirmation while an action waits for it; returns the action once the
    /// user confirmed it, which consumes the confirmation.
    ///
    /// Cancel keeps the focus, so Enter cancels as Escape does; the action needs a click,
    /// or Tab and Enter.
    pub fn show_confirmation(&mut self, context: &egui::Context) -> Option<Offer> {
        let offer = self.pending.as_ref()?;
        let mut confirmed = None;
        let modal = egui::Modal::new(egui::Id::unique("power-confirmation")).show(context, |ui| {
            ui.set_max_width(360.0);
            ui.label(question(offer, &self.address));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                if ui.memory(|memory| memory.focused().is_none()) {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    confirmed = Some(false);
                }
                if ui.button(label(offer)).clicked() {
                    confirmed = Some(true);
                }
            });
        });
        if modal.should_close() {
            confirmed.get_or_insert(false);
        }
        let confirmed = confirmed?;
        let offer = self.pending.take();
        self.refresh_menu();
        offer.filter(|_| confirmed)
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
        self.refresh_menu();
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

    /// Shows the offers in the menu, disabled while a confirmation is open or a call is in
    /// flight.
    fn refresh_menu(&mut self) {
        let offers = self.power.as_ref().map(Power::offers).unwrap_or_default();
        let enabled = self.pending.is_none() && !self.sending();
        self.menu.update(&entries(&offers, enabled));
    }
}

/// The menu's items for `offers`, or one disabled item saying there are none.
fn entries(offers: &[Offer], enabled: bool) -> Vec<Entry> {
    if offers.is_empty() {
        return vec![Entry {
            label: "No power control".into(),
            offer: None,
        }];
    }
    offers
        .iter()
        .map(|offer| Entry {
            label: label(offer),
            offer: enabled.then(|| offer.clone()),
        })
        .collect()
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

/// The confirmation question for `offer`, naming the machine by the device's `address`.
fn question(offer: &Offer, address: &str) -> String {
    match offer.action() {
        Action::PowerButton => format!(
            "Press the power button of the machine at {address}? \
             Depending on its state, this starts it, puts it to sleep or shuts it down."
        ),
        Action::ForceOff => format!(
            "Force off the machine at {address} by holding its power button for 5 seconds? \
             Unsaved work on it is lost."
        ),
        Action::Reset => {
            format!("Reset the machine at {address}? Unsaved work on it is lost.")
        }
        Action::DcOn => format!("Switch on the power supply of the machine at {address}?"),
        Action::DcOff => format!(
            "Switch off the power supply of the machine at {address}? \
             This cuts its power at once, and unsaved work on it is lost."
        ),
        Action::Wake(device) => format!(
            "Wake {} ({}) with a Wake-on-LAN packet from {address}?",
            device.name, device.mac_address
        ),
    }
}

fn on_off(lit: bool) -> &'static str {
    if lit { "on" } else { "off" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_client::power::{Extension, WakeOnLanDevice};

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
            reading: None,
        }
    }

    fn labels(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.label.as_str()).collect()
    }

    /// The menu names each action for what the hardware does, and greys every item out while
    /// a confirmation is open or a call is in flight.
    #[test]
    fn the_menu_names_what_the_hardware_does() {
        let atx = power(Some(Extension::Atx), &["nas"]).offers();
        let enabled = entries(&atx, true);
        assert_that!(
            labels(&enabled),
            elements_are![
                eq(&"Press Power Button"),
                eq(&"Force Off"),
                eq(&"Reset"),
                eq(&"Wake nas")
            ]
        );
        assert_that!(enabled, each(field!(Entry.offer, some(anything()))));
        assert_that!(entries(&atx, false), each(field!(Entry.offer, none())));

        let dc = power(Some(Extension::Dc), &[]).offers();
        assert_that!(
            labels(&entries(&dc, true)),
            elements_are![eq(&"Power On"), eq(&"Power Off")]
        );
        assert_that!(
            entries(&[], true),
            elements_are![field!(Entry.offer, none())]
        );
    }

    /// The questions name the device and say what the action risks.
    #[test]
    fn questions_name_the_device_and_the_risk() {
        let questions: Vec<String> = power(Some(Extension::Atx), &["nas"])
            .offers()
            .iter()
            .map(|offer| question(offer, "192.168.1.50"))
            .collect();
        assert_that!(
            questions,
            elements_are![
                eq(
                    "Press the power button of the machine at 192.168.1.50? Depending on its \
                    state, this starts it, puts it to sleep or shuts it down."
                ),
                eq(
                    "Force off the machine at 192.168.1.50 by holding its power button for 5 \
                    seconds? Unsaved work on it is lost."
                ),
                eq("Reset the machine at 192.168.1.50? Unsaved work on it is lost."),
                eq("Wake nas (00:11:22:33:44:55) with a Wake-on-LAN packet from 192.168.1.50?"),
            ]
        );
    }
}
