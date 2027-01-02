//! A test that shows how far a TV puts its sound behind its picture: every two seconds a flash and a beep.

use std::ops::Range;
use std::time::Duration;

use font8x8::{BASIC_FONTS, UnicodeFonts as _};

use crate::SoundLag;
#[cfg(feature = "calibration")]
use crate::code;

/// From one flash to the next.
pub(crate) const BEAT: Duration = Duration::from_secs(2);

/// The pitch of the beep, in hertz.
pub(crate) const PITCH: f32 = 1000.0;

/// How long a beep and its flash last.
const PULSE: Duration = Duration::from_millis(80);

pub(crate) const WIDTH: u32 = 1280;
pub(crate) const HEIGHT: u32 = 720;
/// The pictures a second.
pub(crate) const RATE: u32 = 60;

/// Where it flashes, which leaves room for a code where there is one, and for the number below.
const FLASH_ROWS: Range<usize> = 80..540;
const FLASH_COLUMNS: Range<usize> = if cfg!(feature = "calibration") {
    760..1240
} else {
    120..1160
};

/// Where the number begins that the user changes, and how many pixels one of its font is.
const NUMBER_ROW: usize = 580;
const NUMBER_SCALE: usize = 8;
/// The pixels of a letter of the font, either way.
const LETTER: usize = 8;

const DARK: u8 = 40;
pub(crate) const WHITE: u8 = 235;

/// The pictures and the sound of the test, which it makes as they are due.
#[derive(Debug)]
pub struct Test {
    /// How much sooner than its flash each beep is sent, which may change meanwhile.
    pub sound_lag: SoundLag,
    /// The newest picture, as planar 4:2:0.
    picture: Vec<u8>,
    /// Its number, once there was one.
    shown: Option<u64>,
    /// The sound lag that it says.
    says: Option<SoundLag>,
}

impl Test {
    /// How many pixels wide its pictures are.
    pub const WIDTH: u32 = WIDTH;
    /// How many pixels high they are.
    pub const HEIGHT: u32 = HEIGHT;
    /// How many pictures it has a second.
    pub const RATE: u32 = RATE;

    /// Begins with beeps that are sent sooner than their flashes by `sound_lag`.
    #[must_use]
    pub fn new(sound_lag: SoundLag) -> Self {
        let pixels = WIDTH as usize * HEIGHT as usize;
        let mut picture = vec![DARK; pixels];
        // Both planes of colour, of a quarter of the size each, say gray.
        picture.resize(pixels + pixels / 2, 128);
        Self {
            sound_lag,
            picture,
            shown: None,
            says: None,
        }
    }

    /// The number of the sample that is due at `time`, of `rate` a second.
    #[must_use]
    pub fn sample_at(time: Duration, rate: u32) -> u64 {
        index_at(time, rate)
    }

    /// When the sample with this `number` is due.
    #[must_use]
    pub fn time_of_sample(number: u64, rate: u32) -> Duration {
        time_of(number, rate)
    }

    /// Returns the picture that is due at `now` and its time, unless it was handed out already.
    ///
    /// It is planar 4:2:0, with the planes back to back.
    pub fn picture(&mut self, now: Duration) -> Option<(&[u8], Duration)> {
        let number = index_at(now, RATE);
        if self.shown == Some(number) {
            return None;
        }
        #[cfg(feature = "calibration")]
        code::draw(&mut self.picture, number, self.shown, self.sound_lag);
        self.shown = Some(number);
        if self.says.replace(self.sound_lag) != Some(self.sound_lag) {
            self.draw_number();
        }
        let time = time_of(number, RATE);
        self.draw_flash(since_beat(time) < PULSE);
        Some((&self.picture, time))
    }

    /// Returns `count` samples from the one with the number `first` on, at `rate`.
    #[must_use]
    pub fn sound(&self, first: u64, count: u64, rate: u32) -> Vec<f32> {
        let sound_lag = self.sound_lag;
        let samples = first..first + count;
        let sample = |number| {
            // Ahead by the lag, and never before the first beat.
            let ahead = time_of(number, rate) + sound_lag.of_picture();
            let within = ahead.checked_sub(sound_lag.of_sound()).map(since_beat);
            let Some(within) = within.filter(|within| ahead >= BEAT && *within < PULSE) else {
                return 0.0;
            };
            let turns = within.as_secs_f32() * PITCH;
            (turns * std::f32::consts::TAU).sin() * 0.35
        };
        samples.map(sample).collect()
    }

    fn draw_flash(&mut self, is_on: bool) {
        let value = if is_on { WHITE } else { DARK };
        for row in FLASH_ROWS {
            fill(&mut self.picture, row, FLASH_COLUMNS, value);
        }
    }

    /// Writes the sound lag below the flash, so that the user sees on the TV what they change.
    fn draw_number(&mut self) {
        let size = LETTER * NUMBER_SCALE;
        for row in NUMBER_ROW..NUMBER_ROW + size {
            fill(&mut self.picture, row, FLASH_COLUMNS, DARK);
        }
        let text = format!("{} ms", self.sound_lag);
        let middle = usize::midpoint(FLASH_COLUMNS.start, FLASH_COLUMNS.end);
        let left = middle - text.len() * size / 2;
        for (at, letter) in text.chars().enumerate() {
            let rows = BASIC_FONTS.get(letter).unwrap_or_default();
            for (down, bits) in rows.into_iter().enumerate() {
                for right in (0..LETTER).filter(|right| bits >> right & 1 == 1) {
                    let column = left + at * size + right * NUMBER_SCALE;
                    let row = NUMBER_ROW + down * NUMBER_SCALE;
                    for row in row..row + NUMBER_SCALE {
                        fill(&mut self.picture, row, column..column + NUMBER_SCALE, WHITE);
                    }
                }
            }
        }
    }
}

/// Gives the `columns` of a `row` of the `picture` this `value`.
pub(crate) fn fill(picture: &mut [u8], row: usize, columns: Range<usize>, value: u8) {
    let start = row * WIDTH as usize;
    let pixels = picture.get_mut(start + columns.start..start + columns.end);
    if let Some(pixels) = pixels {
        pixels.fill(value);
    }
}

/// The number of the picture or sample that is due at `time`, of `rate` a second.
fn index_at(time: Duration, rate: u32) -> u64 {
    let index = time.as_nanos() * u128::from(rate) / 1_000_000_000;
    u64::try_from(index).unwrap_or(u64::MAX)
}

/// When the picture or sample with this `number` is due, rounded up, so that it is the one due then.
pub(crate) fn time_of(number: u64, rate: u32) -> Duration {
    let nanos = (u128::from(number) * 1_000_000_000).div_ceil(u128::from(rate));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

fn since_beat(time: Duration) -> Duration {
    let nanos = time.as_nanos() % BEAT.as_nanos();
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn test(lag: i16) -> googletest::Result<Test> {
        Ok(Test::new(SoundLag::from_millis(lag)?))
    }

    /// No picture is handed out twice, and one that the thread came too late for is left out.
    #[gtest]
    fn a_picture_is_handed_out_once() -> googletest::Result<()> {
        let mut test = test(0)?;
        let mut time = |now| test.picture(ms(now)).map(|(_, time)| time.as_millis());
        expect_that!(time(0), some(eq(0)));
        expect_that!(time(10), none());
        expect_that!(time(17), some(eq(16)));
        expect_that!(time(100), some(eq(100)));
        Ok(())
    }

    /// The TV shows the number that the user changes, and it fits also where it is longest.
    #[gtest]
    fn the_number_follows_the_user() -> googletest::Result<()> {
        let white = |test: &mut Test, now| -> googletest::Result<usize> {
            let (picture, _) = test.picture(ms(now)).or_fail()?;
            let width = WIDTH as usize;
            let rows = NUMBER_ROW * width..(NUMBER_ROW + LETTER * NUMBER_SCALE) * width;
            let pixels = picture.get(rows).or_fail()?;
            let columns = |at: &usize| FLASH_COLUMNS.contains(&(at % width));
            let pixels = pixels.iter().enumerate();
            let pixels = pixels.filter(|(at, pixel)| columns(at) && **pixel == WHITE);
            Ok(pixels.count())
        };
        let letters = |text: &str| {
            let bits = text.chars().filter_map(|letter| BASIC_FONTS.get(letter));
            let bits: u32 = bits.flatten().map(u8::count_ones).sum();
            bits as usize * NUMBER_SCALE * NUMBER_SCALE
        };
        let mut test = test(370)?;
        expect_that!(white(&mut test, 500)?, eq(letters("370 ms")));
        test.sound_lag = SoundLag::from_millis(-500)?;
        expect_that!(white(&mut test, 600)?, eq(letters("-500 ms")));
        Ok(())
    }

    /// The beep begins with its flash, and as much sooner as the TV puts it later.
    #[gtest]
    fn a_beep_is_sent_sooner_by_the_lag() -> googletest::Result<()> {
        const RATE: u32 = 48_000;
        for (lag, begins) in [(0, 2000), (370, 1630), (-40, 2040)] {
            let test = test(lag)?;
            let sound = test.sound(0, 3 * u64::from(RATE), RATE);
            let first = sound.iter().position(|sample| *sample != 0.0).or_fail()?;
            let first = time_of(u64::try_from(first)?, RATE);
            expect_that!(first.as_millis(), eq(begins), "with a lag of {lag} ms");
        }
        Ok(())
    }
}
