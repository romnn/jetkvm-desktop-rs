//! The login of a device with a password.

use color_eyre::eyre;
use http_body_util::{BodyExt as _, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{COOKIE, HeaderValue, SET_COOKIE};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::net::TcpStream;

use crate::computer::Gate;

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

    /// Answers a request that needs a login, which has this `Cookie` header, or says why it gets none.
    fn answer(&self, cookie: Option<&[u8]>) -> hyper::http::Result<Response<Full<Bytes>>> {
        let (status, body) = if self.admits(cookie) {
            (StatusCode::OK, json!({}))
        } else if cookie.is_some_and(|cookie| self.has_timed_out(cookie)) {
            let expired = json!({"error": "Session expired", "code": "session_expired"});
            (StatusCode::UNAUTHORIZED, expired)
        } else {
            (StatusCode::UNAUTHORIZED, json!({"error": "Unauthorized"}))
        };
        Response::builder()
            .status(status)
            .body(body.to_string().into())
    }

    fn has_timed_out(&self, cookie: &[u8]) -> bool {
        let login = self.login.lock();
        login.timed_out.as_ref().map(String::as_bytes) == Some(cookie)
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
    computer: Option<&Gate>,
) -> eyre::Result<()> {
    let status = match computer {
        None => json!({"isSetup": true}),
        Some(Gate { key, name, .. }) => json!({
            "isSetup": true,
            "source": "guest",
            "key": key.public().to_string(),
            "name": name.as_str(),
        }),
    };
    let status = status.to_string();
    let answer = service_fn(async |request: Request<Incoming>| {
        let (head, body) = request.into_parts();
        let body = body.collect().await?.to_bytes();
        let answer = match head.uri.path() {
            "/auth/login-local" => lock.log_in(&body),
            "/device" => lock.answer(head.headers.get(COOKIE).map(HeaderValue::as_bytes)),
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
