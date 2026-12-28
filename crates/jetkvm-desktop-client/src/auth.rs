//! Logs in to a device that has a password.
//!
//! The device answers `POST /auth/login-local` with a cookie that its protected routes
//! require, the signaling WebSocket included.
//! A [`Login`] carries that cookie into [`SessionOptions`](crate::session::SessionOptions).

use std::fmt;
use std::time::Duration;

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::{CONTENT_TYPE, COOKIE, HOST, RETRY_AFTER, SET_COOKIE};
use hyper::{Request, StatusCode};
use serde::Deserialize;
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::address::Endpoint;
use crate::http;
pub use crate::http::ExchangeError;

/// How long a login may take, from connecting to the device's answer.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The cookie the device's login sets over plain HTTP.
const COOKIE_NAME: &str = "authToken";

/// A login to a device.
///
/// It is for the device that gave it, and no other one gets it.
/// It stays valid until the device's login expires from inactivity or another login
/// replaces it.
#[derive(Clone)]
pub struct Login {
    /// The device that gave it.
    pub(crate) device: Endpoint,
    /// The `Cookie` header that authenticates a request to the device.
    pub(crate) cookie: HeaderValue,
}

impl fmt::Debug for Login {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The cookie grants the device; it never goes into a log.
        formatter.write_str("Login(..)")
    }
}

/// Why a device lets nobody in with a password, after which another try may help.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    /// The password is wrong.
    #[error("wrong password")]
    WrongPassword,
    /// The device refuses logins from this address for a while after failed attempts.
    #[error("too many failed attempts")]
    LockedOut {
        /// How long the device refuses logins, when it says.
        retry_after: Option<Duration>,
    },
}

/// A login the device refused or that did not complete.
#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    /// The device refused the password.
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// The device has no password, so it needs no login.
    #[error("the device has no password")]
    NoPassword,
    /// The device answered with a status a login does not expect.
    #[error("the device answered the login with status {status}")]
    Unexpected {
        /// The HTTP status code.
        status: u16,
    },
    /// The device accepted the password but set no login cookie.
    #[error("the device set no login cookie")]
    NoCookie,
    /// The device did not answer in time.
    #[error("the device did not answer the login in time")]
    Timeout,
    /// The address does not make a valid request.
    #[error("invalid device address")]
    Address(#[source] tungstenite::http::Error),
    /// The device could not be reached, or its answer broke off.
    #[error(transparent)]
    Exchange(#[from] ExchangeError),
}

/// Logs in with `password` to `device`, as [`ConnectError::PasswordRequired`] names it.
///
/// # Errors
///
/// Returns [`LoginError::Refused`] for a wrong password, and while the device refuses logins after
/// failed attempts, and [`LoginError::NoPassword`] when the device has no password to log in with.
///
/// [`ConnectError::PasswordRequired`]: crate::session::ConnectError::PasswordRequired
pub async fn login(device: &Endpoint, password: &str) -> Result<Login, LoginError> {
    tokio::time::timeout(LOGIN_TIMEOUT, log_in(device, password))
        .await
        .map_err(|_| LoginError::Timeout)?
}

async fn log_in(device: &Endpoint, password: &str) -> Result<Login, LoginError> {
    let body = serde_json::json!({ "password": password }).to_string();
    let request = Request::post("/auth/login-local")
        .header(HOST, device.to_string())
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .map_err(LoginError::Address)?;
    let response = http::exchange(device, request, LOGIN_TIMEOUT).await?;
    match response.status() {
        StatusCode::OK => response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .find_map(login_cookie)
            .map(|cookie| Login {
                device: device.clone(),
                cookie,
            })
            .ok_or(LoginError::NoCookie),
        StatusCode::UNAUTHORIZED => Err(Refusal::WrongPassword.into()),
        StatusCode::TOO_MANY_REQUESTS => Err(Refusal::LockedOut {
            retry_after: response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok()?.trim().parse().ok())
                .map(Duration::from_secs),
        }
        .into()),
        // The device answers a well-formed login with 400 only when it has no password.
        StatusCode::BAD_REQUEST => Err(LoginError::NoPassword),
        status => Err(LoginError::Unexpected {
            status: status.as_u16(),
        }),
    }
}

/// Asks the device that refused `login` for signaling whether that has timed out.
///
/// Otherwise another login has replaced it.
/// The refused upgrade says so too, but tungstenite returns only the part of its body that came with the
/// head.
pub(crate) async fn has_timed_out(login: &Login) -> Result<bool, LoginError> {
    #[derive(Deserialize)]
    struct Refusal {
        code: String,
    }

    let request = Request::get("/device")
        .header(HOST, login.device.to_string())
        .header(COOKIE, login.cookie.clone())
        .body(Full::default())
        .map_err(LoginError::Address)?;
    let response = http::exchange(&login.device, request, LOGIN_TIMEOUT).await?;
    match response.status() {
        StatusCode::UNAUTHORIZED => {
            let refusal = serde_json::from_slice(response.body());
            Ok(refusal.is_ok_and(|Refusal { code }| code == "session_expired"))
        }
        status => Err(LoginError::Unexpected {
            status: status.as_u16(),
        }),
    }
}

/// Returns the `Cookie` header for the login cookie a `Set-Cookie` header sets, if it sets
/// that one.
fn login_cookie(set_cookie: &HeaderValue) -> Option<HeaderValue> {
    let text = set_cookie.to_str().ok()?;
    let (pair, _) = text.split_once(';').unwrap_or((text, ""));
    let (name, value) = pair.split_once('=')?;
    if name.trim() != COOKIE_NAME || value.trim().is_empty() {
        return None;
    }
    HeaderValue::from_str(&format!("{COOKIE_NAME}={}", value.trim())).ok()
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;

    /// Starts a device stand-in that answers one request with the response made of `lines`
    /// and returns its address and the request it received.
    async fn device(lines: &[&str]) -> googletest::Result<(Endpoint, JoinHandle<String>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?.into();
        let response = format!("{}\r\n\r\n", lines.join("\r\n"));
        let received = tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return String::new();
            };
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            // The login's JSON body ends the request.
            while !request.ends_with(b"}") {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            }
            if stream.write_all(response.as_bytes()).await.is_err() {
                return String::new();
            }
            String::from_utf8_lossy(&request).into_owned()
        });
        Ok((address, received))
    }

    /// The device's cookie comes back as the header signaling sends, and the password goes
    /// to the device's login route as JSON.
    #[tokio::test]
    async fn a_login_carries_the_device_cookie() -> googletest::Result<()> {
        let (address, received) = device(&[
            "HTTP/1.1 200 OK",
            "Set-Cookie: authToken=4f1c; Path=/; Max-Age=604800; HttpOnly",
            "Content-Length: 0",
        ])
        .await?;
        let login = login(&address, "secret").await?;
        assert_that!(
            login.cookie,
            eq(&HeaderValue::from_static("authToken=4f1c"))
        );
        let request = received.await?;
        assert_that!(request, starts_with("POST /auth/login-local HTTP/1.1\r\n"));
        assert_that!(request, ends_with(r#"{"password":"secret"}"#));
        Ok(())
    }

    /// Each refusal the device can answer with is told apart.
    #[tokio::test]
    async fn refusals_are_told_apart() -> googletest::Result<()> {
        let (address, _) = device(&["HTTP/1.1 401 Unauthorized", "Content-Length: 0"]).await?;
        assert_that!(
            login(&address, "wrong").await,
            err(matches_pattern!(LoginError::Refused(matches_pattern!(
                Refusal::WrongPassword
            ))))
        );

        let (address, _) = device(&[
            "HTTP/1.1 429 Too Many Requests",
            "Retry-After: 30",
            "Content-Length: 0",
        ])
        .await?;
        assert_that!(
            login(&address, "wrong").await,
            err(matches_pattern!(LoginError::Refused(matches_pattern!(
                Refusal::LockedOut {
                    retry_after: some(eq(&Duration::from_secs(30))),
                }
            ))))
        );

        let (address, _) = device(&["HTTP/1.1 400 Bad Request", "Content-Length: 0"]).await?;
        assert_that!(
            login(&address, "any").await,
            err(matches_pattern!(LoginError::NoPassword))
        );

        let (address, _) = device(&["HTTP/1.1 200 OK", "Content-Length: 0"]).await?;
        assert_that!(
            login(&address, "any").await,
            err(matches_pattern!(LoginError::NoCookie))
        );
        Ok(())
    }

    /// Only the login cookie counts, whatever else the device sets.
    #[test]
    fn other_cookies_are_ignored() {
        assert_that!(
            login_cookie(&HeaderValue::from_static("theme=dark; Path=/")),
            none()
        );
        assert_that!(
            login_cookie(&HeaderValue::from_static("authToken=; Max-Age=0")),
            none()
        );
        assert_that!(
            login_cookie(&HeaderValue::from_static("authToken=7d2e")),
            some(eq(&HeaderValue::from_static("authToken=7d2e")))
        );
    }
}
