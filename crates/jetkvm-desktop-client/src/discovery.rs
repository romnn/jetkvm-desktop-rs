//! Finds the machines there are to connect to, on the local network and on the user's tailnet, and the
//! port of one whose address names none.
//!
//! Neither a JetKVM nor OS Services announces itself, so each address of the local network is asked, as
//! is each computer that Tailscale lists.
//! The question is one that a device answers without a login, and it leaves whoever is connected to
//! it alone.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::process::Stdio;
use std::time::Duration;

use futures_util::stream::{self, FuturesUnordered, StreamExt as _};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::HOST;
use hyper::{Request, StatusCode};
use if_addrs::IfAddr;
use jetkvm_desktop_pairing::{Name, PublicKey};
use serde::Deserialize;
use tokio::process::Command;

use crate::address::{DeviceAddress, Endpoint, JETKVM_PORT, OS_SERVICES_PORT};
use crate::http::{ExchangeError, ResolveError, exchange};

/// How long a machine on the local network has to answer, and one that may be far away.
const LOCAL_PATIENCE: Duration = Duration::from_secs(1);
const PATIENCE: Duration = Duration::from_secs(3);

/// How long Tailscale has to list the computers of the tailnet.
const LIST_PATIENCE: Duration = Duration::from_secs(5);

/// Keeps Windows from opening a console window for a program, as the viewer has no console to
/// share after a double click.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// How many machines of a network are asked at the same time.
/// macOS lets a program have no more than 256 connections and files open.
const AT_ONCE: usize = 64;

/// Where Tailscale's command is.
/// An app that is started from the desktop does not have the `PATH` of a shell.
const TAILSCALE: [&str; 5] = [
    "tailscale",
    "/usr/local/bin/tailscale",
    "/opt/homebrew/bin/tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    r"C:\Program Files\Tailscale\tailscale.exe",
];

/// What answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A JetKVM.
    JetKvm,
    /// A computer that runs OS Services for viewers without a JetKVM.
    Computer,
}

impl Kind {
    /// Tells what a machine is from the source it names for its picture, which only OS Services
    /// does before a session.
    pub(crate) fn from_source(source: Option<&str>) -> Self {
        match source {
            Some("guest") => Self::Computer,
            _ => Self::JetKvm,
        }
    }
}

/// A machine that was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// Its name on the tailnet, or its address.
    pub name: String,
    /// The address to connect to, with the port where it answered.
    pub address: DeviceAddress,
    /// The same with its names, by which the user may know it.
    pub by_name: Vec<DeviceAddress>,
    /// What it is.
    pub kind: Kind,
    /// What a computer calls itself.
    ///
    /// Anybody can say so, as with the key, which proves nothing before a connection.
    pub own_name: Option<Name>,
    /// The key that a computer says it has.
    pub key: Option<PublicKey>,
}

/// Asks the machine at `address` what it is; `None` when it does not answer in time, or is
/// something else.
pub async fn identify(address: &DeviceAddress) -> Option<Machine> {
    let found = find(address, PATIENCE).await.ok()?;
    Some(found.called(address.to_string(), vec![address.clone()]))
}

/// There is no device at an address that names no port.
#[derive(Debug, thiserror::Error)]
pub enum NotFound {
    /// Its name leads nowhere.
    #[error(transparent)]
    Name(ResolveError),
    /// Neither a JetKVM nor OS Services answers there.
    #[error("neither a JetKVM nor OS Services answers at {address}")]
    Silent {
        /// The address.
        address: DeviceAddress,
        /// What the system says of the connections, where that is the same for every port.
        #[source]
        cause: Option<Box<dyn Error + Send + Sync>>,
    },
}

/// Returns where to connect to the device at `address`: at the port that it names, or else where a
/// device answers within `patience`.
pub(crate) async fn locate(
    address: &DeviceAddress,
    patience: Duration,
) -> Result<Endpoint, NotFound> {
    match address.endpoint() {
        Some(endpoint) => Ok(endpoint),
        None => find(address, patience).await.map(|found| found.endpoint),
    }
}

/// Looks everywhere once, and hands over each machine as soon as it answers.
pub async fn look_around(found: impl Fn(Machine)) {
    let local = async {
        let candidates = neighbours().into_iter().flat_map(|address| {
            [JETKVM_PORT, OS_SERVICES_PORT].map(|port| Candidate {
                name: address.to_string(),
                endpoint: SocketAddr::from((address, port)).into(),
                by_name: Vec::new(),
            })
        });
        ask_all(candidates, LOCAL_PATIENCE, &found).await;
    };
    let tailnet = async {
        let tailnet = tokio::time::timeout(LIST_PATIENCE, Tailnet::list()).await;
        let tailnet = tailnet.ok().flatten().unwrap_or_default();
        let candidates = tailnet.online().flat_map(Peer::candidates);
        ask_all(candidates, PATIENCE, &found).await;
    };
    tokio::join!(local, tailnet);
}

async fn ask_all(
    candidates: impl Iterator<Item = Candidate>,
    patience: Duration,
    found: &impl Fn(Machine),
) {
    let ask = async |candidate: Candidate| {
        if let Ok(Some(answer)) = ask(candidate.endpoint, patience).await {
            found(answer.called(candidate.name, candidate.by_name));
        }
    };
    stream::iter(candidates)
        .for_each_concurrent(AT_ONCE, ask)
        .await;
}

/// A device that answered.
struct Found {
    endpoint: Endpoint,
    kind: Kind,
    own_name: Option<Name>,
    key: Option<PublicKey>,
}

impl Found {
    /// Returns the machine that has this `name`, and these addresses besides the one that answered.
    fn called(self, name: String, by_name: Vec<DeviceAddress>) -> Machine {
        let Self {
            endpoint,
            kind,
            own_name,
            key,
        } = self;
        Machine {
            name,
            address: endpoint.into(),
            by_name,
            kind,
            own_name,
            key,
        }
    }
}

/// Asks at once wherever the device at `address` can be, and takes the first one that answers.
///
/// It does not wait for the others, which may be ports that a firewall keeps silent.
async fn find(address: &DeviceAddress, patience: Duration) -> Result<Found, NotFound> {
    let asked = address.endpoints().map(|endpoint| ask(endpoint, patience));
    let mut answers: FuturesUnordered<_> = asked.collect();
    let mut causes = BTreeSet::new();
    let mut unknown_name = None;
    while let Some(answer) = answers.next().await {
        match answer {
            Ok(Some(found)) => return Ok(found),
            Ok(None) => causes.insert(None),
            Err(err) => match err.downcast::<ExchangeError>().map(|err| *err) {
                Ok(ExchangeError::Resolve(err)) => {
                    unknown_name = Some(err);
                    continue;
                }
                Ok(err) => causes.insert(system_error(&err)),
                Err(err) => causes.insert(system_error(&*err)),
            },
        };
    }
    if let Some(err) = unknown_name {
        return Err(NotFound::Name(err));
    }
    Err(NotFound::Silent {
        address: address.clone(),
        cause: match causes.pop_first() {
            Some(Some(cause)) if causes.is_empty() => Some(cause.into()),
            _ => None,
        },
    })
}

/// Returns what the system says of a connection that failed, or `None` where it only took too long.
fn system_error(mut err: &(dyn Error + 'static)) -> Option<String> {
    while let Some(source) = err.source() {
        err = source;
    }
    let err = err.downcast_ref::<std::io::Error>()?;
    (err.kind() != ErrorKind::TimedOut).then(|| err.to_string())
}

/// Asks the device at `endpoint` what it says about itself before a login; `None` when something else
/// answers there.
async fn ask(
    endpoint: Endpoint,
    patience: Duration,
) -> Result<Option<Found>, Box<dyn Error + Send + Sync>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Status {
        #[expect(
            dead_code,
            reason = "its presence tells a device from other web servers"
        )]
        is_setup: bool,
        source: Option<String>,
        name: Option<String>,
        key: Option<String>,
    }

    let request = Request::get("/device/status")
        .header(HOST, endpoint.to_string())
        .body(Full::new(Bytes::new()))?;
    let answer = tokio::time::timeout(patience, exchange(&endpoint, request, patience)).await??;
    if answer.status() != StatusCode::OK {
        return Ok(None);
    }
    let status = serde_json::from_slice::<Status>(answer.body()).ok();
    Ok(status.map(|status| Found {
        endpoint,
        kind: Kind::from_source(status.source.as_deref()),
        own_name: status.name.and_then(|name| Name::new(&name).ok()),
        key: status.key.and_then(|key| key.parse().ok()),
    }))
}

/// A machine that may be one to connect to.
struct Candidate {
    name: String,
    endpoint: Endpoint,
    by_name: Vec<DeviceAddress>,
}

/// Returns the other addresses of the private networks this computer is in, in the order to ask them.
fn neighbours() -> Vec<Ipv4Addr> {
    let interfaces = if_addrs::get_if_addrs()
        .inspect_err(|err| tracing::warn!(%err, "the network interfaces could not be listed"))
        .unwrap_or_default();
    let mut networks = Vec::new();
    let mut own = BTreeSet::new();
    for interface in interfaces {
        let (up, tunnel) = (interface.is_oper_up(), interface.is_p2p());
        let IfAddr::V4(network) = interface.addr else {
            continue;
        };
        own.insert(network.ip);
        if up && !tunnel && network.ip.is_private() {
            networks.push((network.ip, network.prefixlen));
        }
    }
    let mut addresses = in_order(networks, own_address_to_the_internet());
    addresses.retain(|address| !own.contains(address));
    addresses
}

/// Returns the address that this computer has towards the internet, if it has one.
///
/// The system chooses it for a socket without sending anything.
fn own_address_to_the_internet() -> Option<Ipv4Addr> {
    // Nobody has this address, which is for documentation.
    const ANYWHERE: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((ANYWHERE, 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) => Some(address),
        IpAddr::V6(_) => None,
    }
}

/// Returns the addresses of these networks, each given by an address in it and the length of its prefix.
///
/// The network that leads `to_internet` comes first, which is that of the home or the office.
/// Those of containers and virtual machines take turns after it, as nothing answers at most of their
/// addresses, which takes longest.
fn in_order(networks: Vec<(Ipv4Addr, u8)>, to_internet: Option<Ipv4Addr>) -> Vec<Ipv4Addr> {
    let mut order = Vec::new();
    for (address, prefix) in networks {
        let waits = !around(address, prefix).any(|address| Some(address) == to_internet);
        let places = around(address, prefix).enumerate();
        order.extend(places.map(|(place, address)| (waits, place, address)));
    }
    order.sort_unstable();
    // Networks can overlap, as with two interfaces here in one.
    let mut asked = BTreeSet::new();
    let order = order.into_iter().map(|(_, _, address)| address);
    order.filter(|address| asked.insert(*address)).collect()
}

/// Returns the addresses of the network that `address` is in, or the 254 around it where the
/// network is larger.
///
/// A larger one is not searched as a whole, which would take minutes and look like an attack.
fn around(address: Ipv4Addr, prefix: u8) -> impl Iterator<Item = Ipv4Addr> {
    let size = 1_u32 << 32_u32.saturating_sub(u32::from(prefix.max(24)));
    let first = address.to_bits() & !(size - 1);
    // Without the network's own address and that of its broadcasts
    (1..size.saturating_sub(1)).map(move |offset| Ipv4Addr::from_bits(first + offset))
}

/// What `tailscale status --json` says.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct Tailnet {
    /// The other computers by their keys, `null` when there are none.
    peer: Option<BTreeMap<String, Peer>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct Peer {
    /// Its full name in the DNS of the tailnet, with a dot at the end, empty without that DNS.
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "TailscaleIPs")]
    addresses: Option<Vec<IpAddr>>,
    online: bool,
    /// Whether Tailscale sent it something in the last minutes.
    pub(crate) active: bool,
    /// Where Tailscale reaches it without a relay, empty while there is no such address.
    #[serde(rename = "CurAddr")]
    pub(crate) current_address: String,
    /// The relay of Tailscale's that is nearest to it, whether or not that is in use.
    pub(crate) relay: String,
    /// The computer of the tailnet that passes on what is sent to it, empty without one.
    #[serde(rename = "PeerRelay")]
    pub(crate) forwarder: String,
}

impl Tailnet {
    /// Asks Tailscale; `None` without it, or while its service does not run.
    ///
    /// Dropping the future ends its program, which has no time limit of its own.
    pub(crate) async fn list() -> Option<Self> {
        for program in TAILSCALE {
            let mut command = Command::new(program);
            command.args(["status", "--json"]);
            command.stdin(Stdio::null()).stderr(Stdio::null());
            command.stdout(Stdio::piped()).kill_on_drop(true);
            // Without it, the app of macOS may open its window instead when a program starts it.
            command.env("TAILSCALE_BE_CLI", "1");
            #[cfg(windows)]
            command.creation_flags(CREATE_NO_WINDOW);
            let output = async { command.spawn()?.wait_with_output().await };
            match output.await {
                Ok(output) if output.status.success() => {
                    return serde_json::from_slice(&output.stdout)
                        .inspect_err(|err| tracing::warn!(%err, "Tailscale's list was not read"))
                        .ok();
                }
                Ok(output) => {
                    tracing::debug!(program, status = %output.status, "Tailscale gave no list");
                }
                Err(err) => tracing::debug!(program, %err, "Tailscale did not start"),
            }
        }
        None
    }

    fn peers(&self) -> impl Iterator<Item = &Peer> {
        self.peer.iter().flat_map(BTreeMap::values)
    }

    fn online(&self) -> impl Iterator<Item = &Peer> {
        self.peers().filter(|peer| peer.online)
    }

    /// Returns the computer that has `address` itself, and not one that only leads there.
    pub(crate) fn peer_at(&self, address: IpAddr) -> Option<&Peer> {
        self.peers()
            .find(|peer| peer.addresses.iter().flatten().any(|own| *own == address))
    }
}

impl Peer {
    /// Where it may be one to connect to.
    ///
    /// It is reached by the address that Tailscale vouches for.
    /// Its name could lead elsewhere where another DNS than the tailnet's answers.
    fn candidates(&self) -> impl Iterator<Item = Candidate> {
        let full = self.dns_name.trim_end_matches('.');
        let (short, _) = full.split_once('.').unwrap_or((full, ""));
        let address = self.addresses.iter().flatten().next().copied();
        address.into_iter().flat_map(move |address| {
            [JETKVM_PORT, OS_SERVICES_PORT].map(|port| Candidate {
                name: if short.is_empty() {
                    address.to_string()
                } else {
                    short.to_owned()
                },
                endpoint: SocketAddr::from((address, port)).into(),
                by_name: [full, short]
                    .iter()
                    .filter_map(|name| format!("{name}:{port}").parse().ok())
                    .collect(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    /// Each computer that is online is asked where a JetKVM and OS Services listen, by its address,
    /// and is known by its names there.
    #[gtest]
    fn computers_that_are_online_are_asked() -> googletest::Result<()> {
        // What Tailscale lists, shortened
        let tailnet: Tailnet = serde_json::from_value(json!({
            "BackendState": "Running",
            "Peer": {
                "nodekey:1": {
                    "HostName": "Office PC",
                    "DNSName": "office.example.ts.net.",
                    "TailscaleIPs": ["100.64.0.7", "fd7a:115c:a1e0::7"],
                    "Online": true,
                },
                "nodekey:2": {
                    "DNSName": "laptop.example.ts.net.",
                    "TailscaleIPs": ["100.64.0.8"],
                    "Online": false,
                },
                // Without the DNS of the tailnet, in one that has IPv6 only
                "nodekey:3": {
                    "DNSName": "",
                    "TailscaleIPs": ["fd7a:115c:a1e0::9"],
                    "Online": true,
                },
                "nodekey:4": {},
            },
        }))?;
        let candidates: Vec<_> = tailnet
            .online()
            .flat_map(Peer::candidates)
            .map(|candidate| {
                let by_name = candidate.by_name.iter().map(ToString::to_string);
                let by_name: Vec<_> = by_name.collect();
                (
                    candidate.name,
                    DeviceAddress::from(candidate.endpoint).to_string(),
                    by_name,
                )
            })
            .collect();
        let expected = [
            (
                "office",
                "100.64.0.7:80",
                vec!["office.example.ts.net:80", "office:80"],
            ),
            (
                "office",
                "100.64.0.7:8080",
                vec!["office.example.ts.net:8080", "office:8080"],
            ),
            ("fd7a:115c:a1e0::9", "[fd7a:115c:a1e0::9]:80", vec![]),
            ("fd7a:115c:a1e0::9", "[fd7a:115c:a1e0::9]:8080", vec![]),
        ]
        .map(|(name, address, by_name)| {
            let by_name = by_name.into_iter().map(Into::into).collect();
            (name.into(), address.into(), by_name)
        });
        expect_that!(candidates, container_eq(expected));

        // Alone in a tailnet, or signed out
        for listed in [r#"{"Peer": null}"#, "{}"] {
            let tailnet: Tailnet = serde_json::from_str(listed)?;
            expect_that!(tailnet.online().count(), eq(0));
        }
        Ok(())
    }

    #[gtest]
    fn a_large_network_is_searched_around_this_computer() {
        let search = |address: [u8; 4], prefix| {
            let addresses: Vec<_> = around(address.into(), prefix).collect();
            let ends = addresses.first().copied().zip(addresses.last().copied());
            (
                addresses.len(),
                ends.map(|(first, last)| (first.octets(), last.octets())),
            )
        };
        for prefix in [8, 16, 24] {
            let all = Some(([10, 1, 2, 1], [10, 1, 2, 254]));
            expect_that!(search([10, 1, 2, 77], prefix), eq((254, all)));
        }
        let small = Some(([192, 168, 7, 65], [192, 168, 7, 78]));
        expect_that!(search([192, 168, 7, 70], 28), eq((14, small)));
        // Two ends of a cable, and a single address
        for prefix in [31, 32] {
            expect_that!(search([192, 168, 7, 70], prefix), eq((0, None)));
        }
    }

    /// Containers and virtual machines do not hold up the network with the other computers, which is
    /// searched once with cable and Wi-Fi.
    #[gtest]
    fn the_network_to_the_internet_is_searched_first() {
        let [containers, guests, cable, wifi] = [
            [172, 17, 0, 1],
            [192, 168, 122, 1],
            [192, 168, 7, 70],
            [192, 168, 7, 71],
        ]
        .map(Ipv4Addr::from);
        let networks = vec![(containers, 16), (guests, 24), (wifi, 24), (cable, 24)];
        let first = |addresses: &[Ipv4Addr]| -> Vec<_> {
            let addresses = addresses.iter().take(3);
            addresses.map(Ipv4Addr::octets).collect()
        };

        let addresses = in_order(networks.clone(), Some(cable));
        expect_that!(addresses, len(eq(3 * 254)));
        let (home, others) = addresses.split_at(254);
        let expected = [[192, 168, 7, 1], [192, 168, 7, 2], [192, 168, 7, 3]];
        expect_that!(first(home), container_eq(expected));
        let expected = [[172, 17, 0, 1], [192, 168, 122, 1], [172, 17, 0, 2]];
        expect_that!(first(others), container_eq(expected));

        // One network can be a part of another, where they count their addresses differently.
        let part = in_order(
            vec![(Ipv4Addr::new(192, 168, 7, 200), 25), (cable, 24)],
            None,
        );
        expect_that!(part, len(eq(254)));

        // With a VPN for everything, or without a router
        let addresses = in_order(networks, None);
        let expected = [[172, 17, 0, 1], [192, 168, 7, 1], [192, 168, 122, 1]];
        expect_that!(first(&addresses), container_eq(expected));
    }

    /// Any web server can answer, and only what a device says makes it one.
    #[gtest]
    #[tokio::test]
    async fn only_a_device_is_recognized() -> googletest::Result<()> {
        let long = format!(r#"{{"isSetup": true, "more": "{}"}}"#, "x".repeat(70_000));
        for (status, body, expected) in [
            ("200 OK", r#"{"isSetup": true}"#, Some(Kind::JetKvm)),
            ("200 OK", r#"{"isSetup": false}"#, Some(Kind::JetKvm)),
            (
                "200 OK",
                r#"{"isSetup": true, "source": "guest"}"#,
                Some(Kind::Computer),
            ),
            ("200 OK", r#"{"status": "ok"}"#, None),
            ("200 OK", "<html></html>", None),
            ("200 OK", long.as_str(), None),
            ("404 Not Found", r#"{"isSetup": true}"#, None),
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let address = Endpoint::from(listener.local_addr()?).into();
            let answer = async {
                let (mut stream, _) = listener.accept().await?;
                let mut request = [0; 1024];
                let read = stream.read(&mut request).await?;
                let length = body.len();
                let head = [
                    format!("HTTP/1.1 {status}"),
                    format!("Content-Length: {length}"),
                ];
                let answer = [head.join("\r\n"), body.to_owned()].join("\r\n\r\n");
                // One that is too long is not read to its end.
                stream.write_all(answer.as_bytes()).await.ok();
                std::io::Result::Ok(request.starts_with(b"GET /device/status ") && read > 0)
            };
            let (machine, asked) = tokio::join!(identify(&address), answer);
            let kind = machine.map(|machine| machine.kind);
            expect_that!(kind, eq(expected), "{status} {body:.40}");
            expect_that!(asked, ok(eq(&true)));
        }
        Ok(())
    }
}
