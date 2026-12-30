//! Video settings requested from OS Services or a JetKVM.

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

impl Resolution {
    /// Whether a picture of `size` fits without being made smaller.
    #[must_use]
    pub const fn holds(self, size: Self) -> bool {
        size.width <= self.width && size.height <= self.height
    }

    /// The size of the pictures that OS Services sends of a display of this size within `limit`.
    ///
    /// It keeps the shape, never enlarges, and has even sides, as the video codecs need.
    #[must_use]
    pub fn within(self, limit: Self) -> Self {
        // Sides have five digits at most, so only nonsense from a computer reaches the bounds.
        let scaled = |side: u32, limit: u32, by: u32| side.saturating_mul(limit) / by.max(1);
        let by_width = scaled(self.height, limit.width, self.width);
        let (width, height) = if limit.holds(self) {
            (self.width, self.height)
        } else if by_width <= limit.height {
            (limit.width, by_width)
        } else {
            (scaled(self.width, limit.height, self.height), limit.height)
        };
        Self {
            width: (width & !1).max(2),
            height: (height & !1).max(2),
        }
    }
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

/// The largest picture that OS Services sends to a viewer that sets no limit.
pub const DEFAULT_RESOLUTION: Resolution = Resolution {
    width: 3840,
    height: 2160,
};

/// Optional resolution, frame rate and bitrate limits for a direct connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct DirectVideo {
    /// Largest picture size; `None` uses [`DEFAULT_RESOLUTION`].
    pub resolution: Option<Resolution>,
    /// Highest frame rate in pictures a second; `None` uses 60.
    #[serde(default, deserialize_with = "direct_frame_rate")]
    pub frame_rate: Option<u32>,
    /// Highest bitrate in Mbit/s; `None` uses 50.
    pub bitrate: Option<Bitrate>,
}

/// Optional frame rate and bitrate, with zero meaning automatic on a JetKVM.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Rates {
    /// Frame rate in pictures a second.
    #[serde(default, deserialize_with = "jetkvm_frame_rate")]
    pub frame_rate: Option<u32>,
    /// Bitrate in kbit/s.
    #[serde(default, deserialize_with = "jetkvm_bitrate")]
    pub bitrate: Option<Bitrate>,
}

impl Rates {
    /// Fills omitted rates from `base`.
    #[must_use]
    pub fn or(self, base: Self) -> Self {
        Self {
            frame_rate: self.frame_rate.or(base.frame_rate),
            bitrate: self.bitrate.or(base.bitrate),
        }
    }
}

/// A bitrate measured in kbit/s and written in settings in Mbit/s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct Bitrate(u32);

impl Bitrate {
    /// Makes a bitrate from a number of kilobits per second.
    pub const fn from_kbps(kbps: u32) -> Self {
        Self(kbps)
    }

    /// The number of kilobits per second.
    #[must_use]
    pub const fn kbps(self) -> u32 {
        self.0
    }

    /// The number of megabits per second, as it appears in settings.
    #[must_use]
    pub fn mbps(self) -> f64 {
        f64::from(self.0) / 1_000.0
    }
}

impl<'de> Deserialize<'de> for Bitrate {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        parse_bitrate(f64::deserialize(d)?)
    }
}

fn parse_bitrate<E: serde::de::Error>(value: f64) -> Result<Bitrate, E> {
    if !(0.001..=1_000.0).contains(&value) {
        return Err(E::custom("expected 0.001..=1000 Mbit/s"));
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the rounded kilobits are within 1..=1_000_000"
    )]
    let kbps = (value * 1_000.0).round() as u32;
    Ok(Bitrate(kbps))
}

fn jetkvm_bitrate<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Bitrate>, D::Error> {
    let value = f64::deserialize(d)?;
    if value == 0.0 {
        Ok(Some(Bitrate::from_kbps(0)))
    } else {
        parse_bitrate(value).map(Some)
    }
}

fn direct_frame_rate<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    frame_rate::<1, D>(d)
}

fn jetkvm_frame_rate<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    frame_rate::<0, D>(d)
}

fn frame_rate<'de, const MIN: u32, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    match Option::<u32>::deserialize(d)? {
        Some(n) if !(MIN..=1_000).contains(&n) => {
            Err(D::Error::custom(format_args!("expected {MIN}..=1000")))
        }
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
    if let Some(bitrate) = video.bitrate {
        params.insert("kbps".into(), bitrate.kbps().into());
    }
    match session.call("guestVideoSet", Value::Object(params)).await {
        Ok(_) => Ok(true),
        Err(CallError::Rpc(err)) if err.code == METHOD_NOT_FOUND => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use googletest::prelude::*;

    use super::{DEFAULT_RESOLUTION, Resolution};

    #[gtest]
    fn a_picture_keeps_the_shape_of_the_display_and_is_never_larger() {
        let size = |width, height| Resolution { width, height };
        for (display, limit, picture) in [
            (size(1920, 1080), DEFAULT_RESOLUTION, size(1920, 1080)),
            (size(3840, 2160), size(1920, 1080), size(1920, 1080)),
            (size(2560, 1600), size(2560, 1440), size(2304, 1440)),
            (size(5120, 1440), DEFAULT_RESOLUTION, size(3840, 1080)),
            (size(1080, 1920), size(1920, 1080), size(606, 1080)),
            (size(1367, 769), DEFAULT_RESOLUTION, size(1366, 768)),
        ] {
            expect_that!(display.within(limit), eq(picture));
        }
    }
}
