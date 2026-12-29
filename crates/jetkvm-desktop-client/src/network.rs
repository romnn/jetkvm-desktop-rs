//! Which network a session's packets go over, as far as this computer can tell.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use if_addrs::IfAddr;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use crate::discovery::{Peer, Tailnet};

/// How long Tailscale's program has to answer.
const PATIENCE: Duration = Duration::from_secs(2);

/// The network between this computer and the other end of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// One that this computer is in itself.
    Local,
    /// A tailnet, and the way that Tailscale takes there, where that is known.
    Tailscale(Option<Road>),
    /// Any other, such as the internet, or the network of a company behind its router.
    Other,
}

/// The way that Tailscale takes to another computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Road {
    /// Straight, through the local network.
    Local,
    /// Straight, through the internet.
    Internet,
    /// Through a relay, as it found no way straight there.
    Relay,
}

/// Finds out which network leads to `address`, or returns `None` where Tailscale would know and does not
/// answer.
///
/// Reading the list of a large tailnet takes a while, so all of it is done apart from the threads of the
/// runtime, which may receive video.
/// Dropping the future ends the program that it asks.
pub async fn find(address: IpAddr) -> Option<Network> {
    apart(network_to(address.to_canonical())).await?
}

/// Runs `work` on a thread of its own until it is done or this future is dropped.
async fn apart<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> Option<T> {
    let (_wanted, unwanted) = oneshot::channel::<()>();
    let runtime = Handle::current();
    let done = tokio::task::spawn_blocking(move || {
        runtime.block_on(async {
            tokio::select! {
                _ = unwanted => None,
                done = work => Some(done),
            }
        })
    });
    done.await.ok().flatten()
}

async fn network_to(address: IpAddr) -> Option<Network> {
    let is_near = is_near();
    if is_near(address) {
        return Some(Network::Local);
    }
    if !is_of_tailscale(address) {
        return Some(Network::Other);
    }
    let tailnet = tokio::time::timeout(PATIENCE, Tailnet::list()).await;
    network_in(tailnet.ok().flatten().as_ref(), address, is_near)
}

/// Returns the network to `address`, which is in a range of Tailscale's, once that has listed the `tailnet`.
///
/// Others give out addresses of the same range, such as a provider or another VPN.
fn network_in(
    tailnet: Option<&Tailnet>,
    address: IpAddr,
    is_near: impl Fn(IpAddr) -> bool,
) -> Option<Network> {
    let peer = tailnet?.peer_at(address);
    Some(peer.map_or(Network::Other, |peer| {
        Network::Tailscale(road_to(peer, is_near))
    }))
}

fn road_to(peer: &Peer, is_near: impl Fn(IpAddr) -> bool) -> Option<Road> {
    // Tailscale chooses a way only for a computer that it sends something to.
    if !peer.active {
        return None;
    }
    if peer.current_address.is_empty() {
        // Every computer has a relay to fall back on, which is in use while there is no address.
        let is_relayed = !peer.relay.is_empty() || !peer.forwarder.is_empty();
        return is_relayed.then_some(Road::Relay);
    }
    let address: SocketAddr = peer.current_address.parse().ok()?;
    match address.ip().to_canonical() {
        address if is_near(address) => Some(Road::Local),
        // The others can be behind a router here, or in this network under a prefix of its own.
        IpAddr::V4(address)
            if !address.is_private() && !address.is_link_local() && !is_shared(address) =>
        {
            Some(Road::Internet)
        }
        _ => None,
    }
}

/// Whether `address` is in the ranges from which Tailscale takes those of its computers.
fn is_of_tailscale(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_shared(address),
        IpAddr::V6(address) => matches!(address.segments(), [0xfd7a, 0x115c, 0xa1e0, ..]),
    }
}

/// Whether `address` is in 100.64.0.0/10, which providers also share among their customers.
fn is_shared(address: Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();
    first == 100 && second & 0xc0 == 64
}

/// Returns what tells whether this computer is in the same network as an address, other than through a
/// tunnel.
fn is_near() -> impl Fn(IpAddr) -> bool {
    let mut interfaces = if_addrs::get_if_addrs()
        .inspect_err(|err| tracing::warn!(%err, "the network interfaces could not be listed"))
        .unwrap_or_default();
    interfaces.retain(|interface| interface.is_oper_up() && !interface.is_p2p());
    move |address| {
        interfaces
            .iter()
            .any(|interface| shares_network(&interface.addr, address))
    }
}

fn shares_network(own: &IfAddr, address: IpAddr) -> bool {
    match (own, address) {
        (IfAddr::V4(own), IpAddr::V4(address)) => {
            let host = 32_u32.saturating_sub(own.prefixlen.into());
            let differs = own.ip.to_bits() ^ address.to_bits();
            differs.checked_shr(host).unwrap_or(0) == 0
        }
        (IfAddr::V6(own), IpAddr::V6(address)) => {
            let host = 128_u32.saturating_sub(own.prefixlen.into());
            let differs = own.ip.to_bits() ^ address.to_bits();
            differs.checked_shr(host).unwrap_or(0) == 0
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use if_addrs::{Ifv4Addr, Ifv6Addr};
    use serde_json::{Value, json};

    /// What Tailscale lists of one computer, with `more` of what it says about its way there.
    fn tailnet(more: &Value) -> googletest::Result<Tailnet> {
        let mut peer = json!({
            "DNSName": "office.example.ts.net.",
            "TailscaleIPs": ["100.64.0.7", "fd7a:115c:a1e0::7"],
            "Online": true,
            "Active": true,
            "Relay": "fra",
            "CurAddr": "",
            "PeerRelay": "",
        });
        if let (Some(peer), Some(more)) = (peer.as_object_mut(), more.as_object()) {
            peer.extend(more.clone());
        }
        Ok(serde_json::from_value(
            json!({ "Peer": { "nodekey:1": peer } }),
        )?)
    }

    /// Only an address that proves it is called local or the internet, and a relay only where Tailscale
    /// sends something and has no address to send it to.
    #[gtest]
    fn the_way_through_a_tailnet_is_what_its_address_proves() -> googletest::Result<()> {
        // This computer is in these two networks.
        let is_near = |address: IpAddr| {
            let address = address.to_string();
            address.starts_with("192.168.1.") || address.starts_with("2001:db8:1::")
        };
        for (more, road) in [
            (
                json!({ "CurAddr": "192.168.1.20:41641" }),
                Some(Road::Local),
            ),
            (
                json!({ "CurAddr": "[2001:db8:1::5]:41641" }),
                Some(Road::Local),
            ),
            (
                json!({ "CurAddr": "203.0.113.9:41641" }),
                Some(Road::Internet),
            ),
            // Behind a router here, or a provider's on either side of its router
            (json!({ "CurAddr": "192.168.2.20:41641" }), None),
            (json!({ "CurAddr": "100.70.0.1:41641" }), None),
            // Two networks of one house have public addresses of version 6 too.
            (json!({ "CurAddr": "[2001:db8:2::5]:41641" }), None),
            // One that this program cannot read is an address all the same.
            (json!({ "CurAddr": "[fe80::1%eth0]:41641" }), None),
            // Through a relay of Tailscale, and through one of the user's own
            (json!({}), Some(Road::Relay)),
            (
                json!({ "PeerRelay": "203.0.113.9:7777:vni:1" }),
                Some(Road::Relay),
            ),
            // The relay it would take is named while nothing is sent, too.
            (json!({ "Active": false }), None),
            (json!({ "Relay": "" }), None),
        ] {
            let network = network_in(Some(&tailnet(&more)?), "100.64.0.7".parse()?, is_near);
            expect_that!(network, eq(Some(Network::Tailscale(road))), "{more}");
        }
        Ok(())
    }

    /// What is behind a computer of the tailnet, as its router or its way to the internet, is not that
    /// computer, and neither is one of another VPN that uses the same addresses.
    #[gtest]
    fn only_a_computer_of_the_tailnet_is_reached_over_tailscale() -> googletest::Result<()> {
        let more = json!({ "PrimaryRoutes": ["192.0.2.0/24"], "ExitNode": true });
        let tailnet = tailnet(&more)?;
        for (address, is_of_it) in [
            ("100.64.0.7", true),
            ("fd7a:115c:a1e0::7", true),
            ("100.64.0.8", false),
            ("192.0.2.5", false),
        ] {
            let network = network_in(Some(&tailnet), address.parse()?, |_| false);
            let expected = if is_of_it {
                Network::Tailscale(Some(Road::Relay))
            } else {
                Network::Other
            };
            expect_that!(network, some(eq(expected)), "{address}");
            // Its range alone says nothing.
            let unanswered = network_in(None, address.parse()?, |_| false);
            expect_that!(unanswered, none(), "{address}");
        }
        Ok(())
    }

    /// This computer is always near itself, and nobody has the addresses for documentation.
    #[gtest]
    #[tokio::test]
    async fn an_address_tells_its_network() -> googletest::Result<()> {
        for (address, network) in [
            ("127.0.0.1", Network::Local),
            ("::ffff:127.0.0.1", Network::Local),
            ("192.0.2.5", Network::Other),
            ("2001:db8::5", Network::Other),
        ] {
            let found = find(address.parse()?).await;
            expect_that!(found, some(eq(network)), "{address}");
        }
        Ok(())
    }

    /// Work that takes long holds up nothing else on the only thread of a runtime, and ends as soon as
    /// nobody waits for it.
    #[gtest]
    #[tokio::test]
    async fn slow_work_is_done_apart() -> googletest::Result<()> {
        let (begun, has_begun) = oneshot::channel();
        let (go_on, waits) = std::sync::mpsc::channel();
        let work = apart(async move {
            begun.send(()).ok();
            waits.recv().is_ok()
        });
        let beside = async {
            has_begun.await?;
            go_on.send(())?;
            Ok(())
        };
        let (done, beside): (_, googletest::Result<()>) = tokio::join!(work, beside);
        beside?;
        expect_that!(done, some(eq(true)));

        let (running, ended) = oneshot::channel::<()>();
        let mut work = Box::pin(apart(async move {
            let _running = running;
            std::future::pending::<()>().await;
        }));
        let waited = tokio::time::timeout(Duration::from_millis(50), &mut work).await;
        expect_that!(waited, err(anything()));
        drop(work);
        expect_that!(ended.await, err(anything()));
        Ok(())
    }

    #[gtest]
    fn a_network_ends_with_its_prefix() -> googletest::Result<()> {
        let home = IfAddr::V4(Ifv4Addr {
            ip: Ipv4Addr::new(192, 0, 2, 70),
            netmask: Ipv4Addr::new(255, 255, 255, 192),
            prefixlen: 26,
            broadcast: None,
        });
        let public = IfAddr::V6(Ifv6Addr {
            ip: "2001:db8:1:2::7".parse()?,
            netmask: "ffff:ffff:ffff:ffff::".parse()?,
            prefixlen: 64,
            broadcast: None,
        });
        for (own, address, shared) in [
            (&home, "192.0.2.65", true),
            (&home, "192.0.2.129", false),
            (&home, "2001:db8:1:2::9", false),
            (&public, "2001:db8:1:2::9", true),
            (&public, "2001:db8:1:3::9", false),
        ] {
            let near = shares_network(own, address.parse()?);
            expect_that!(near, eq(shared), "{address}");
        }
        Ok(())
    }
}
