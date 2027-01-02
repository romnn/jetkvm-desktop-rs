//! Measures how far a TV puts its sound behind its picture.
//!
//! The TV plays a [`Test`], which flashes and beeps at the same time, and the user moves the beep until both
//! come together.
//! With the feature `calibration`, the test also shows its time as QR codes, for a video of the TV.

use std::fmt;
use std::time::Duration;

#[cfg(feature = "calibration")]
mod code;
#[cfg(feature = "calibration")]
pub mod measure;
#[cfg(feature = "calibration")]
mod media;
mod test;

pub use test::Test;

/// How long after its picture a TV puts out the sound that belongs to it, or before it where that is
/// negative.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SoundLag {
    millis: i16,
}

/// A [`SoundLag`] that is longer than one can be made up for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "expected a number of milliseconds from -{most} to {most}",
    most = SoundLag::MOST
)]
pub struct SoundLagError;

impl SoundLag {
    /// The most milliseconds, either way.
    ///
    /// tvpipe takes what is more than a second ahead of its clock for a jump, and that runs late by as
    /// long as the TV took to begin.
    pub const MOST: i16 = 500;

    /// Takes a number of milliseconds.
    ///
    /// # Errors
    ///
    /// Fails for more than [`MOST`](Self::MOST), either way.
    pub fn from_millis(millis: i16) -> Result<Self, SoundLagError> {
        if (-Self::MOST..=Self::MOST).contains(&millis) {
            Ok(Self { millis })
        } else {
            Err(SoundLagError)
        }
    }

    /// Returns the number of milliseconds.
    #[must_use]
    pub fn millis(self) -> i16 {
        self.millis
    }

    /// Returns one that is longer by `millis`, or the longest there is.
    #[must_use]
    pub fn moved(self, millis: i16) -> Self {
        let millis = self.millis.saturating_add(millis);
        Self {
            millis: millis.clamp(-Self::MOST, Self::MOST),
        }
    }

    /// How much later the picture has to come, to meet the sound.
    #[must_use]
    pub fn of_picture(self) -> Duration {
        Duration::from_millis(u64::try_from(self.millis).unwrap_or(0))
    }

    /// How much later the sound has to come, to meet the picture.
    #[must_use]
    pub fn of_sound(self) -> Duration {
        Self {
            millis: -self.millis,
        }
        .of_picture()
    }
}

impl fmt::Display for SoundLag {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.millis.fmt(formatter)
    }
}
