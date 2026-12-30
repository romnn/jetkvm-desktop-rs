//! Direct video limits requested from OS Services.

use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::rpc::METHOD_NOT_FOUND;
use crate::session::{CallError, Session};

/// Largest resolution requested for a direct connection, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolution {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl fmt::Display for Resolution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

impl<'de> Deserialize<'de> for Resolution {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let side = |s: &str| {
            s.parse()
                .ok()
                .filter(|v| !s.starts_with('+') && (2..=16_384).contains(v))
        };
        String::deserialize(d)?
            .split_once('x')
            .and_then(|(w, h)| side(w).zip(side(h)))
            .map(|(width, height)| Self { width, height })
            .ok_or_else(|| D::Error::custom(r#"expected WIDTHxHEIGHT, such as "3840x2160""#))
    }
}

/// Optional resolution, frame rate and bitrate limits for a direct connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct DirectVideo {
    /// Largest picture size; `None` uses 3840x2160.
    pub resolution: Option<Resolution>,
    /// Highest frame rate in pictures a second; `None` uses 60.
    #[serde(default, deserialize_with = "rate")]
    pub frame_rate: Option<u32>,
    /// Highest bitrate in Mbit/s; `None` uses 50.
    #[serde(default, deserialize_with = "rate")]
    pub bitrate: Option<u32>,
}

fn rate<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    match Option::<u32>::deserialize(d)? {
        Some(n) if !(1..=1_000).contains(&n) => Err(D::Error::custom("expected 1..=1000")),
        value => Ok(value),
    }
}

/// Sends direct video limits to OS Services, returning `false` if the service does not know the call.
///
/// # Errors
///
/// Fails if the call times out, the computer refuses it for another reason, or the session ends.
pub async fn set(session: &Session, video: DirectVideo) -> Result<bool, CallError> {
    let mut params = Map::new();
    if let Some(Resolution { width, height }) = video.resolution {
        params.insert("width".into(), width.into());
        params.insert("height".into(), height.into());
    }
    if let Some(fps) = video.frame_rate {
        params.insert("fps".into(), fps.into());
    }
    if let Some(mbps) = video.bitrate {
        params.insert("kbps".into(), (mbps * 1_000).into());
    }
    match session.call("guestVideoSet", Value::Object(params)).await {
        Ok(_) => Ok(true),
        Err(CallError::Rpc(err)) if err.code == METHOD_NOT_FOUND => Ok(false),
        Err(err) => Err(err),
    }
}
