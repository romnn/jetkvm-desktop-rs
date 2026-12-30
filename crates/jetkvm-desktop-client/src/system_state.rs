//! The device's own state: its chip temperature, load and memory, which it publishes over
//! MQTT.
//!
//! No JSON-RPC method returns them, but a device whose MQTT is on publishes them every
//! [`PUBLISH_PERIOD`] to `<topic>/system/state` on the broker in its settings.
//! [`follow`] reads those settings once over the session, subscribes on that broker or one
//! the user names, and keeps the newest live reading in a [`watch`] cell.
//! Only plain MQTT is supported, so a login travels in cleartext.

use std::hash::{BuildHasher as _, Hasher as _};
use std::net::Ipv6Addr;
use std::time::{Duration, Instant};

use rumqttc::{
    AsyncClient, ConnectReturnCode, ConnectionError, Event, EventLoop, MqttOptions, NetworkOptions,
    Packet, QoS, StateError, SubscribeReasonCode,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;
use url::Host;

use crate::session::{CallError, Session};

/// How often the device publishes its state.
pub const PUBLISH_PERIOD: Duration = Duration::from_secs(15);

/// The port of a broker that names none.
const DEFAULT_PORT: u16 = 1883;

/// How long connecting to the broker, the MQTT handshake included, may take.
const CONNECT_TIMEOUT_SECONDS: u64 = 5;

/// How long the broker may take to answer the subscription.
const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a subscription has to hold before its loss counts as new trouble rather than
/// more of the same.
const STABLE_SUBSCRIPTION: Duration = Duration::from_secs(30);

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
    /// Following failed for now and tries again after a while.
    Retrying(Problem),
    /// Following stopped for this session.
    Stopped(Problem),
    /// The newest live report.
    Reading {
        /// What it says.
        state: SystemState,
        /// When it arrived, which is when the device published it, give or take the
        /// network's delay.
        received: Instant,
    },
}

/// Why following the device's reports failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    /// The device did not say how it publishes: its MQTT settings or its ID.
    #[error("the JetKVM's MQTT settings could not be read")]
    Settings,
    /// The device's topic has a wildcard or a space, so it publishes nothing.
    #[error("the JetKVM's MQTT topic is not valid")]
    Topic,
    /// The broker could not be reached, or the connection to it broke.
    #[error("the broker is unreachable")]
    Unreachable,
    /// The broker did not answer in time.
    #[error("the broker did not answer in time")]
    Timeout,
    /// The broker turned the connection away for now.
    #[error("the broker is unavailable")]
    Unavailable,
    /// The broker refused the login, or the lack of one.
    #[error("the broker refused the login")]
    Login,
    /// The broker denied the subscription to the device's topic.
    #[error("the broker denied the subscription")]
    Subscription,
    /// The broker sent what MQTT does not allow.
    #[error("the broker broke the MQTT protocol")]
    Protocol,
}

/// Which broker to subscribe on.
///
/// It has no debug output, which would show the password.
#[derive(Clone)]
pub enum Broker {
    /// The one in the device's settings, without a login.
    Device,
    /// One the user named, with the user's login, if any.
    Named {
        /// Its host name or IP address.
        host: String,
        /// Its port.
        port: u16,
        /// The login, which goes only to this broker.
        login: Option<Login>,
    },
}

/// A login to a broker the user named.
#[derive(Clone)]
pub struct Login {
    /// The username.
    pub username: String,
    /// The password, if the broker needs one.
    pub password: Option<String>,
}

/// The device's MQTT settings, as far as following its reports needs them.
///
/// `enabled` is required, so that an answer without it is not taken for MQTT off.
#[derive(Debug, Deserialize)]
struct Settings {
    enabled: bool,
    #[serde(default)]
    broker: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    base_topic: String,
    #[serde(default)]
    use_tls: bool,
}

/// How one connection to the broker ended, short of stopping.
struct Lost {
    problem: Problem,
    /// Whether it delivered a live report or held its subscription long enough that its
    /// loss starts the delays over.
    held: bool,
}

impl Memory {
    /// Returns the share in use, from 0 to 1.
    #[must_use]
    pub fn share(&self) -> f64 {
        #[expect(
            clippy::cast_precision_loss,
            reason = "memory sizes are far below f64's exact integer range"
        )]
        let (used, total) = (self.used as f64, self.total as f64);
        used / total
    }
}

impl SystemState {
    /// Returns the temperature, unless the device read none: it reports 0 °C then, which
    /// its chip never is while running.
    #[must_use]
    pub fn temperature(&self) -> Option<f64> {
        (self.temperature != 0.0).then_some(self.temperature)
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
    /// Returns the broker the user names as `host[:port]`, to log in to with `login`.
    ///
    /// An IPv6 address needs brackets only when it names a port.
    ///
    /// # Errors
    ///
    /// Returns a message for an invalid host or a port outside 1 to 65535.
    pub fn named(address: &str, login: Option<Login>) -> Result<Self, String> {
        // rumqttc joins the host and port with a colon, so it needs brackets even at the default port.
        let (host, port) = if let Ok(ip) = address.parse::<Ipv6Addr>() {
            (Host::Ipv6(ip), DEFAULT_PORT)
        } else if let Ok(host) = Host::parse(address) {
            (host, DEFAULT_PORT)
        } else {
            let (host, port) = address.rsplit_once(':').ok_or("invalid broker host")?;
            let host = Host::parse(host).map_err(|err| format!("invalid broker host: {err}"))?;
            let port = port
                .parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or_else(|| format!("the broker's port {port} is not a valid port"))?;
            (host, port)
        };
        Ok(Self::Named {
            host: host.to_string(),
            port,
            login,
        })
    }
}

/// Follows the device's reports for as long as the returned future runs, keeping the
/// newest in `feed`.
///
/// It reads the device's MQTT settings and ID once, then subscribes on `broker` to the
/// topic the device publishes on, with a new connection for every attempt.
/// Reports the broker retained from before are skipped, since nothing says how old they
/// are.
/// It tries again after a lost connection, a timeout or a broker that is unavailable for
/// now, with capped, jittered delays, and stops when the broker refuses the login or the
/// subscription.
/// Dropping the future closes the connection, also while it waits to try again.
pub async fn follow(session: &Session, broker: Broker, feed: &watch::Sender<Feed>) {
    feed.send_replace(run(session, &broker, feed).await);
}

/// Follows the device's reports until it has to stop, and returns the state to show then.
async fn run(session: &Session, broker: &Broker, feed: &watch::Sender<Feed>) -> Feed {
    let Ok(settings) = call::<Settings>(session, "getMqttSettings").await else {
        return Feed::Stopped(Problem::Settings);
    };
    if !settings.enabled {
        return Feed::MqttOff;
    }
    if settings.use_tls {
        return Feed::TlsUnsupported;
    }
    let Ok(device_id) = call::<String>(session, "getDeviceID").await else {
        return Feed::Stopped(Problem::Settings);
    };
    let Some(topic) = system_state_topic(&settings.base_topic, &device_id) else {
        return Feed::Stopped(Problem::Topic);
    };
    let client_id = format!("jetkvm-desktop-{:016x}", random());
    let mut retry = FIRST_RETRY;
    loop {
        let (client, events) = connection(&settings, broker, &client_id);
        let Lost { problem, held } = match attempt(&client, events, &topic, feed).await {
            Ok(lost) => lost,
            Err(problem) => return Feed::Stopped(problem),
        };
        tracing::debug!(%problem, "lost the MQTT broker");
        if held {
            retry = FIRST_RETRY;
        }
        feed.send_replace(Feed::Retrying(problem));
        tokio::time::sleep(jittered(retry)).await;
        retry = (retry * 2).min(LAST_RETRY);
    }
}

/// Connects once and follows the device's reports until the connection is lost, which it
/// returns, or a problem that stops following, which it returns as the error.
async fn attempt(
    client: &AsyncClient,
    mut events: EventLoop,
    topic: &str,
    feed: &watch::Sender<Feed>,
) -> Result<Lost, Problem> {
    // By when the broker has to grant the subscription it was sent, and when it did.
    let mut subscribe_by: Option<Instant> = None;
    let mut subscribed: Option<Instant> = None;
    let mut reported = false;
    loop {
        let polled = match subscribe_by {
            Some(deadline) => tokio::time::timeout_at(deadline.into(), events.poll())
                .await
                .unwrap_or(Err(ConnectionError::NetworkTimeout)),
            None => events.poll().await,
        };
        match polled {
            Ok(Event::Incoming(Packet::ConnAck(_))) => {
                // The session is clean, so the subscription is made on every connection.
                if client.try_subscribe(topic, QoS::AtMostOnce).is_err() {
                    return Err(Problem::Protocol);
                }
                subscribe_by = Some(Instant::now() + SUBSCRIBE_TIMEOUT);
                feed.send_if_modified(|feed| {
                    let retrying = matches!(feed, Feed::Retrying(_));
                    if retrying {
                        *feed = Feed::Waiting;
                    }
                    retrying
                });
            }
            Ok(Event::Incoming(Packet::SubAck(granted))) => {
                if granted.return_codes.contains(&SubscribeReasonCode::Failure) {
                    return Err(Problem::Subscription);
                }
                subscribe_by = None;
                subscribed = Some(Instant::now());
            }
            Ok(Event::Incoming(Packet::Publish(publish)))
                if !publish.retain && publish.topic == topic =>
            {
                // A report that does not parse is dropped; the next one comes soon.
                if let Ok(state) = serde_json::from_slice::<SystemState>(&publish.payload) {
                    reported = true;
                    feed.send_replace(Feed::Reading {
                        state,
                        received: Instant::now(),
                    });
                }
            }
            Ok(_) => {}
            Err(err) => {
                let problem = classify(&err)?;
                let held =
                    reported || subscribed.is_some_and(|at| at.elapsed() >= STABLE_SUBSCRIPTION);
                return Ok(Lost { problem, held });
            }
        }
    }
}

/// Sorts a connection error into a problem that is tried again, or returns the one that
/// stops following as the error.
fn classify(err: &ConnectionError) -> Result<Problem, Problem> {
    match err {
        ConnectionError::ConnectionRefused(
            ConnectReturnCode::BadUserNamePassword | ConnectReturnCode::NotAuthorized,
        ) => Err(Problem::Login),
        ConnectionError::ConnectionRefused(ConnectReturnCode::ServiceUnavailable) => {
            Ok(Problem::Unavailable)
        }
        // A missed ping answer is a broker gone quiet, as during a restart.
        ConnectionError::NetworkTimeout
        | ConnectionError::FlushTimeout
        | ConnectionError::MqttState(StateError::AwaitPingResp) => Ok(Problem::Timeout),
        // A broker that closes the socket, as on a restart, is unreachable for now.
        ConnectionError::Io(_)
        | ConnectionError::MqttState(StateError::Io(_) | StateError::ConnectionAborted) => {
            Ok(Problem::Unreachable)
        }
        _ => Ok(Problem::Protocol),
    }
}

/// Sets a new connection to the broker up, without connecting yet.
///
/// Each attempt gets a new one, since an event loop keeps what it had buffered across
/// reconnects.
/// The options are never logged: their debug output includes the password.
fn connection(settings: &Settings, broker: &Broker, client_id: &str) -> (AsyncClient, EventLoop) {
    let mut options = match broker {
        Broker::Device => {
            let port = if settings.port == 0 {
                DEFAULT_PORT
            } else {
                settings.port
            };
            MqttOptions::new(client_id, settings.broker.as_str(), port)
        }
        Broker::Named { host, port, login } => {
            let mut options = MqttOptions::new(client_id, host.as_str(), *port);
            if let Some(Login { username, password }) = login {
                options.set_credentials(username.as_str(), password.as_deref().unwrap_or(""));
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
/// Returns `None` for a base topic the firmware refuses, with a wildcard or a space, on
/// which it publishes nothing.
fn system_state_topic(base_topic: &str, device_id: &str) -> Option<String> {
    let base = if base_topic.is_empty() {
        "jetkvm"
    } else {
        base_topic
    };
    if base.contains(['+', '#', ' ']) {
        return None;
    }
    Some(if base.contains(device_id) {
        format!("{base}/system/state")
    } else {
        format!("{base}/{device_id}/system/state")
    })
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

        // The firmware's 0 °C means it read no temperature, whatever else it read.
        let no_temperature = SystemState {
            memory_used: 1,
            memory_total: 2,
            ..unread
        };
        assert_that!(no_temperature.temperature(), none());
        assert_that!(no_temperature.memory(), some(anything()));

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
            some(eq("jetkvm/abc123/system/state"))
        );
        assert_that!(
            system_state_topic("home/kvm", "abc123"),
            some(eq("home/kvm/abc123/system/state"))
        );
        assert_that!(
            system_state_topic("home/abc123", "abc123"),
            some(eq("home/abc123/system/state"))
        );
        assert_that!(system_state_topic("home/+", "abc123"), none());
        assert_that!(system_state_topic("home/#", "abc123"), none());
        assert_that!(system_state_topic("home kvm", "abc123"), none());
    }

    /// A named broker takes `host[:port]`, with the default MQTT port when none is given.
    #[test]
    fn parses_a_named_broker() -> googletest::Result<()> {
        for (address, expected_host, expected_port) in [
            ("broker.example", "broker.example", 1883),
            ("broker.example:8883", "broker.example", 8883),
            ("2001:db8::1", "[2001:db8::1]", 1883),
            ("[2001:db8::1]", "[2001:db8::1]", 1883),
            ("[2001:db8::1]:8883", "[2001:db8::1]", 8883),
        ] {
            let Ok(Broker::Named { host, port, .. }) = Broker::named(address, None) else {
                return fail!("expected a named broker for {address}");
            };
            assert_that!(host, eq(expected_host));
            assert_that!(port, eq(expected_port));
        }
        for address in [
            "",
            ":1883",
            "broker.example:0",
            "broker.example:mqtt",
            "broker.example/path",
            "user@broker.example",
            "not a host",
            "[::1]:65536",
            "malformed::1",
        ] {
            assert_that!(Broker::named(address, None).is_err(), eq(true), "{address}");
        }
        Ok(())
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

    /// Settings without `enabled` are an answer not understood, never MQTT off.
    #[test]
    fn settings_without_enabled_are_not_understood() {
        let settings = serde_json::from_value::<Settings>(json!({"broker": "", "port": 1883}));
        assert_that!(settings, err(anything()));
    }

    /// A temporary refusal and a lost connection are tried again; a refused login stops.
    #[test]
    fn sorts_broker_failures() {
        assert_that!(
            classify(&ConnectionError::ConnectionRefused(
                ConnectReturnCode::ServiceUnavailable
            )),
            ok(eq(Problem::Unavailable))
        );
        assert_that!(
            classify(&ConnectionError::ConnectionRefused(
                ConnectReturnCode::NotAuthorized
            )),
            err(eq(Problem::Login))
        );
        assert_that!(
            classify(&ConnectionError::NetworkTimeout),
            ok(eq(Problem::Timeout))
        );
        assert_that!(
            classify(&ConnectionError::Io(
                std::io::ErrorKind::ConnectionRefused.into()
            )),
            ok(eq(Problem::Unreachable))
        );
    }
}
