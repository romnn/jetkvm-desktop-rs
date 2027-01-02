//! The QR codes of the test, which say its time, for a video of the TV.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use qrcode::{Color, EcLevel, QrCode, Version};

use crate::SoundLag;
use crate::test::{HEIGHT, RATE, WHITE, fill, time_of};

/// How many pictures show the same code.
///
/// A phone in a dark room exposes each picture for up to a thirtieth of a second, and could read no code that
/// stands much shorter.
const PER_CODE: u64 = 7;

/// How long a [`Code`] stands.
pub(crate) const CODE_STANDS: Duration = Duration::from_micros(PER_CODE * 1_000_000 / RATE as u64);

/// The modules of the smallest QR code, and the white around it that a reader needs.
const MODULES: usize = 21;
const QUIET: usize = 4;
/// The pixels of a module, with which the code fills the height.
const SCALE: usize = 24;

const BLACK: u8 = 16;

/// What a QR code of the test says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Code {
    /// When it appears, from the beginning of the test.
    pub(crate) time: Duration,
    /// How much sooner than its flash each beep is sent.
    pub(crate) sound_lag: SoundLag,
}

/// In front of what a [`Code`] says, as another QR code may be in the same room.
const MARK: &str = "JKTV";

impl fmt::Display for Code {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { time, sound_lag } = self;
        write!(formatter, "{MARK} {} {sound_lag}", time.as_millis())
    }
}

/// The text is not a [`Code`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a code of the test")]
pub(crate) struct NotACode;

impl FromStr for Code {
    type Err = NotACode;

    fn from_str(text: &str) -> Result<Self, NotACode> {
        let mut parts = text.split(' ');
        let (Some(MARK), Some(time), Some(sound_lag), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(NotACode);
        };
        let sound_lag = sound_lag.parse().map_err(|_| NotACode)?;
        let time: u32 = time.parse().map_err(|_| NotACode)?;
        Ok(Self {
            time: Duration::from_millis(time.into()),
            sound_lag: SoundLag::from_millis(sound_lag).map_err(|_| NotACode)?,
        })
    }
}

/// Draws the code of the picture with this `number`, unless it is there since the one that was `shown` last.
pub(crate) fn draw(picture: &mut [u8], number: u64, shown: Option<u64>, sound_lag: SoundLag) {
    let first = number - number % PER_CODE;
    if shown.is_some_and(|shown| shown >= first) {
        return;
    }
    let time = time_of(first, RATE);
    let text = Code { time, sound_lag }.to_string();
    let drawn = QrCode::with_version(text, Version::Normal(1), EcLevel::M);
    let drawn = drawn.inspect_err(|err| tracing::error!(%err, "the test has no code"));
    let Ok(drawn) = drawn else {
        return;
    };
    let all = MODULES + 2 * QUIET;
    let top = (HEIGHT as usize - all * SCALE) / 2;
    for row in top..top + all * SCALE {
        fill(picture, row, top..top + all * SCALE, WHITE);
    }
    for (index, color) in drawn.to_colors().into_iter().enumerate() {
        if color == Color::Dark {
            let (row, column) = (index / MODULES + QUIET, index % MODULES + QUIET);
            let (row, column) = (top + row * SCALE, top + column * SCALE);
            for row in row..row + SCALE {
                fill(picture, row, column..column + SCALE, BLACK);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Test;
    use googletest::prelude::*;

    /// Reads the code in `picture` as a video of the TV is read.
    fn read(picture: &[u8]) -> Option<Code> {
        let (width, height) = (Test::WIDTH as usize, Test::HEIGHT as usize);
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| {
            picture.get(y * width + x).copied().unwrap_or(0)
        });
        let grids = image.detect_grids();
        let mut texts = grids
            .iter()
            .filter_map(|grid| grid.decode().ok().map(|(_, text)| text));
        texts.find_map(|text| text.parse().ok())
    }

    /// Each code says when it appeared and how the beep is moved, also hours into the test, and stands for
    /// several pictures.
    #[gtest]
    fn a_code_says_when_it_appeared() -> googletest::Result<()> {
        let mut test = Test::new(SoundLag::from_millis(-370)?);
        for (now, time) in [(0, 0), (100, 0), (117, 116), (36_000_000, 35_999_950)] {
            let (picture, _) = test.picture(Duration::from_millis(now)).or_fail()?;
            let code = read(picture).or_fail()?;
            expect_that!(code.time.as_millis(), eq(time), "at {now} ms");
            expect_that!(code.sound_lag, eq(SoundLag::from_millis(-370)?));
        }
        Ok(())
    }

    /// The code of something else in the room is none of the test.
    #[gtest]
    fn another_code_is_none() {
        for text in ["https://example.com", "JKTV 5", "JKTV 5 900", "JKTV 5 0 0"] {
            expect_that!(text.parse::<Code>(), err(eq(NotACode)), "{text}");
        }
    }
}
