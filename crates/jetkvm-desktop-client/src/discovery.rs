//! Finds the machines there are to connect to, on the local network and on the user's tailnet.
//!
//! A JetKVM does not announce itself, so each address of the local network is asked, as is each
//! computer that Tailscale lists.
//! The question is one that a device answers without a login, and it leaves whoever is connected to
//! it alone.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Stdio;
use std::time::Duration;

use futures_util::future::join_all;
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::HOST;
use hyper::{Request, StatusCode};
use if_addrs::IfAddr;
use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::address::DeviceAddress;
use crate::http::exchange;

/// How long a machine on the local network has to answer, and one that may be far away.
const LOCAL_PATIENCE: Duration = Duration::from_secs(1);
const PATIENCE: Duration = Duration::from_secs(3);

/// How long Tailscale has to list the computers of the tailnet.
const LIST_PATIENCE: Duration = Duration::from_secs(5);

/// How many machines are asked at the same time.
/// macOS lets a program have no more than 256 connections and files open.
const AT_ONCE: usize = 64;

/// Where a JetKVM listens, and where OS Services does in its own instructions.
const PORTS: [u16; 2] = [80, 8080];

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

/// A machine that was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// Its name on the tailnet, or its IP address.
    pub name: String,
    /// The address to connect to.
    pub address: DeviceAddress,
    /// The same address with its full name on the tailnet, by which the user may know it.
    pub by_name: Option<DeviceAddress>,
    /// What it is.
    pub kind: Kind,
}

/// Asks machines what they are, a limited number at the same time.
#[derive(Debug)]
pub struct Search {
    turns: Semaphore,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            turns: Semaphore::new(AT_ONCE),
        }
    }
}

impl Search {
    /// Asks the machine at `address` what it is; `None` when it does not answer in time, or is
    /// something else.
    pub async fn identify(&self, address: &DeviceAddress) -> Option<Kind> {
        self.ask(address, PATIENCE).await
    }

    /// Looks everywhere once, and hands over each machine as soon as it answers.
    pub async fn look_around(&self, found: impl Fn(Machine)) {
        let local = async {
            let addresses = neighbours();
            let candidates = addresses.into_iter().map(|address| Candidate {
                name: address.to_string(),
                address: SocketAddr::from((address, PORTS[0])).into(),
                by_name: None,
            });
            self.ask_all(candidates, LOCAL_PATIENCE, &found).await;
        };
        let tailnet = async {
            let tailnet = Tailnet::list().await.unwrap_or_default();
            let candidates = tailnet.online().flat_map(Peer::candidates);
            self.ask_all(candidates, PATIENCE, &found).await;
        };
        tokio::join!(local, tailnet);
    }

    async fn ask_all(
        &self,
        candidates: impl Iterator<Item = Candidate>,
        patience: Duration,
        found: &impl Fn(Machine),
    ) {
        let ask = async |candidate: Candidate| {
            if let Some(kind) = self.ask(&candidate.address, patience).await {
                found(Machine {
                    name: candidate.name,
                    address: candidate.address,
                    by_name: candidate.by_name,
                    kind,
                });
            }
        };
        join_all(candidates.map(ask)).await;
    }

    async fn ask(&self, address: &DeviceAddress, patience: Duration) -> Option<Kind> {
        let _turn = self.turns.acquire().await.ok()?;
        let status = tokio::time::timeout(patience, status(address)).await.ok()?;
        kind(&status?)
    }
}

/// Reads what the machine at `address` says about itself before a login.
async fn status(address: &DeviceAddress) -> Option<Bytes> {
    let request = Request::get("/device/status")
        .header(HOST, address.to_string())
        .body(Full::new(Bytes::new()))
        .ok()?;
    let answer = exchange(address, request).await.ok()?;
    (answer.status() == StatusCode::OK).then(|| answer.into_body())
}

/// Tells what a machine is from the status it answered with.
fn kind(status: &[u8]) -> Option<Kind> {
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

/// A machine that may be one to connect to.
struct Candidate {
    name: String,
    address: DeviceAddress,
    by_name: Option<DeviceAddress>,
}

/// Returns the other addresses of the private networks this computer is in.
fn neighbours() -> BTreeSet<Ipv4Addr> {
    let interfaces = if_addrs::get_if_addrs()
        .inspect_err(|err| tracing::warn!(%err, "the network interfaces could not be listed"))
        .unwrap_or_default();
    let mut addresses = BTreeSet::new();
    let mut own = BTreeSet::new();
    for interface in interfaces {
        let (up, tunnel) = (interface.is_oper_up(), interface.is_p2p());
        let IfAddr::V4(network) = interface.addr else {
            continue;
        };
        own.insert(network.ip);
        if up && !tunnel && network.ip.is_private() {
            addresses.extend(around(network.ip, network.prefixlen));
        }
    }
    addresses.difference(&own).copied().collect()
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
struct Tailnet {
    /// The other computers by their keys, `null` when there are none.
    peer: Option<BTreeMap<String, Peer>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Peer {
    /// Its full name in the DNS of the tailnet, with a dot at the end, empty without that DNS.
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "TailscaleIPs")]
    addresses: Option<Vec<IpAddr>>,
    online: bool,
}

impl Tailnet {
    /// Asks Tailscale; `None` without it, or while its service does not run.
    async fn list() -> Option<Self> {
        for program in TAILSCALE {
            let mut command = Command::new(program);
            command.args(["status", "--json"]);
            command.stdin(Stdio::null()).kill_on_drop(true);
            match tokio::time::timeout(LIST_PATIENCE, command.output()).await {
                Ok(Ok(output)) if output.status.success() => {
                    return serde_json::from_slice(&output.stdout)
                        .inspect_err(|err| tracing::warn!(%err, "Tailscale's list was not read"))
                        .ok();
                }
                Ok(Ok(output)) => {
                    tracing::debug!(program, status = %output.status, "Tailscale gave no list");
                }
                Ok(Err(err)) => tracing::debug!(program, %err, "Tailscale did not start"),
                Err(_) => tracing::debug!(program, "Tailscale did not answer in time"),
            }
        }
        None
    }

    fn online(&self) -> impl Iterator<Item = &Peer> {
        let peers = self.peer.iter().flat_map(BTreeMap::values);
        peers.filter(|peer| peer.online)
    }
}

impl Peer {
    /// Where it may be one to connect to.
    ///
    /// It is reached by the address that Tailscale vouches for.
    /// Its name could lead elsewhere where another DNS than the tailnet's answers.
    fn candidates(&self) -> impl Iterator<Item = Candidate> {
        let host = self.dns_name.trim_end_matches('.');
        let address = self.addresses.iter().flatten().next().copied();
        address.into_iter().flat_map(move |address| {
            PORTS.map(|port| Candidate {
                name: match host.split('.').next() {
                    Some(name) if !name.is_empty() => name.to_owned(),
                    _ => address.to_string(),
                },
                address: SocketAddr::from((address, port)).into(),
                by_name: format!("{host}:{port}").parse().ok(),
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

    /// Each computer that is online is asked where a JetKVM and OS Services listen, by its address
    /// and under its name.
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
                let by_name = candidate.by_name.map(|address| address.to_string());
                (candidate.name, candidate.address.to_string(), by_name)
            })
            .collect();
        let expected = [
            ("office", "100.64.0.7", Some("office.example.ts.net")),
            (
                "office",
                "100.64.0.7:8080",
                Some("office.example.ts.net:8080"),
            ),
            ("fd7a:115c:a1e0::9", "[fd7a:115c:a1e0::9]", None),
            ("fd7a:115c:a1e0::9", "[fd7a:115c:a1e0::9]:8080", None),
        ]
        .map(|(name, address, by_name)| (name.into(), address.into(), by_name.map(Into::into)));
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
            let address = listener.local_addr()?.into();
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
            let search = Search::default();
            let (kind, asked) = tokio::join!(search.identify(&address), answer);
            expect_that!(kind, eq(expected), "{status} {body:.40}");
            expect_that!(asked, ok(eq(&true)));
        }
        Ok(())
    }
}
