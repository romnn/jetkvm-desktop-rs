//! Plays a video file in a loop, with a tone, on a TV, to try the crate without a JetKVM.
//!
//! ```text
//! cargo run --release --example clip -p jetkvm-desktop-cast -- <clip> <folder> [name of a TV]
//! ```
//!
//! The folder keeps the pairings.
//! TVs with Moonlight can play it, and with the name of one that needs no app it plays there.
//! It lists those it finds, and asks for the PIN when a TV shows one.
//! The `device` example of `jetkvm-desktop-client` has the command that makes a clip, which may be
//! H.264 here.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_cast::{Cast, Codec, Event, Options, Picture, Sound};

/// The start code and header of an access unit delimiter in each codec.
const H264_DELIMITER: &[u8] = &[0, 0, 0, 1, 9];
const H265_DELIMITER: &[u8] = &[0, 0, 0, 1, 0x46, 1];

const FRAME: Duration = Duration::from_nanos(16_666_667);

/// The tone, at the rate of the JetKVM's sound.
const HERTZ: f32 = 440.0;
const RATE: u16 = 16_000;
/// A sixtieth of a second, almost, which is close enough for a tone.
const SAMPLES: usize = 267;

fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let mut arguments = std::env::args().skip(1);
    let clip = std::fs::read(arguments.next().ok_or_eyre("name a video file")?)?;
    let folder = PathBuf::from(arguments.next().ok_or_eyre("name a folder")?);
    let tv = arguments.next();

    let (codec, pictures) = pictures(&clip)?;

    let restart = Arc::new(AtomicBool::new(false));
    let (events, received) = std::sync::mpsc::channel();
    let options = Options {
        name: "JetKVM clip".into(),
        identity: folder.join("moonlight.pem"),
        pairings: folder.join("pairings"),
    };
    let decode = |samples: Vec<f32>, _, rate: Option<u32>| Sound {
        rate: rate.unwrap_or(RATE.into()),
        samples: match rate {
            Some(rate) => at_rate(&samples, rate),
            None => samples,
        },
    };
    let (cast, feed) = Cast::start(options, decode, {
        let restart = Arc::clone(&restart);
        move |event| match event {
            Event::KeyframeWanted => restart.store(true, Ordering::Relaxed),
            event => {
                if events.send(event).is_err() {
                    tracing::debug!("the example is ending");
                }
            }
        }
    })?;
    cast.switch(true);
    let (mut wanted, mut asked) = (tv, None);
    let (lines, typed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let entered = std::io::stdin().lines().map_while(Result::ok);
        entered
            .map(|line| lines.send(line))
            .all(|sent| sent.is_ok())
    });
    let mut next = Instant::now();
    let mut tone = (0..RATE)
        .map(|sample| f32::from(sample) / f32::from(RATE) * HERTZ * std::f32::consts::TAU)
        .map(|phase| phase.sin() * 0.3)
        .cycle();
    loop {
        for (index, data) in pictures.iter().enumerate() {
            for event in received.try_iter() {
                println!("{event:?}");
                match event {
                    Event::On(status) => {
                        if status.pairing.is_some() && status.pairing != asked {
                            println!("Type the PIN the TV shows, and press Enter:");
                        }
                        asked = status.pairing;
                        if let Some(name) = &wanted
                            && let Some(tv) = status.found.into_iter().find(|tv| tv.name == *name)
                        {
                            wanted = None;
                            cast.play(tv);
                        }
                    }
                    Event::Failed(err) => return Err(err.into()),
                    _ => {}
                }
            }
            for pin in typed.try_iter() {
                if let Some(request) = asked {
                    cast.enter_pin(request, pin.trim().to_owned());
                }
            }
            feed.picture(Picture {
                codec,
                data: Arc::clone(data),
                keyframe: index == 0,
                contiguous: true,
                received: Instant::now(),
            });
            feed.sound(tone.by_ref().take(SAMPLES).collect::<Vec<f32>>());
            next += FRAME;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            // The file has a keyframe only at its start.
            if restart.swap(false, Ordering::Relaxed) {
                println!("a TV wants a keyframe");
                break;
            }
        }
    }
}

/// Repeats some of the `samples` until they have `rate`, which is enough to hear a tone.
fn at_rate(samples: &[f32], rate: u32) -> Vec<f32> {
    let mut converted = Vec::new();
    let mut due = 0;
    for &sample in samples {
        due += rate;
        while due >= RATE.into() {
            due -= u32::from(RATE);
            converted.push(sample);
        }
    }
    converted
}

/// Cuts `clip` at the delimiter in front of each of its access units.
fn pictures(clip: &[u8]) -> eyre::Result<(Codec, Vec<Arc<[u8]>>)> {
    let (codec, delimiter) = if clip.starts_with(H264_DELIMITER) {
        (Codec::H264, H264_DELIMITER)
    } else {
        (Codec::H265, H265_DELIMITER)
    };
    let mut starts: Vec<_> = clip
        .windows(delimiter.len())
        .enumerate()
        .filter(|(_, bytes)| *bytes == delimiter)
        .map(|(start, _)| start)
        .collect();
    starts.push(clip.len());
    let pictures: Vec<Arc<[u8]>> = starts
        .iter()
        .zip(starts.iter().skip(1))
        .filter_map(|(&start, &end)| clip.get(start..end).map(Arc::from))
        .collect();
    eyre::ensure!(
        !pictures.is_empty(),
        "the file has no access unit delimiters"
    );
    Ok((codec, pictures))
}
