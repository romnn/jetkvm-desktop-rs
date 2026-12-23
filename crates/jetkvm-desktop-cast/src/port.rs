//! The UDP ports the TV gets its pictures and its sound from.

use std::net::{IpAddr, SocketAddr};

use tokio::net::UdpSocket;

use crate::host::Stream;

/// A port of a stream, which sends to where the TV pinged it from last.
pub(crate) struct Port {
    socket: UdpSocket,
    tv: IpAddr,
    /// What the TV's pings begin with.
    ping: [u8; 16],
    /// Where the TV wants its packets, once it has shown that.
    address: Option<SocketAddr>,
}

impl Port {
    /// Opens `port` for `stream`, or returns `None` when another program has it.
    pub(crate) async fn open(stream: &Stream, port: u16, ping: [u8; 16]) -> Option<Self> {
        Some(Self {
            socket: stream.bind(port).await?,
            tv: stream.launch.tv,
            ping,
            address: None,
        })
    }

    /// Waits for the next ping of the TV, or forever without a port.
    pub(crate) async fn pinged(port: Option<&mut Self>) {
        let Some(port) = port else {
            return std::future::pending().await;
        };
        let mut packet = [0; 64];
        loop {
            // An error is that of an earlier packet, such as to a TV that is gone.
            if let Ok((length, from)) = port.socket.recv_from(&mut packet).await
                && from.ip() == port.tv
                && packet
                    .get(..length)
                    .is_some_and(|packet| packet.starts_with(&port.ping))
            {
                port.address = Some(from);
                return;
            }
        }
    }

    /// Whether the TV has shown where it wants its packets.
    pub(crate) fn is_ready(&self) -> bool {
        self.address.is_some()
    }

    pub(crate) async fn send(&self, packet: &[u8]) -> std::io::Result<()> {
        if let Some(address) = self.address {
            self.socket.send_to(packet, address).await?;
        }
        Ok(())
    }
}
