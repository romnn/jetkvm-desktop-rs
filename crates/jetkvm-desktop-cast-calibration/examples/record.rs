//! Writes what a TV shows of the test, for a video to try the measuring with: 15 seconds of raw pictures to
//! `<name>.yuv`, and the sound, later by some milliseconds, to `<name>.f32`.
//!
//! Usage: `cargo run --release --features calibration --example record -- <name> <milliseconds>`

use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::time::Duration;

use jetkvm_desktop_cast_calibration::{SoundLag, Test};

const SECONDS: u32 = 15;
const RATE: u32 = 48_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [name, lag] = arguments.as_slice() else {
        return Err("usage: record <name> <milliseconds>".into());
    };
    let mut test = Test::new(SoundLag::default());
    let mut pictures = BufWriter::new(File::create(format!("{name}.yuv"))?);
    for number in 0..SECONDS * Test::RATE {
        let now = Duration::from_secs(1) * number / Test::RATE + Duration::from_micros(1);
        if let Some((picture, _)) = test.picture(now) {
            pictures.write_all(picture)?;
        }
    }
    let silence = Test::sample_at(Duration::from_millis(lag.parse()?), RATE);
    let all = u64::from(SECONDS * RATE);
    let mut sound = vec![0.0; usize::try_from(silence)?];
    sound.extend(test.sound(0, all - silence, RATE));
    let mut file = BufWriter::new(File::create(format!("{name}.f32"))?);
    for sample in sound {
        file.write_all(&sample.to_le_bytes())?;
    }
    Ok(())
}
