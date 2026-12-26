//! Finds the machines there are to connect to, on the local network and on the user's tailnet.
//!
//! A JetKVM does not announce itself, so each address of the local network is asked, as is each
//! computer that Tailscale lists.
//! The question is one that a device answers without a login, and it leaves whoever is connected to
//! it alone.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::HOST;
use hyper::{Request, StatusCode};
use serde::Deserialize;
use tokio::net::UdpSocket;
use tokio::process::Command;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use crate::address::DeviceAddress;
use crate::http::exchange;

/// How long a machine on the local network has to answer, and one on the tailnet, which may be far
/// away behind a relay.
const LOCAL_PATIENCE: Duration = Duration::from_secs(1);
const TAILNET_PATIENCE: Duration = Duration::from_secs(3);

/// How long Tailscale has to list the computers of the tailnet.
const LIST_PATIENCE: Duration = Duration::from_secs(5);

/// How many machines are asked at the same time.
/// macOS lets a program have no more than 256 connections and files open.
const AT_ONCE: usize = 64;

/// The port that OS Services listens on in its own instructions.
const OS_SERVICES_PORT: u16 = 8080;

/// Where Tailscale's command is, if not in the `PATH`: in the app from the Mac App Store.
const TAILSCALE: [&str; 2] = [
    "tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
];

/// What answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A JetKVM.
    JetKvm,
    /// A computer that runs OS Services for viewers without a JetKVM.
    Computer,
}

/// Where a machine was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// The network this computer is in.
    Local,
    /// The user's tailnet.
    Tailnet,
}

/// A machine that was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// Its name on the tailnet, or its address.
    pub name: String,
    /// The address to connect to.
    pub address: DeviceAddress,
    /// What it is.
    pub kind: Kind,
    /// Where it was found.
    pub network: Network,
}

/// Looks everywhere once, and sends each machine to `found` as soon as it answers.
pub async fn search(found: &mpsc::UnboundedSender<Machine>) {
    tokio::join!(search_local_network(found), search_tailnet(found));
}

/// Asks the machine at `address` what it is; `None` when it does not answer in time, or is
/// something else.
pub async fn identify(address: &DeviceAddress) -> Option<Kind> {
    tokio::time::timeout(TAILNET_PATIENCE, ask(address))
        .await
        .ok()?
}

async fn ask(address: &DeviceAddress) -> Option<Kind> {
    let request = Request::get("/device/status")
        .header(HOST, address.to_string())
        .body(Full::new(Bytes::new()))
        .ok()?;
    let answer = exchange(address, request).await.ok()?;
    (answer.status() == StatusCode::OK).then(|| kind(answer.body()))?
}

/// Tells from the status a machine answered with what it is.
fn kind(status: &[u8]) -> Option<Kind> {
    /// What a device says before a login.
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Status {
        #[expect(
            dead_code,
            reason = "its presence tells a device from other web servers"
        )]
        is_setup: bool,
        /// Where its picture comes from, which only OS Services says here.
        source: Option<String>,
    }

    let status: Status = serde_json::from_slice(status).ok()?;
    Some(match status.source.as_deref() {
        Some("guest") => Kind::Computer,
        _ => Kind::JetKvm,
    })
}

/// Asks the 254 addresses around this computer's own.
///
/// A larger network is not searched as a whole, which would take minutes and look like an attack.
async fn search_local_network(found: &mpsc::UnboundedSender<Machine>) {
    let Some(own) = own_address().await else {
        return;
    };
    let [a, b, c, _] = own.octets();
    let addresses = (1..=254).map(|last| Ipv4Addr::new(a, b, c, last));
    let candidates = addresses
        .filter(|address| *address != own)
        .filter_map(|address| {
            Some(Candidate {
                name: address.to_string(),
                address: address.to_string().parse().ok()?,
                network: Network::Local,
            })
        });
    ask_all(candidates, LOCAL_PATIENCE, found).await;
}

/// This computer's address in its network, if that is a private one.
async fn own_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    // This sends nothing: it only picks the address that packets to the internet would leave from.
    socket
        .connect((Ipv4Addr::new(192, 0, 2, 1), 9))
        .await
        .ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) if address.is_private() => Some(address),
        _ => None,
    }
}

/// Asks every computer of the tailnet that is online.
async fn search_tailnet(found: &mpsc::UnboundedSender<Machine>) {
    let Some(tailnet) = Tailnet::list().await else {
        return;
    };
    let mut candidates = Vec::new();
    for peer in tailnet.online() {
        let Some(host) = peer.host().await else {
            continue;
        };
        for address in [host.clone(), format!("{host}:{OS_SERVICES_PORT}")] {
            if let Ok(address) = address.parse() {
                candidates.push(Candidate {
                    name: peer.name().to_owned(),
                    address,
                    network: Network::Tailnet,
                });
            }
        }
    }
    ask_all(candidates, TAILNET_PATIENCE, found).await;
}

/// A machine that may be one to connect to.
struct Candidate {
    name: String,
    address: DeviceAddress,
    network: Network,
}

async fn ask_all(
    candidates: impl IntoIterator<Item = Candidate>,
    patience: Duration,
    found: &mpsc::UnboundedSender<Machine>,
) {
    let turns = Arc::new(Semaphore::new(AT_ONCE));
    let mut asking = JoinSet::new();
    for candidate in candidates {
        let (turns, found) = (Arc::clone(&turns), found.clone());
        asking.spawn(async move {
            let Ok(_turn) = turns.acquire().await else {
                return;
            };
            let Candidate {
                name,
                address,
                network,
            } = candidate;
            let answer = tokio::time::timeout(patience, ask(&address)).await;
            if let Ok(Some(kind)) = answer {
                let machine = Machine {
                    name,
                    address,
                    kind,
                    network,
                };
                if found.send(machine).is_err() {
                    tracing::debug!("a machine was found after the search ended");
                }
            }
        });
    }
    while asking.join_next().await.is_some() {}
}

/// What `tailscale status --json` says.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Tailnet {
    /// The other computers by their keys, `null` when there are none.
    peer: Option<BTreeMap<String, Peer>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Peer {
    /// Its full name in the DNS of the tailnet, with a dot at the end.
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "TailscaleIPs")]
    addresses: Option<Vec<IpAddr>>,
    online: bool,
}

impl Tailnet {
    /// Asks Tailscale; `None` without it, or while it is off.
    async fn list() -> Option<Self> {
        for program in TAILSCALE {
            let mut command = Command::new(program);
            command.args(["status", "--json"]).kill_on_drop(true);
            let output = match tokio::time::timeout(LIST_PATIENCE, command.output()).await {
                Ok(Ok(output)) => output,
                Ok(Err(err)) => {
                    tracing::debug!(program, %err, "Tailscale did not start");
                    continue;
                }
                Err(_) => {
                    tracing::debug!(program, "Tailscale did not answer in time");
                    return None;
                }
            };
            return serde_json::from_slice(&output.stdout)
                .inspect_err(|err| tracing::debug!(%err, "Tailscale said something else"))
                .ok();
        }
        None
    }

    fn online(&self) -> impl Iterator<Item = &Peer> {
        let peers = self.peer.iter().flat_map(BTreeMap::values);
        peers.filter(|peer| peer.online)
    }
}

impl Peer {
    /// The first part of its full name, by which the user knows it.
    fn name(&self) -> &str {
        self.dns_name.split('.').next().unwrap_or_default()
    }

    /// Its full name, or its address where this computer does not resolve the tailnet's names.
    async fn host(&self) -> Option<String> {
        let name = self.dns_name.trim_end_matches('.');
        if !name.is_empty() && tokio::net::lookup_host((name, 0)).await.is_ok() {
            return Some(name.to_owned());
        }
        let address = self.addresses.iter().flatten().next()?;
        Some(address.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use serde_json::json;

    #[test]
    fn only_computers_that_are_online_are_asked() -> googletest::Result<()> {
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
                "nodekey:2": {"DNSName": "laptop.example.ts.net.", "Online": false},
                "nodekey:3": {},
            },
        }))?;
        let names: Vec<_> = tailnet.online().map(Peer::name).collect();
        assert_that!(names, eq(&["office"]));

        // Alone in a tailnet, or signed out
        for listed in [r#"{"Peer": null}"#, "{}"] {
            let tailnet: Tailnet = serde_json::from_str(listed)?;
            assert_that!(tailnet.online().count(), eq(0));
        }
        Ok(())
    }

    /// Any web server can answer; only what a device says makes it one.
    #[test]
    fn the_status_tells_what_a_machine_is() {
        for (status, expected) in [
            (r#"{"isSetup": true}"#, Some(Kind::JetKvm)),
            (r#"{"isSetup": false}"#, Some(Kind::JetKvm)),
            (
                r#"{"isSetup": true, "source": "guest"}"#,
                Some(Kind::Computer),
            ),
            (r#"{"status": "ok"}"#, None),
            ("<html></html>", None),
        ] {
            assert_that!(kind(status.as_bytes()), eq(expected), "{status}");
        }
    }

    /// A name that does not resolve leaves the address.
    #[tokio::test]
    async fn a_computer_has_an_address_without_a_name() {
        let peer = Peer {
            dns_name: "office.example.invalid.".into(),
            addresses: Some(vec![Ipv4Addr::new(100, 64, 0, 7).into()]),
            online: true,
        };
        assert_that!(peer.host().await, some(eq("100.64.0.7")));
    }
}
