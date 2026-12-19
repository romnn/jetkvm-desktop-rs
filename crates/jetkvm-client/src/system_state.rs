//! The device's own state: its chip temperature, load and memory, which it publishes over
//! MQTT.
//!
//! No JSON-RPC method returns them, but a device whose MQTT is on publishes them every
//! [`PUBLISH_PERIOD`] to `<topic>/system/state` on the broker in its settings.
//! [`follow`] reads those settings once over the session, subscribes on that broker or one
//! the user names, and keeps the newest live reading in a [`watch`] cell.
//! Only plain MQTT is supported.

use std::hash::{BuildHasher as _, Hasher as _};
use std::time::{Duration, Instant};

use rumqttc::{
    AsyncClient, ConnectReturnCode, ConnectionError, Event, EventLoop, MqttOptions, NetworkOptions,
    Packet, QoS, SubscribeReasonCode,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;

use crate::session::{CallError, Session};

/// How often the device publishes its state.
pub const PUBLISH_PERIOD: Duration = Duration::from_secs(15);

/// The port of a broker that names none.
const DEFAULT_PORT: u16 = 1883;

/// How long connecting to the broker, the MQTT handshake included, may take.
const CONNECT_TIMEOUT_SECONDS: u64 = 5;

/// The largest packet taken or sent; the device's report is a few hundred bytes.
const MAX_PACKET_BYTES: usize = 4096;

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(30);

/// What the device reports about itself, as it publishes it.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct SystemState {
    /// The chip's temperature in °C.
    temperature: f64,
    /// The 1-minute load average.
    cpu_load: f64,
    /// The memory in use, in bytes.
    memory_used: u64,
    /// The memory installed, in bytes.
    memory_total: u64,
}

/// The device's memory, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// In use.
    pub used: u64,
    /// Installed.
    pub total: u64,
}

/// The newest report the device published, and where following it stands.
#[derive(Debug, Clone, PartialEq)]
pub enum Feed {
    /// Connecting, or waiting for the first live report.
    Waiting,
    /// The device's settings say MQTT is off, so it publishes nothing.
    MqttOff,
    /// The device's broker takes only TLS, which is not supported yet.
    TlsUnsupported,
    /// The broker could not be reached; following tries again after a while.
    Retrying(String),
    /// Following stopped for this session, for the reason given.
    Stopped(String),
    /// The newest live report.
    Reading {
        /// What it says.
        state: SystemState,
        /// When it arrived, which is when the device published it, give or take the
        /// network's delay.
        received: Instant,
    },
}

/// Which broker to subscribe on.
///
/// It has no debug output, which would show the password.
#[derive(Clone)]
pub enum Broker {
    /// The one in the device's settings, without a password.
    Device,
    /// One the user named, with the username in the device's settings and `password`.
    Named {
        /// Its host name or IP address.
        host: String,
        /// Its port.
        port: u16,
        /// The password, which goes only to this broker.
        password: Option<String>,
    },
}

/// The device's MQTT settings, as far as following its reports needs them.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Settings {
    enabled: bool,
    broker: String,
    port: u16,
    username: String,
    base_topic: String,
    use_tls: bool,
}

impl SystemState {
    /// Returns the temperature, unless the report carries none: a zero temperature with no
    /// memory figures is a device that could read neither.
    #[must_use]
    pub fn temperature(&self) -> Option<f64> {
        let unread = self.temperature == 0.0 && self.memory().is_none();
        (!unread).then_some(self.temperature)
    }

    /// Returns the 1-minute load average.
    #[must_use]
    pub fn load(&self) -> f64 {
        self.cpu_load
    }

    /// Returns the memory, unless its figures cannot be right: none installed, or more
    /// used than installed.
    #[must_use]
    pub fn memory(&self) -> Option<Memory> {
        let Self {
            memory_used: used,
            memory_total: total,
            ..
        } = *self;
        (total > 0 && used <= total).then_some(Memory { used, total })
    }
}

impl Broker {
    /// Returns the broker the user names as `host[:port]`.
    ///
    /// # Errors
    ///
    /// Returns a message when the port is not a number from 1 to 65535.
    pub fn named(address: &str, password: Option<String>) -> Result<Self, String> {
        let (host, port) = match address.rsplit_once(':') {
            Some((host, port)) => (
                host,
                port.parse::<u16>()
                    .ok()
                    .filter(|port| *port > 0)
                    .ok_or_else(|| format!("the broker's port {port} is not a valid port"))?,
            ),
            None => (address, DEFAULT_PORT),
        };
        Ok(Self::Named {
            host: host.to_owned(),
            port,
            password,
        })
    }
}

/// Follows the device's reports for as long as the returned future runs, keeping the
/// newest in `feed`.
///
/// It reads the device's MQTT settings and ID once, then subscribes on `broker` to the
/// topic the device publishes on.
/// Reports the broker retained from before are skipped, since nothing says how old they
/// are.
/// It reconnects after a lost connection with capped, jittered delays, and stops when the
/// broker refuses the connection or the subscription.
/// Dropping the future closes the connection, also while it waits to reconnect.
pub async fn follow(session: &Session, broker: Broker, feed: &watch::Sender<Feed>) {
    let stopped = match run(session, broker, feed).await {
        Ok(never) => match never {},
        Err(stop) => stop,
    };
    feed.send_replace(stopped);
}

/// Follows the device's reports until it has to stop, and returns the state to show then.
async fn run(
    session: &Session,
    broker: Broker,
    feed: &watch::Sender<Feed>,
) -> Result<std::convert::Infallible, Feed> {
    let settings: Settings = call(session, "getMqttSettings")
        .await
        .map_err(|err| Feed::Stopped(format!("reading the MQTT settings failed: {err}")))?;
    if !settings.enabled {
        return Err(Feed::MqttOff);
    }
    if settings.use_tls {
        return Err(Feed::TlsUnsupported);
    }
    let device_id: String = call(session, "getDeviceID")
        .await
        .map_err(|err| Feed::Stopped(format!("reading the device's ID failed: {err}")))?;
    let topic = system_state_topic(&settings.base_topic, &device_id).map_err(Feed::Stopped)?;
    let (client, mut events) = connection(&settings, broker);
    let mut retry = FIRST_RETRY;
    loop {
        match events.poll().await {
            Ok(Event::Incoming(Packet::ConnAck(_))) => {
                // The session is clean, so every connection subscribes anew.
                client
                    .try_subscribe(topic.as_str(), QoS::AtMostOnce)
                    .map_err(|err| Feed::Stopped(format!("subscribing failed: {err}")))?;
                feed.send_if_modified(|feed| {
                    let retrying = matches!(feed, Feed::Retrying(_));
                    if retrying {
                        *feed = Feed::Waiting;
                    }
                    retrying
                });
            }
            Ok(Event::Incoming(Packet::SubAck(subscribed))) => {
                if subscribed
                    .return_codes
                    .contains(&SubscribeReasonCode::Failure)
                {
                    return Err(Feed::Stopped("the broker denied the subscription".into()));
                }
                // A granted subscription ends the broker's trouble, so the next failure
                // starts the delays over.
                retry = FIRST_RETRY;
            }
            Ok(Event::Incoming(Packet::Publish(publish))) if !publish.retain => {
                match serde_json::from_slice::<SystemState>(&publish.payload) {
                    Ok(state) => {
                        feed.send_replace(Feed::Reading {
                            state,
                            received: Instant::now(),
                        });
                    }
                    Err(err) => tracing::warn!(%err, "unexpected system state from the device"),
                }
            }
            Ok(_) => {}
            Err(ConnectionError::ConnectionRefused(code)) => {
                return Err(Feed::Stopped(refusal(code)));
            }
            Err(err) => {
                tracing::debug!(%err, "the MQTT broker is unavailable");
                feed.send_replace(Feed::Retrying(err.to_string()));
                tokio::time::sleep(jittered(retry)).await;
                retry = (retry * 2).min(LAST_RETRY);
            }
        }
    }
}

/// Sets the connection to the broker up, without connecting yet.
///
/// The options are never logged: their debug output includes the password.
fn connection(settings: &Settings, broker: Broker) -> (AsyncClient, EventLoop) {
    let client_id = format!("jetkvm-desktop-{:016x}", random());
    let mut options = match broker {
        Broker::Device => {
            let port = if settings.port == 0 {
                DEFAULT_PORT
            } else {
                settings.port
            };
            MqttOptions::new(client_id, settings.broker.as_str(), port)
        }
        Broker::Named {
            host,
            port,
            password,
        } => {
            let mut options = MqttOptions::new(client_id, host, port);
            if let Some(password) = password {
                options.set_credentials(settings.username.as_str(), password);
            }
            options
        }
    };
    options
        .set_clean_session(true)
        .set_max_packet_size(MAX_PACKET_BYTES, MAX_PACKET_BYTES);
    let (client, mut events) = AsyncClient::new(options, 10);
    let mut network = NetworkOptions::new();
    network.set_connection_timeout(CONNECT_TIMEOUT_SECONDS);
    events.set_network_options(network);
    (client, events)
}

/// Returns the topic the device publishes its state on, as the firmware derives it from
/// its settings: the base topic, `jetkvm` when empty, with the device's ID appended unless
/// the base topic already contains it.
///
/// # Errors
///
/// Returns why the device would not publish on it: a wildcard or a space in the topic.
fn system_state_topic(base_topic: &str, device_id: &str) -> Result<String, String> {
    let base = if base_topic.is_empty() {
        "jetkvm"
    } else {
        base_topic
    };
    if base.contains(['+', '#', ' ']) {
        return Err(format!("the device's MQTT topic {base:?} is not valid"));
    }
    Ok(if base.contains(device_id) {
        format!("{base}/system/state")
    } else {
        format!("{base}/{device_id}/system/state")
    })
}

fn refusal(code: ConnectReturnCode) -> String {
    match code {
        ConnectReturnCode::BadUserNamePassword | ConnectReturnCode::NotAuthorized => {
            "the broker refused the login".into()
        }
        other => format!("the broker refused the connection: {other:?}"),
    }
}

/// Returns `delay` shortened by a random part of up to half, so clients that lost the
/// broker together do not all return at once.
fn jittered(delay: Duration) -> Duration {
    #[expect(
        clippy::cast_precision_loss,
        reason = "the jitter needs no more than f64's 53 bits of randomness"
    )]
    let fraction = random() as f64 / u64::MAX as f64;
    delay.mul_f64(1.0 - fraction / 2.0)
}

/// Returns a random number from the standard library's randomly seeded hasher.
fn random() -> u64 {
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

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

    /// A report a device publishes, as firmware 0.5.12 writes it.
    #[test]
    fn parses_a_report() -> googletest::Result<()> {
        let state: SystemState = serde_json::from_value(json!({
            "cpu_load": 0.42, "temperature": 51.25, "memory_used": 91_226_112_u64,
            "memory_total": 245_366_784_u64, "storage_used": 1024, "storage_free": 2048
        }))?;
        assert_that!(state.temperature(), some(eq(51.25)));
        assert_that!(state.load(), eq(0.42));
        assert_that!(
            state.memory(),
            some(eq(Memory {
                used: 91_226_112,
                total: 245_366_784
            }))
        );
        Ok(())
    }

    /// Figures the device could not read come as zeros, which are no measurement.
    #[test]
    fn unread_figures_are_unavailable() {
        let unread = SystemState {
            temperature: 0.0,
            cpu_load: 0.1,
            memory_used: 0,
            memory_total: 0,
        };
        assert_that!(unread.memory(), none());
        assert_that!(unread.temperature(), none());

        // More memory used than installed cannot be right either.
        let inconsistent = SystemState {
            memory_used: 2,
            memory_total: 1,
            temperature: 40.0,
            ..unread
        };
        assert_that!(inconsistent.memory(), none());
        assert_that!(inconsistent.temperature(), some(eq(40.0)));
    }

    /// The topic follows the firmware: `jetkvm` for an empty base topic, the device's ID
    /// appended unless the base topic contains it, and no wildcards.
    #[test]
    fn derives_the_topic_as_the_firmware_does() {
        assert_that!(
            system_state_topic("", "abc123"),
            ok(eq("jetkvm/abc123/system/state"))
        );
        assert_that!(
            system_state_topic("home/kvm", "abc123"),
            ok(eq("home/kvm/abc123/system/state"))
        );
        assert_that!(
            system_state_topic("home/abc123", "abc123"),
            ok(eq("home/abc123/system/state"))
        );
        assert_that!(system_state_topic("home/+", "abc123"), err(anything()));
        assert_that!(system_state_topic("home/#", "abc123"), err(anything()));
        assert_that!(system_state_topic("home kvm", "abc123"), err(anything()));
    }

    /// A named broker takes `host[:port]`, with the default MQTT port when none is given.
    #[test]
    fn parses_a_named_broker() {
        let port = |address: &str| match Broker::named(address, None) {
            Ok(Broker::Named { port, .. }) => Some(port),
            _ => None,
        };
        assert_that!(port("broker.local"), some(eq(1883)));
        assert_that!(port("broker.local:8883"), some(eq(8883)));
        assert_that!(port("broker.local:0"), none());
        assert_that!(port("broker.local:mqtt"), none());
    }

    /// The settings a device with MQTT off reports, as firmware 0.5.12 writes them.
    #[test]
    fn parses_settings_with_mqtt_off() -> googletest::Result<()> {
        let settings: Settings = serde_json::from_value(json!({
            "base_topic": "jetkvm", "broker": "", "debounce_ms": 500, "enable_actions": true,
            "enable_ha_discovery": false, "enable_keyboard_macros": false, "enabled": false,
            "password": "", "port": 1883, "tls_insecure": false, "use_tls": false,
            "username": ""
        }))?;
        assert_that!(settings.enabled, eq(false));
        assert_that!(settings.port, eq(1883));
        Ok(())
    }
}
