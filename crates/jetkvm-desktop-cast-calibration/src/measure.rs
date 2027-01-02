//! Reads a video of a TV that plays the [`Test`](crate::Test).

use std::collections::BTreeSet;
use std::num::NonZero;
use std::path::Path;
use std::thread;
use std::time::Duration;

use crate::SoundLag;
use crate::code::{CODE_STANDS, Code};
use crate::media::{self, Gray, Sound};
use crate::test::{BEAT, PITCH};

/// The most pixels of a picture either way, which are enough for a code on a TV that fills a third of it.
const SIDE: i32 = 960;

/// How many beeps have to be heard with their codes seen.
const MIN_BEATS: usize = 5;

/// How far apart the beeps may put the sound, in microseconds, before the video says nothing.
const MAX_SPREAD: i64 = 60_000;

/// How far from its expected place a beep is looked for, in microseconds.
///
/// That is further than can be made up for, so that a TV that is off by more is told from one that is not.
const REACH: i64 = (SoundLag::MOST as i64 + 300) * 1000;

/// How long it has to be quiet before a beep, in steps of a millisecond, or it may have begun before.
const QUIET: usize = 40;

/// How many times a second of sound the stretch fits that is looked at for the beep, which is ten turns of it.
const WINDOWS: u32 = 100;

/// How much louder than what else is there the beep has to be.
const LOUDER: f64 = 12.0;

/// What a video says of its TV.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measured {
    /// How many milliseconds the sound comes after the picture, or before it where that is negative.
    pub sound_lag: i64,
    /// How many milliseconds lie between the beep that came soonest after its flash and the one that came latest.
    pub spread: i64,
    /// How many beeps that is from.
    pub beeps: usize,
}

/// Why a video says nothing of its TV.
#[derive(Debug, thiserror::Error)]
pub enum MeasureError {
    /// FFmpeg cannot read the file.
    #[error("it cannot be read: {0}")]
    Unreadable(String),
    /// Nothing here decodes its pictures or its sound.
    #[error("nothing here decodes its format, {0}")]
    Format(String),
    /// It has no pictures.
    #[error("it has no pictures")]
    NoPicture,
    /// It has no sound.
    #[error("it has no sound")]
    NoSound,
    /// There are not enough codes and beeps that belong together.
    #[error(
        "only {found} beeps of the test can be heard with its code in the picture, and it takes {MIN_BEATS}: \
         film the whole TV for 20 seconds, close enough to hear it well"
    )]
    TooShort {
        /// How many there are.
        found: usize,
    },
    /// The sound is further off than can be made up for.
    #[error(
        "the sound is {sound_lag} ms behind the picture, and the viewer can make up for {} at most",
        SoundLag::MOST
    )]
    TooFar {
        /// How many milliseconds it is behind, or before if that is negative.
        sound_lag: i64,
    },
    /// The beeps do not come equally long after their flashes.
    #[error("the beeps come unevenly, up to {spread} ms apart: film it once more, in a quiet room")]
    Uneven {
        /// How many milliseconds lie between the soonest and the latest.
        spread: i64,
    },
}

/// A picture of the video with a code.
#[derive(Debug, Clone, Copy)]
struct Seen {
    /// When it is in the video, in microseconds.
    at: i64,
    code: Code,
}

/// Measures how far the TV in the video at `path` puts its sound behind its picture.
///
/// # Errors
///
/// Fails when FFmpeg cannot read the video, and when that does not show and sound enough of the test to be sure.
pub fn measure(path: &Path) -> Result<Measured, MeasureError> {
    let workers = thread::available_parallelism().map_or(1, NonZero::get);
    // Few at a time, as each is most of a megabyte.
    let (pictures, decoded) = crossbeam_channel::bounded::<Gray>(workers);
    let (sound, seen) = thread::scope(|scope| {
        // To find a code takes longer than to decode a picture.
        let readers: Vec<_> = (0..workers)
            .map(|_| {
                let decoded = decoded.clone();
                scope.spawn(move || {
                    let seen = decoded.iter().filter_map(|picture| {
                        let code = code(&picture)?;
                        Some(Seen {
                            at: picture.at,
                            code,
                        })
                    });
                    seen.collect::<Vec<_>>()
                })
            })
            .collect();
        drop(decoded);
        let sound = media::read(path, SIDE, |picture| {
            if pictures.send(picture).is_err() {
                tracing::error!("nobody reads the pictures of the video");
            }
        });
        drop(pictures);
        let seen = readers.into_iter().flat_map(|reader| {
            let seen = reader.join();
            seen.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
        (sound, seen.collect::<Vec<_>>())
    });
    compare(&seen, &sound?)
}

/// Compares when the codes were `seen` with when the beeps are in the `sound`.
fn compare(seen: &[Seen], sound: &Sound) -> Result<Measured, MeasureError> {
    let beat = micros(BEAT);
    let near = |seen: &Seen| (micros(seen.code.time) + beat / 2) / beat;
    let beats: BTreeSet<_> = seen.iter().map(near).collect();
    let mut lags: Vec<_> = beats
        .into_iter()
        .filter_map(|number| lag_at(number * beat, seen, sound))
        .collect();
    lags.sort_unstable();
    let found = lags.len();
    let (Some(first), Some(last), Some(middle)) = (lags.first(), lags.last(), lags.get(found / 2))
    else {
        return Err(MeasureError::TooShort { found });
    };
    if found < MIN_BEATS {
        return Err(MeasureError::TooShort { found });
    }
    let spread = millis(last - first);
    if last - first > MAX_SPREAD {
        return Err(MeasureError::Uneven { spread });
    }
    let sound_lag = millis(*middle);
    if sound_lag.abs() > i64::from(SoundLag::MOST) {
        return Err(MeasureError::TooFar { sound_lag });
    }
    Ok(Measured {
        sound_lag,
        spread,
        beeps: found,
    })
}

/// Returns how long after the `flash`, which is at this time of the test, its beep comes, if the video has both.
fn lag_at(flash: i64, seen: &[Seen], sound: &Sound) -> Option<i64> {
    let near: Vec<_> = seen
        .iter()
        .filter(|seen| (micros(seen.code.time) - flash).abs() <= micros(BEAT) / 2)
        .collect();
    let sound_lag = near.first()?.code.sound_lag;
    if near.iter().any(|seen| seen.code.sound_lag != sound_lag) {
        // The user moved the beep meanwhile, so it is unclear which of the two it is.
        return None;
    }
    let offset = offset(&near)?;
    let sent = flash + offset - micros(sound_lag.of_picture()) + micros(sound_lag.of_sound());
    let lag = beep(sound, sent)? - sent;
    tracing::debug!(flash, offset, lag, "a beep of the video");
    Some(lag)
}

/// Returns how much later than the time of the test the video shows it, by what was `seen` of it.
///
/// A picture with a code is from after that code came, and from before the next one did.
/// So each says between which two values this is, and together they leave little room.
/// An average would be wrong where a phone reads a code better at its end than at its beginning.
fn offset(seen: &[&Seen]) -> Option<i64> {
    let later = |seen: &&Seen| seen.at - micros(seen.code.time);
    let stands = micros(CODE_STANDS);
    let most = seen.iter().map(later).min()?;
    let least = seen.iter().map(later).max()? - stands;
    // The exposure of a picture lets the two cross by a little.
    ((most - least).abs() < stands / 2).then_some(i64::midpoint(most, least))
}

/// Returns when the beep begins that is to be at `expected`.
fn beep(sound: &Sound, expected: i64) -> Option<i64> {
    const STEP: usize = 1000;
    let loud: Vec<_> = (expected - REACH..expected + REACH)
        .step_by(STEP)
        .filter_map(|at| Some((at, loudness(sound, at)?)))
        .collect();
    let mut sorted: Vec<_> = loud.iter().map(|(_, loudness)| *loudness).collect();
    sorted.sort_by(f64::total_cmp);
    let (usual, most) = (sorted.get(sorted.len() / 2)?, sorted.last()?);
    if *most < usual * LOUDER {
        return None;
    }
    // The echo of the room makes the beep louder for a while, so it begins well before it is half as loud as it
    // gets.
    // By the time that it is a quarter as loud, about four tenths of what is looked at are within it.
    let first = loud
        .iter()
        .position(|(_, loudness)| *loudness > most / 4.0)?;
    let (begins, _) = loud.get(first).filter(|_| first >= QUIET)?;
    Some(begins + 1_000_000 / i64::from(WINDOWS) * 6 / 10)
}

/// Returns how loud the pitch of the beep is from `at` on, by the algorithm of Goertzel.
fn loudness(sound: &Sound, at: i64) -> Option<f64> {
    let first = usize::try_from(at * i64::from(sound.rate) / 1_000_000).ok()?;
    let length = usize::try_from(sound.rate / WINDOWS).ok()?;
    let window = sound.samples.get(first..first + length)?;
    let turn = std::f64::consts::TAU * f64::from(PITCH) / f64::from(sound.rate);
    let factor = 2.0 * turn.cos();
    let (one, two) = window.iter().fold((0.0, 0.0), |(one, two), sample| {
        (f64::from(*sample) + factor * one - two, one)
    });
    Some((one * one + two * two - factor * one * two).max(0.0).sqrt())
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

/// Rounds microseconds to milliseconds.
fn millis(micros: i64) -> i64 {
    (micros + 500).div_euclid(1000)
}

/// Returns the code of the test in a `picture`.
fn code(picture: &Gray) -> Option<Code> {
    let Gray {
        width,
        height,
        pixels,
        ..
    } = picture;
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(*width, *height, |x, y| {
        pixels.get(y * width + x).copied().unwrap_or(0)
    });
    let grids = image.detect_grids();
    let mut texts = grids
        .iter()
        .filter_map(|grid| grid.decode().ok().map(|(_, text)| text));
    texts.find_map(|text| text.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Test;
    use googletest::prelude::*;

    const RATE: u32 = 48_000;

    /// A video with a picture every `every` microseconds from the fifth second of the test on, of a TV that shows
    /// each picture 120 ms late and plays the sound `lag` milliseconds after that, while the beep is moved by
    /// `moved`.
    ///
    /// The phone can read no code until it has stood for `unread` milliseconds.
    fn video(
        every: usize,
        lag: i64,
        moved: i16,
        unread: i64,
    ) -> googletest::Result<(Vec<Seen>, Sound)> {
        const BEGAN: i64 = 5_000_000;
        const LENGTH: i64 = 20_000_000;
        const LATE: i64 = 120_000;
        let sound_lag = SoundLag::from_millis(moved)?;
        let stands = micros(CODE_STANDS);
        let seen = (0..LENGTH).step_by(every).filter_map(|at| {
            let shown = at + BEGAN - LATE;
            let time = Duration::from_micros(u64::try_from(shown - shown % stands).ok()?);
            let code = Code { time, sound_lag };
            (shown % stands >= unread * 1000).then_some(Seen { at, code })
        });
        let time = |micros: i64| -> googletest::Result<Duration> {
            Ok(Duration::from_micros(u64::try_from(micros)?))
        };
        let first = Test::sample_at(time(BEGAN - LATE - lag * 1000)?, RATE);
        let samples = Test::new(sound_lag).sound(first, Test::sample_at(time(LENGTH)?, RATE), RATE);
        let sound = Sound {
            rate: RATE,
            samples,
        };
        Ok((seen.collect(), sound))
    }

    /// The number is right for any rate of the video, whichever way the sound is off, also with the beep moved
    /// already, and where the phone reads only the end of each code.
    #[gtest]
    fn a_video_says_how_far_the_sound_is_behind() -> googletest::Result<()> {
        for (every, lag, moved, unread) in [
            (33_333, 365, 0, 0),
            (33_367, 365, 370, 0),
            (16_667, -80, 0, 0),
            (41_667, 0, -40, 0),
            (33_333, 365, 0, 35),
        ] {
            let (seen, sound) = video(every, lag, moved, unread)?;
            let measured = compare(&seen, &sound).or_fail()?;
            // It is somewhere in the time that no picture can be read, of which it takes the middle, and between
            // two pictures of the video.
            expect_that!(
                (measured.sound_lag - lag).abs(),
                le(unread / 2 + 9),
                "{lag} ms, moved by {moved}, {unread} ms unread, every {every} us: {measured:?}"
            );
            expect_that!(measured.beeps, ge(8));
        }
        Ok(())
    }

    /// A sound that is further off than can be made up for is no number that could be used, however even it is.
    #[gtest]
    fn a_sound_too_far_off_is_no_number() -> googletest::Result<()> {
        for lag in [620, -620] {
            let (seen, sound) = video(33_333, lag, 0, 0)?;
            expect_that!(
                compare(&seen, &sound),
                err(pat!(MeasureError::TooFar { .. })),
                "{lag} ms"
            );
        }
        let (seen, sound) = video(33_333, 900, 0, 0)?;
        expect_that!(
            compare(&seen, &sound),
            err(pat!(MeasureError::TooShort { .. }))
        );
        Ok(())
    }

    /// A video without the beeps, or without the codes, says nothing rather than something wrong.
    #[gtest]
    fn half_a_video_says_nothing() -> googletest::Result<()> {
        let (seen, sound) = video(33_333, 365, 0, 0)?;
        let silence = Sound {
            rate: RATE,
            samples: vec![0.0; sound.samples.len()],
        };
        expect_that!(
            compare(&seen, &silence),
            err(pat!(MeasureError::TooShort { .. }))
        );
        expect_that!(
            compare(&[], &sound),
            err(pat!(MeasureError::TooShort { .. }))
        );
        Ok(())
    }
}
