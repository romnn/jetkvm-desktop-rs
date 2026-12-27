//! Connections to a device's web server, and single requests to it.

use std::convert::Infallible;
use std::error::Error;
use std::future::{Ready, ready};
use std::net::{IpAddr, SocketAddr};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::{Request, Response, Uri};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::Name;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tower_service::Service;

use crate::address::DeviceAddress;

/// The longest answer that is read, far more than a device ever sends.
const LONGEST_ANSWER: usize = 64 * 1024;

/// The longest head of an answer.
const LONGEST_HEAD: usize = 16 * 1024;

/// A request that got no answer.
#[derive(Debug, thiserror::Error)]
pub enum ExchangeError {
    /// The device could not be reached.
    #[error("failed to reach the device")]
    Connect(#[source] Box<dyn Error + Send + Sync>),
    /// The exchange broke off.
    #[error("the exchange failed")]
    Http(#[from] hyper::Error),
    /// The answer broke off, or is longer than any of a device.
    #[error("reading the answer failed")]
    Body(#[source] Box<dyn Error + Send + Sync>),
}

/// Looks up the addresses a session with the device can use.
pub(crate) async fn resolve(address: &DeviceAddress) -> std::io::Result<Vec<SocketAddr>> {
    let resolved = tokio::net::lookup_host(address.host_and_port()).await?;
    // The device serves signaling at a link-local IPv6 address, but offers none for media.
    let usable: Vec<_> = resolved
        .filter(|address| {
            !matches!(address.ip(), IpAddr::V6(address) if address.is_unicast_link_local())
        })
        .collect();
    if usable.is_empty() {
        let kind = std::io::ErrorKind::NotFound;
        return Err(std::io::Error::new(kind, "no usable addresses"));
    }
    Ok(usable)
}

/// Connects to the device at whichever of its `addresses` answers, within `limit`.
///
/// The first IPv6 and the first IPv4 address are tried side by side, and the next of each once one has
/// refused or had its share of the time, so one that does not answer leaves enough for the others.
pub(crate) async fn connect(
    addresses: Vec<SocketAddr>,
    limit: Duration,
) -> Result<TcpStream, Box<dyn Error + Send + Sync>> {
    let mut connector = HttpConnector::new_with_resolver(Resolved(addresses));
    connector.set_connect_timeout(Some(limit));
    // The name only stands for the addresses, which have the port too.
    let stream = connector.call(Uri::from_static("http://device")).await?;
    Ok(stream.into_inner())
}

/// Gives hyper-util's connector the addresses that are known already.
#[derive(Debug, Clone)]
struct Resolved(Vec<SocketAddr>);

impl Service<Name> for Resolved {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Name) -> Self::Future {
        ready(Ok(self.0.clone().into_iter()))
    }
}

/// Sends `request` to the device at `address` over a connection of its own, which has to be there
/// within `limit`, and returns the whole answer.
pub(crate) async fn exchange(
    address: &DeviceAddress,
    request: Request<Full<Bytes>>,
    limit: Duration,
) -> Result<Response<Bytes>, ExchangeError> {
    let started = Instant::now();
    let addresses = resolve(address)
        .await
        .map_err(|err| ExchangeError::Connect(err.into()))?;
    let stream = connect(addresses, limit.saturating_sub(started.elapsed()))
        .await
        .map_err(ExchangeError::Connect)?;
    let (mut sender, connection) = http1::Builder::new()
        .max_buf_size(LONGEST_HEAD)
        .handshake(TokioIo::new(stream))
        .await?;
    let answer = async {
        let (head, body) = sender.send_request(request).await?.into_parts();
        let body = Limited::new(body, LONGEST_ANSWER).collect().await;
        let body = body.map_err(ExchangeError::Body)?.to_bytes();
        Ok(Response::from_parts(head, body))
    };
    // The connection makes progress only while it is polled, and closes when it is dropped
    // here, after the answer.
    // One that ends first fails the pending request.
    tokio::pin!(connection, answer);
    tokio::select! {
        answer = &mut answer => answer,
        ended = &mut connection => {
            ended?;
            answer.await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use tokio::net::TcpListener;

    /// An address that does not answer leaves enough of the time to connect to the next one.
    #[tokio::test]
    async fn an_address_that_does_not_answer_is_passed_over() -> googletest::Result<()> {
        let silent = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)?;
        silent.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())?;
        silent.listen(0)?;
        let silent_at = silent.local_addr()?.as_socket().or_fail()?;
        // Once its queue is full, the system answers no more connections; Windows refuses them.
        let limit = Duration::from_millis(200);
        let mut queue = Vec::new();
        while let Ok(Ok(stream)) = tokio::time::timeout(limit, TcpStream::connect(silent_at)).await
        {
            queue.push(stream);
        }

        let device = TcpListener::bind("127.0.0.1:0").await?;
        let address = device.local_addr()?;
        let limit = Duration::from_secs(4);
        let connected =
            tokio::time::timeout(limit, connect(vec![silent_at, address], limit)).await?;
        assert_that!(connected.or_fail()?.peer_addr()?, eq(address));
        Ok(())
    }
}
