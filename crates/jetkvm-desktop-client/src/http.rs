//! Single requests to a device's web server.

use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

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
    Connect(#[source] std::io::Error),
    /// The exchange broke off.
    #[error("the exchange failed")]
    Http(#[from] hyper::Error),
    /// The answer broke off, or is longer than any of a device.
    #[error("reading the answer failed")]
    Body(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Sends `request` to the device at `address` over a connection of its own, and returns the whole
/// answer.
pub(crate) async fn exchange(
    address: &DeviceAddress,
    request: Request<Full<Bytes>>,
) -> Result<Response<Bytes>, ExchangeError> {
    let stream = TcpStream::connect(address.host_and_port())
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
