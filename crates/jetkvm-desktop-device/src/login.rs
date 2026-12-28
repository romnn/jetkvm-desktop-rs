//! The login of a device with a password.

use color_eyre::eyre;
use http_body_util::{BodyExt as _, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::SET_COOKIE;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::net::TcpStream;

/// The password of a device, and the one login that is valid.
#[derive(Debug)]
pub(crate) struct Lock {
    password: Option<String>,
    login: Mutex<Login>,
}

#[derive(Debug, Default)]
struct Login {
    /// How many logins there were, which tells their cookies apart.
    count: u32,
    cookie: Option<String>,
    /// The cookie of the last one, if that has timed out.
    timed_out: Option<String>,
}

impl Lock {
    pub(crate) fn new(password: Option<String>) -> Self {
        Self {
            password,
            login: Mutex::default(),
        }
    }

    /// Whether a request with this `Cookie` header gets in.
    pub(crate) fn admits(&self, cookie: Option<&[u8]>) -> bool {
        self.password.is_none()
            || cookie.is_some_and(|cookie| {
                let login = self.login.lock();
                login.cookie.as_ref().map(String::as_bytes) == Some(cookie)
            })
    }

    /// Ends the login for the time that passed.
    pub(crate) fn expire(&self) {
        let mut login = self.login.lock();
        login.timed_out = login.cookie.take();
    }

    /// Returns what a request with this `Cookie` header that does not get in is told.
    pub(crate) fn refusal(&self, cookie: Option<&[u8]>) -> Value {
        let login = self.login.lock();
        if cookie.is_some() && login.timed_out.as_ref().map(String::as_bytes) == cookie {
            json!({"error": "Session expired", "code": "session_expired"})
        } else {
            json!({"error": "Unauthorized"})
        }
    }

    /// Answers a login, which replaces the one before it.
    fn log_in(&self, body: &[u8]) -> hyper::http::Result<Response<Full<Bytes>>> {
        let given: Option<Value> = serde_json::from_slice(body).ok();
        let given = given.as_ref().and_then(|body| body.get("password"));
        let status = match &self.password {
            None => StatusCode::BAD_REQUEST,
            Some(password) if given.and_then(Value::as_str) != Some(password) => {
                StatusCode::UNAUTHORIZED
            }
            Some(_) => {
                let mut login = self.login.lock();
                login.count += 1;
                let cookie = format!("authToken=login-{}", login.count);
                let answer = Response::builder()
                    .header(SET_COOKIE, format!("{cookie}; Path=/; HttpOnly"))
                    .body(Full::default());
                login.cookie = Some(cookie);
                return answer;
            }
        };
        Response::builder().status(status).body(Full::default())
    }
}

/// Answers what a connection asks for before a session: a login, or what this is.
pub(crate) async fn serve(
    stream: TcpStream,
    lock: &Lock,
    source: Option<&str>,
) -> eyre::Result<()> {
    let status = json!({"isSetup": true, "source": source}).to_string();
    let answer = service_fn(async |request: Request<Incoming>| {
        let (head, body) = request.into_parts();
        let body = body.collect().await?.to_bytes();
        let answer = match head.uri.path() {
            "/auth/login-local" => lock.log_in(&body),
            "/device/status" => Response::builder().body(status.clone().into()),
            _ => Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Full::default()),
        };
        Ok::<_, eyre::Report>(answer?)
    });
    hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), answer)
        .await?;
    Ok(())
}
