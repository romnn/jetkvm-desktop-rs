//! Moonlight's way to a TV: this computer is one that Moonlight plays from.
//!
//! The TV finds it, pairs with it by the PIN the TV shows, and launches the stream.

mod audio;
mod control;
mod host;
mod identity;
mod packets;
mod pairing;
mod port;
mod rtsp;
pub(crate) mod stream;
mod video;
mod web;

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;

use crate::moonlight::identity::Identity;
use crate::playback::Order;
use crate::{CastError, FAREWELL};

pub(crate) use host::Host;
pub use identity::IdentityError;
pub(crate) use web::tls;

/// The ports Moonlight expects, all counted from the first.
const HTTP_PORT: u16 = 47989;
const HTTPS_PORT: u16 = 47984;
const RTSP_PORT: u16 = 48010;
const VIDEO_PORT: u16 = 47998;
const CONTROL_PORT: u16 = 47999;
const AUDIO_PORT: u16 = 48000;

/// The ports a TV connects to, open for as long as it is switched on.
pub(crate) struct Ports {
    http: TcpListener,
    https: TcpListener,
    rtsp: TcpListener,
}

impl Ports {
    pub(crate) async fn open() -> Result<Self, CastError> {
        Ok(Self {
            http: listen(HTTP_PORT).await?,
            https: listen(HTTPS_PORT).await?,
            rtsp: listen(RTSP_PORT).await?,
        })
    }
}

/// Is there for the paired TVs, and those that pair, and orders the streams they launch, until
/// it is dropped, and with it every connection and what a TV launched.
pub(crate) async fn serve(
    host: &Host<'_>,
    ports: &Ports,
    tls: TlsAcceptor,
    orders: mpsc::UnboundedSender<Order>,
) -> Infallible {
    tokio::select! {
        never = web::serve(host, &ports.http, &ports.https, tls) => never,
        never = rtsp::serve(host, &ports.rtsp, orders) => never,
    }
}

/// Reads the identity in the file at `path`, without its TVs while they are to be forgotten,
/// which is done once the file says so.
pub(crate) fn open_identity(path: &Path, forgetting: &mut bool) -> Result<Identity, IdentityError> {
    let mut identity = Identity::open(path)?;
    if *forgetting {
        identity.forget_all()?;
        *forgetting = false;
    }
    Ok(identity)
}

async fn listen(port: u16) -> Result<TcpListener, CastError> {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .map_err(|source| CastError::Port { port, source })
}

/// Tells the network that TVs can find this computer here, until [`end_advertising`].
///
/// Without that, a TV can still be given the computer's address.
pub(crate) fn advertise(host: &Host<'_>) -> Option<ServiceDaemon> {
    let warn = |err: &mdns_sd::Error| {
        tracing::warn!(%err, "TVs do not find this computer by themselves");
    };
    let daemon = ServiceDaemon::new().inspect_err(warn).ok()?;
    register(&daemon, host).unwrap_or_else(|err| warn(&err));
    Some(daemon)
}

fn register(daemon: &ServiceDaemon, host: &Host<'_>) -> Result<(), mdns_sd::Error> {
    // The ports are open for IPv4 alone.
    daemon.disable_interface(IfKind::IPv6)?;
    let name = format!("jetkvm-{}.local.", host.id());
    let service = ServiceInfo::new(
        "_nvstream._tcp.local.",
        host.name,
        &name,
        "",
        HTTP_PORT,
        None,
    )?
    .enable_addr_auto();
    daemon.register(service)
}

/// Ends the thread of `daemon`, and waits a moment until it has let go of its port.
pub(crate) async fn end_advertising(daemon: &ServiceDaemon) {
    let ended = async { daemon.shutdown().ok()?.recv_async().await.ok() };
    if !matches!(tokio::time::timeout(FAREWELL, ended).await, Ok(Some(_))) {
        tracing::debug!("the announcement to the TVs did not end in time");
    }
}

/// Whether `address` is on a private network, the only place TVs are served.
fn is_local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            // The last is the range of overlay networks, such as Tailscale's.
            address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || (first == 100 && second & 0xc0 == 64)
        }
        // The ports are open for IPv4 alone.
        IpAddr::V6(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// TVs the user has forgotten stay forgotten when their file cannot be written at first: it
    /// is written the next time, before anything reads who is in it.
    #[test]
    fn forgotten_tvs_stay_forgotten() -> googletest::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("computer.pem");
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        Identity::open(&path)?.pair(tv.certificate().clone())?;
        let mut forgetting = true;

        // A directory is in the file's place for a while.
        let kept = directory.path().join("kept.pem");
        std::fs::rename(&path, &kept)?;
        std::fs::create_dir(&path)?;
        assert_that!(
            open_identity(&path, &mut forgetting).err(),
            some(anything())
        );
        std::fs::remove_dir(&path)?;
        std::fs::rename(&kept, &path)?;
        assert_that!(Identity::open(&path)?.paired(), len(eq(1)));

        assert_that!(open_identity(&path, &mut forgetting)?.paired(), is_empty());
        assert_that!(forgetting, eq(false));
        assert_that!(Identity::open(&path)?.paired(), is_empty());
        Ok(())
    }
}
