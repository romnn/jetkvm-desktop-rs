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
mod stream;
mod video;
mod web;

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::moonlight::host::Host;
use crate::moonlight::identity::Identity;
use crate::{CastError, Command, FAREWELL, Options, Worker};

pub use identity::IdentityError;

/// The ports Moonlight expects, all counted from the first.
const HTTP_PORT: u16 = 47989;
const HTTPS_PORT: u16 = 47984;
const RTSP_PORT: u16 = 48010;
const VIDEO_PORT: u16 = 47998;
const CONTROL_PORT: u16 = 47999;
const AUDIO_PORT: u16 = 48000;

/// The ports a TV connects to, open for as long as it is switched on.
struct Ports {
    http: TcpListener,
    https: TcpListener,
    rtsp: TcpListener,
}

impl<P> Worker<P> {
    /// Is there for the TVs until it is switched off.
    pub(crate) async fn serve_tvs(&mut self) -> Result<(), CastError> {
        // The ports first: whoever has them is the one to read and write the identity.
        let ports = Ports {
            http: listen(HTTP_PORT).await?,
            https: listen(HTTPS_PORT).await?,
            rtsp: listen(RTSP_PORT).await?,
        };
        // Forgetting the TVs ends everything there is of them, and begins anew without them.
        while self.serve_paired(&ports).await? {
            self.forgetting = true;
        }
        Ok(())
    }

    /// Is there for the paired TVs, and those that pair, until it is switched off or the user
    /// forgets them; returns whether they did.
    ///
    /// All that belongs to the TVs ends with this, before anything else is reported.
    async fn serve_paired(&mut self, ports: &Ports) -> Result<bool, CastError> {
        let Options { name, identity } = &self.options;
        let identity = open_identity(identity, &mut self.forgetting)?;
        let tls = web::tls(&identity).map_err(CastError::Certificate)?;
        let host = Host::new(name, identity, self.pictures.codec, &self.events);
        let daemon = advertise(&host);
        host.report();

        let (orders, received) = mpsc::unbounded_channel();
        let commands = &mut self.commands;
        let admit = async {
            // The first to end drops the others, and with them every connection, what a TV
            // launched, and the orders, which ends the streams.
            let forgotten = tokio::select! {
                forgotten = follow(&host, commands) => forgotten,
                never = web::serve(&host, &ports.http, &ports.https, tls) => match never {},
                never = rtsp::serve(&host, &ports.rtsp, orders) => match never {},
            };
            if let Some(daemon) = daemon {
                end_advertising(&daemon).await;
            }
            forgotten
        };
        let streams = stream::serve(&host, received, &mut self.pictures, &mut self.sounds);
        let (forgotten, ()) = tokio::join!(admit, streams);
        Ok(forgotten)
    }
}

/// Reads the identity in the file at `path`, without its TVs while they are to be forgotten,
/// which is done once the file says so.
fn open_identity(path: &Path, forgetting: &mut bool) -> Result<Identity, IdentityError> {
    let mut identity = Identity::open(path)?;
    if *forgetting {
        identity.forget_all()?;
        *forgetting = false;
    }
    Ok(identity)
}

/// Enters the PINs until the TVs are not to be served any more; returns whether that is because
/// the user forgets them.
async fn follow(host: &Host<'_>, commands: &mut mpsc::UnboundedReceiver<Command>) -> bool {
    loop {
        match commands.recv().await {
            Some(Command::EnterPin { request, pin }) => host.enter_pin(request, &pin),
            Some(Command::ForgetTvs) => return true,
            // It is on already.
            Some(Command::Switch(true)) => {}
            Some(Command::Switch(false)) | None => return false,
        }
    }
}

async fn listen(port: u16) -> Result<TcpListener, CastError> {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .map_err(|source| CastError::Port { port, source })
}

/// Tells the network that TVs can find this computer here, until [`end_advertising`].
///
/// Without that, a TV can still be given the computer's address.
fn advertise(host: &Host<'_>) -> Option<ServiceDaemon> {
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
async fn end_advertising(daemon: &ServiceDaemon) {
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
