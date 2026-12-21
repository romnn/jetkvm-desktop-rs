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

use jetkvm_desktop_client::address::DeviceAddress;
use jetkvm_desktop_client::power::{Action, AtxState, DcState, Offer, Power, Reading};
use jetkvm_desktop_client::session::Session;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;

pub use self::menu::{MenuPick, prepare_event_loop};

/// The power controls of the current session, and what the user asked of them.
pub struct Machine {
    /// The device's address, which names the machine in the confirmation.
    address: DeviceAddress,
    /// What the device offers, empty without a session or until it has been read.
    offers: Vec<Offer>,
    /// The extension's latest report.
    reading: Option<Reading>,
    /// The action waiting for confirmation, which owns all input meanwhile.
    pending: Option<Confirmation>,
    /// The last action sent.
    sent: Option<Sent>,
    menu: menu::Menu,
}

/// An action waiting for the user's answer.
struct Confirmation {
    offer: Offer,
    /// Whether the dialog has been drawn, after which Cancel has had the focus once.
    shown: bool,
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
            offers: Vec::new(),
            reading: None,
            pending: None,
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
        self.offers = power.offers();
        self.menu.set_offers(&self.offers);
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
        self.offers.clear();
        self.reading = None;
        self.pending = None;
        self.menu.set_offers(&self.offers);
        self.update_menu();
    }

    /// Asks for confirmation of a click on the menu bar's item, if it is still on offer.
    pub fn on_menu(&mut self, pick: MenuPick) {
        if let Some(offer) = self.menu.picked(pick) {
            self.ask(offer);
        }
    }

    /// Asks for confirmation of `offer`, unless a confirmation is open or a call is in
    /// flight.
    pub fn ask(&mut self, offer: Offer) {
        if self.pending.is_some() || self.sending() || !self.offers.contains(&offer) {
            return;
        }
        self.pending = Some(Confirmation {
            offer,
            shown: false,
        });
        self.update_menu();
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
        self.update_menu();
    }

    /// Draws the Machine part of the status panel: the menu, where the window has it, the
    /// power state and the last action; returns the item the user clicked.
    pub fn show_status(&self, ui: &mut egui::Ui) -> Option<Offer> {
        let picked = self.menu.show(ui, &self.offers, self.enabled());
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
        picked
    }

    /// Draws the confirmation while an action waits for it; returns the action once the
    /// user confirmed it, which consumes the confirmation.
    ///
    /// Cancel takes the focus as the dialog opens, so Enter cancels as Escape does, and
    /// cancelling wins over a confirmation in the same frame.
    pub fn show_confirmation(&mut self, context: &egui::Context) -> Option<Offer> {
        let Confirmation { offer, shown } = self.pending.as_mut()?;
        // Input that arrived before the question was drawn cannot approve it: the action
        // takes clicks only from the second frame on.
        let approvable = *shown;
        let mut cancel_clicked = false;
        let mut confirm_clicked = false;
        let modal = egui::Modal::new(egui::Id::unique("power-confirmation")).show(context, |ui| {
            ui.set_max_width(360.0);
            ui.label(question(offer, &self.address));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                if !approvable || ui.memory(|memory| memory.focused().is_none()) {
                    cancel.request_focus();
                }
                cancel_clicked = cancel.clicked();
                confirm_clicked = ui
                    .add_enabled(approvable, egui::Button::new(label(offer)))
                    .clicked();
            });
        });
        *shown = true;
        // Escape, from the first frame on, or a click beside the dialog cancels, whatever else
        // this frame clicked; egui's own Escape handling starts only in the second frame.
        let escaped = context.input(|input| input.key_pressed(egui::Key::Escape));
        let cancelled = cancel_clicked || escaped || modal.should_close();
        if !cancelled && !confirm_clicked {
            return None;
        }
        let Confirmation { offer, .. } = self.pending.take()?;
        self.update_menu();
        (!cancelled).then_some(offer)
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

/// The confirmation question for `offer`, naming the machine by the device's `address`.
fn question(offer: &Offer, address: &DeviceAddress) -> String {
    match offer.action() {
        Action::PowerButton => format!(
            "Press the power button of the machine at {address}? \
             Depending on its state, this starts it, puts it to sleep or shuts it down."
        ),
        Action::ForceOff => format!(
            "Force off the machine at {address} by holding its power button for 5 seconds? \
             Unsaved work on it is lost. \
             On some machines, the hold starts a machine that is off."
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

    /// The questions name the device and say what the action risks.
    #[test]
    fn questions_name_the_device_and_the_risk() -> googletest::Result<()> {
        let address = "http://192.168.1.50/".parse()?;
        let questions: Vec<String> = power(Some(Extension::Atx), &["nas"])
            .offers()
            .iter()
            .map(|offer| question(offer, &address))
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
                    seconds? Unsaved work on it is lost. On some machines, the hold starts a \
                    machine that is off."
                ),
                eq("Reset the machine at 192.168.1.50? Unsaved work on it is lost."),
                eq("Wake nas (00:11:22:33:44:55) with a Wake-on-LAN packet from 192.168.1.50?"),
            ]
        );
        Ok(())
    }
}
