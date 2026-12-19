//! Powering the target on and off through the device: its ATX or DC power extension, and
//! Wake-on-LAN.
//!
//! What is offered follows only from the hardware the device has: its active extension and
//! the Wake-on-LAN machines in its settings.
//! The power state the extensions report is information for the user and decides nothing,
//! since an ATX board's power LED can be stale or wrong, and the same button press starts
//! a machine that is off and shuts down one that is on.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::session::{CallError, Session};

/// What the device can power the target with, as read once per session.
#[derive(Debug, Clone, PartialEq)]
pub struct Power {
    /// The active power extension, `None` for none or another extension such as the serial
    /// console.
    pub extension: Option<Extension>,
    /// The machines the device can wake, whatever its extension.
    pub wake_on_lan: Vec<WakeOnLanDevice>,
    /// What the extension reported when it was read.
    pub reading: Option<Reading>,
}

/// A power extension the device can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extension {
    /// The ATX extension, wired to the motherboard's front-panel header.
    Atx,
    /// The DC power extension, which switches the target's supply.
    Dc,
}

/// What a power extension reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// The ATX extension's front-panel LEDs.
    Atx(AtxState),
    /// The DC extension's output.
    Dc(DcState),
}

/// The power LED the ATX extension reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct AtxState {
    /// Whether the power LED is lit.
    pub power: bool,
    /// Whether the extension's board reports; while it does not, `power` is stale.
    pub responding: bool,
}

/// The output of the DC power extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DcState {
    /// Whether the supply is switched on.
    pub is_on: bool,
}

/// A machine the device wakes with a magic packet, as configured in its settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeOnLanDevice {
    /// The name the device's settings give it.
    pub name: String,
    /// Its MAC address, which the packet carries.
    pub mac_address: String,
    /// Where the packet goes instead of the device's default broadcast address.
    #[serde(rename = "broadcastIP", default)]
    pub broadcast_ip: Option<String>,
}

/// A power action on the target, which is one call to the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Presses the ATX power button for 200 ms, which starts the machine, puts it to sleep
    /// or shuts it down, depending on its state.
    PowerButton,
    /// Holds the ATX power button for 5 seconds, which cuts the power.
    ForceOff,
    /// Presses the ATX reset button.
    Reset,
    /// Switches the DC supply on.
    DcOn,
    /// Switches the DC supply off at once.
    DcOff,
    /// Sends a Wake-on-LAN packet to this machine.
    Wake(WakeOnLanDevice),
}

/// An action the device offers; only [`Power::offers`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer(Action);

/// A JSON-RPC request, before it is sent.
#[derive(Debug, PartialEq)]
struct Request {
    method: &'static str,
    params: Value,
}

impl Power {
    /// Reads the device's active extension, what that extension reports, and the
    /// Wake-on-LAN machines in its settings.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] when a call fails or its answer is not understood.
    pub async fn fetch(session: &Session) -> Result<Self, CallError> {
        let extension: String = call(session, "getActiveExtension").await?;
        let reading = match extension.as_str() {
            "atx-power" => Some(Reading::Atx(call(session, "getATXState").await?)),
            "dc-power" => Some(Reading::Dc(call(session, "getDCPowerState").await?)),
            _ => None,
        };
        Ok(Self {
            extension: reading.map(|reading| match reading {
                Reading::Atx(_) => Extension::Atx,
                Reading::Dc(_) => Extension::Dc,
            }),
            wake_on_lan: call(session, "getWakeOnLanDevices").await?,
            reading,
        })
    }

    /// Returns the actions the device's hardware offers, whatever state it reports: the
    /// extension's buttons or switch, then a wake-up per Wake-on-LAN machine.
    #[must_use]
    pub fn offers(&self) -> Vec<Offer> {
        let extension = match self.extension {
            Some(Extension::Atx) => vec![Action::PowerButton, Action::ForceOff, Action::Reset],
            Some(Extension::Dc) => vec![Action::DcOn, Action::DcOff],
            None => Vec::new(),
        };
        let wake = self.wake_on_lan.iter().cloned().map(Action::Wake);
        extension.into_iter().chain(wake).map(Offer).collect()
    }
}

impl Reading {
    /// Parses an `atxState` or `dcState` event, which the device sends whenever that
    /// extension reports; returns `None` for any other event.
    ///
    /// # Errors
    ///
    /// Returns the parse error when the payload does not have the expected shape.
    pub fn from_event(method: &str, params: Value) -> Option<Result<Self, serde_json::Error>> {
        match method {
            "atxState" => Some(serde_json::from_value(params).map(Self::Atx)),
            "dcState" => Some(serde_json::from_value(params).map(Self::Dc)),
            _ => None,
        }
    }
}

impl Offer {
    /// The action this offer takes.
    #[must_use]
    pub fn action(&self) -> &Action {
        &self.0
    }

    /// Asks the device to take the action, once.
    ///
    /// Success means the device accepted the call, not that the machine changed state.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] when the device rejects the call, does not answer in time, or
    /// the session ends first; whether the action was taken is then unknown.
    pub async fn take(&self, session: &Session) -> Result<(), CallError> {
        let Request { method, params } = self.0.request();
        session.call(method, params).await?;
        Ok(())
    }
}

impl Action {
    fn request(&self) -> Request {
        let atx = |button| Request {
            method: "setATXPowerAction",
            params: json!({"action": button}),
        };
        let dc = |enabled| Request {
            method: "setDCPowerState",
            params: json!({"enabled": enabled}),
        };
        match self {
            Self::PowerButton => atx("power-short"),
            Self::ForceOff => atx("power-long"),
            Self::Reset => atx("reset"),
            Self::DcOn => dc(true),
            Self::DcOff => dc(false),
            Self::Wake(WakeOnLanDevice {
                mac_address,
                broadcast_ip,
                ..
            }) => Request {
                method: "sendWOLMagicPacket",
                params: match broadcast_ip {
                    Some(broadcast_ip) => {
                        json!({"macAddress": mac_address, "broadcastIP": broadcast_ip})
                    }
                    None => json!({"macAddress": mac_address}),
                },
            },
        }
    }
}

/// Calls a method without parameters and parses its result.
async fn call<T: serde::de::DeserializeOwned>(
    session: &Session,
    method: &str,
) -> Result<T, CallError> {
    let result = session.call(method, json!({})).await?;
    serde_json::from_value(result).map_err(CallError::Answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn devices() -> serde_json::Result<Vec<WakeOnLanDevice>> {
        serde_json::from_value(json!([
            {"name": "nas", "macAddress": "00:11:22:33:44:55"},
            {"name": "desk", "macAddress": "66:77:88:99:AA:BB", "broadcastIP": "192.168.1.255"}
        ]))
    }

    fn power(extension: Option<Extension>, wake_on_lan: Vec<WakeOnLanDevice>) -> Power {
        Power {
            extension,
            wake_on_lan,
            reading: None,
        }
    }

    fn actions(power: &Power) -> Vec<Action> {
        power
            .offers()
            .iter()
            .map(|offer| offer.action().clone())
            .collect()
    }

    /// The requests the offers send, in order.
    fn requests(power: &Power) -> Vec<Request> {
        power
            .offers()
            .iter()
            .map(|offer| offer.action().request())
            .collect()
    }

    fn request(method: &'static str, params: Value) -> Request {
        Request { method, params }
    }

    /// The ATX extension offers its buttons whatever its LEDs say: the short press, the
    /// long press and reset.
    #[test]
    fn atx_offers_its_buttons() -> googletest::Result<()> {
        let mut atx = power(Some(Extension::Atx), Vec::new());
        // A silent board with its power LED off changes nothing.
        atx.reading = Some(Reading::Atx(serde_json::from_value(
            json!({"power": false, "hdd": false, "responding": false}),
        )?));
        assert_that!(
            actions(&atx),
            elements_are![
                eq(&Action::PowerButton),
                eq(&Action::ForceOff),
                eq(&Action::Reset),
            ]
        );
        assert_that!(
            requests(&atx),
            elements_are![
                eq(&request(
                    "setATXPowerAction",
                    json!({"action": "power-short"})
                )),
                eq(&request(
                    "setATXPowerAction",
                    json!({"action": "power-long"})
                )),
                eq(&request("setATXPowerAction", json!({"action": "reset"}))),
            ]
        );
        Ok(())
    }

    /// The DC extension offers both switch positions, whatever its output reads.
    #[test]
    fn dc_offers_both_switch_positions() {
        let dc = power(Some(Extension::Dc), Vec::new());
        assert_that!(
            requests(&dc),
            elements_are![
                eq(&request("setDCPowerState", json!({"enabled": true}))),
                eq(&request("setDCPowerState", json!({"enabled": false}))),
            ]
        );
    }

    /// Each Wake-on-LAN machine gets a wake-up of its own after the extension's actions, and
    /// its broadcast address goes along only when its settings name one.
    #[test]
    fn wake_on_lan_follows_the_extension() -> googletest::Result<()> {
        let dc = power(Some(Extension::Dc), devices()?);
        assert_that!(
            actions(&dc),
            elements_are![
                eq(&Action::DcOn),
                eq(&Action::DcOff),
                matches_pattern!(Action::Wake(field!(WakeOnLanDevice.name, eq("nas")))),
                matches_pattern!(Action::Wake(field!(WakeOnLanDevice.name, eq("desk")))),
            ]
        );

        let none = power(None, devices()?);
        assert_that!(
            requests(&none),
            elements_are![
                eq(&request(
                    "sendWOLMagicPacket",
                    json!({"macAddress": "00:11:22:33:44:55"})
                )),
                eq(&request(
                    "sendWOLMagicPacket",
                    json!({"macAddress": "66:77:88:99:AA:BB", "broadcastIP": "192.168.1.255"})
                )),
            ]
        );

        // Without an extension or a machine to wake there is nothing to offer
        assert_that!(power(None, Vec::new()).offers(), is_empty());
        Ok(())
    }

    /// The pushed events carry the getters' shapes; other events are not power's.
    #[test]
    fn events_parse_into_readings() {
        assert_that!(
            Reading::from_event(
                "atxState",
                json!({"power": true, "hdd": false, "responding": true})
            ),
            some(ok(eq(&Reading::Atx(AtxState {
                power: true,
                responding: true,
            }))))
        );
        assert_that!(
            Reading::from_event(
                "dcState",
                json!({
                    "isOn": false, "voltage": 0.0, "current": 0.0, "power": 0.0,
                    "restoreState": -1
                })
            ),
            some(ok(eq(&Reading::Dc(DcState { is_on: false }))))
        );
        assert_that!(
            Reading::from_event("atxState", json!({"power": true})),
            some(err(anything()))
        );
        assert_that!(Reading::from_event("videoInputState", json!({})), none());
    }
}
