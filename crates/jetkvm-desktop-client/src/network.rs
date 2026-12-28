//! Which network a session's packets go over, as far as this computer can tell.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use if_addrs::IfAddr;

use crate::discovery::{Peer, Tailnet};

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

impl Network {
    /// Returns the network that leads to `address`, without the way that Tailscale takes in it.
    #[must_use]
    pub fn to(address: IpAddr) -> Self {
        let address = address.to_canonical();
        if is_of_tailscale(address) {
            Self::Tailscale(None)
        } else if address.is_loopback() || is_near(address) {
            Self::Local
        } else {
            Self::Other
        }
    }
}

/// Asks Tailscale's program for the way to the computer that has `address` in the tailnet.
///
/// `None` says that nobody knows, as when that program is not there, does not answer in time, or has
/// sent nothing to that computer for minutes.
pub async fn road(address: IpAddr) -> Option<Road> {
    let tailnet = Tailnet::list().await?;
    let peer = tailnet.peer_at(address.to_canonical())?;
    road_of(peer, is_near)
}

/// Returns the way to `peer`, where `is_near` tells whether this computer is in the network of an
/// address.
fn road_of(peer: &Peer, is_near: impl Fn(IpAddr) -> bool) -> Option<Road> {
    // Tailscale chooses a way only for a computer that it sends something to.
    if !peer.active {
        return None;
    }
    if let Some(address) = peer.current_address() {
        return match address.ip().to_canonical() {
            IpAddr::V4(address) if is_private(address) => Some(Road::Local),
            // A provider shares one of these among its customers, on either side of whose router it can be.
            IpAddr::V4(address) if is_shared(address) => None,
            IpAddr::V4(_) => Some(Road::Internet),
            IpAddr::V6(address) if is_private_v6(address) => Some(Road::Local),
            // Two computers in one network have public addresses too.
            address @ IpAddr::V6(_) => is_near(address).then_some(Road::Local),
        };
    }
    // Every computer has a relay to fall back on, which is in use while there is no address.
    let relayed = !peer.relay.is_empty() || !peer.forwarder.is_empty();
    relayed.then_some(Road::Relay)
}

/// Whether `address` is one of those that Tailscale gives to computers.
fn is_of_tailscale(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_shared(address),
        IpAddr::V6(address) => matches!(address.segments(), [0xfd7a, 0x115c, 0xa1e0, ..]),
    }
}

/// Whether `address` is in 100.64.0.0/10.
fn is_shared(address: Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();
    first == 100 && second & 0xc0 == 64
}

fn is_private(address: Ipv4Addr) -> bool {
    address.is_private() || address.is_link_local() || address.is_loopback()
}

fn is_private_v6(address: Ipv6Addr) -> bool {
    address.is_unique_local() || address.is_unicast_link_local() || address.is_loopback()
}

/// Whether this computer has an address in the same network as `address`, other than through a tunnel.
fn is_near(address: IpAddr) -> bool {
    let interfaces = if_addrs::get_if_addrs()
        .inspect_err(|err| tracing::warn!(%err, "the network interfaces could not be listed"))
        .unwrap_or_default();
    interfaces
        .iter()
        .filter(|interface| interface.is_oper_up() && !interface.is_p2p())
        .any(|interface| shares_network(&interface.addr, address))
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
        let office: IpAddr = "100.64.0.7".parse()?;
        // This computer is in one network with a public address.
        let is_near = |address: IpAddr| address.to_string().starts_with("2001:db8:1::");
        for (more, road) in [
            (
                json!({ "CurAddr": "192.168.1.20:41641" }),
                Some(Road::Local),
            ),
            (json!({ "CurAddr": "169.254.3.4:41641" }), Some(Road::Local)),
            (json!({ "CurAddr": "[fe80::1]:41641" }), Some(Road::Local)),
            (
                json!({ "CurAddr": "[fd12:3456::1]:41641" }),
                Some(Road::Local),
            ),
            (
                json!({ "CurAddr": "203.0.113.9:41641" }),
                Some(Road::Internet),
            ),
            // It can be on either side of the provider's router.
            (json!({ "CurAddr": "100.70.0.1:41641" }), None),
            // Public addresses of version 6, in this computer's network and in another one
            (
                json!({ "CurAddr": "[2001:db8:1::5]:41641" }),
                Some(Road::Local),
            ),
            (json!({ "CurAddr": "[2001:db8:2::5]:41641" }), None),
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
            let tailnet = tailnet(&more)?;
            let peer = tailnet.peer_at(office).or_fail()?;
            expect_that!(road_of(peer, is_near), eq(road), "{more}");
        }
        Ok(())
    }

    /// What is behind a computer of the tailnet, as its router or its way to the internet, is not that
    /// computer.
    #[gtest]
    fn only_its_own_addresses_lead_to_a_computer() -> googletest::Result<()> {
        let more = json!({ "PrimaryRoutes": ["192.0.2.0/24"], "ExitNode": true });
        let tailnet = tailnet(&more)?;
        for (address, found) in [
            ("100.64.0.7", true),
            ("fd7a:115c:a1e0::7", true),
            ("100.64.0.8", false),
            ("192.0.2.5", false),
        ] {
            let peer = tailnet.peer_at(address.parse()?);
            expect_that!(peer.is_some(), eq(found), "{address}");
        }
        Ok(())
    }

    /// Tailscale's addresses are known by their range, and this computer is always near itself.
    #[gtest]
    fn an_address_tells_its_network() -> googletest::Result<()> {
        for (address, network) in [
            ("100.64.0.7", Network::Tailscale(None)),
            ("100.127.255.254", Network::Tailscale(None)),
            ("fd7a:115c:a1e0::7", Network::Tailscale(None)),
            ("::ffff:100.64.0.7", Network::Tailscale(None)),
            ("127.0.0.1", Network::Local),
            ("::1", Network::Local),
            // Nobody has these, which are for documentation.
            ("192.0.2.5", Network::Other),
            ("2001:db8::5", Network::Other),
        ] {
            expect_that!(Network::to(address.parse()?), eq(network), "{address}");
        }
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
