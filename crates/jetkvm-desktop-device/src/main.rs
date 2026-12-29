//! Plays a JetKVM with a video file, to try the app without a device.
//!
//! ```text
//! cargo run -p jetkvm-desktop-device -- <clip.h265> [pictures per second] [address] [computer]
//! ```
//!
//! It listens at `127.0.0.1:8080` unless told otherwise, prints the input it gets and refuses
//! every call.
//! With `computer`, it plays OS Services on a computer named `office`, with a new key each time, that
//! knows no viewer and prints the code to pair with.
//! A second one at another address plays the direct way to the same target that way, for `--direct`.
//! The file is Annex B with an access unit delimiter before every picture and a keyframe only at
//! its start, as from this command:
//!
//! ```text
//! ffmpeg -f lavfi -i testsrc2=size=3840x2160:rate=60:duration=4 -pix_fmt yuv420p -c:v libx265 \
//!     -x265-params aud=1:bframes=0:keyint=-1:repeat-headers=1 clip.h265
//! ```

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_device::{Computer, Device, DeviceOptions, Event, HidInput, VideoFrame, Viewer};
use jetkvm_desktop_pairing::Code;
use serde_json::json;
use tokio::time::MissedTickBehavior;

/// The start code and header of an H.265 access unit delimiter.
const DELIMITER: [u8; 6] = [0, 0, 0, 1, 0x46, 0x01];

/// The clock of video in RTP.
const VIDEO_CLOCK: u64 = 90_000;

/// How many pictures go out per second unless told otherwise.
const RATE: NonZeroU32 = NonZeroU32::new(60).unwrap();

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    let mut arguments = std::env::args().skip(1);
    let clip = arguments.next().ok_or_eyre("name an H.265 file to send")?;
    let rate = arguments.next().map_or(Ok(RATE), |rate| rate.parse())?;
    let address = arguments.next().unwrap_or_else(|| "127.0.0.1:8080".into());
    let code = match arguments.next().as_deref() {
        None => None,
        Some("computer") => Some(Code::random()),
        Some(other) => eyre::bail!("it plays a `computer` or a JetKVM, and no {other:?}"),
    };
    let pictures = pictures(&std::fs::read(clip)?);
    eyre::ensure!(
        !pictures.is_empty(),
        "the file has no access unit delimiters"
    );
    let options = DeviceOptions {
        address: address.parse()?,
        computer: code.clone().map(|code| Computer {
            viewers: Some(HashMap::new()),
            code: Some(code),
            ..Computer::default()
        }),
        ..DeviceOptions::default()
    };
    let mut device = Device::start(options).await?;
    println!(
        "sending {} pictures at {rate} fps, at {address}",
        pictures.len()
    );

    if let Some(code) = code {
        println!("the code to pair with is {}", code.as_str());
    }

    let mut viewer: Option<Viewer> = None;
    let mut playing = false;
    let mut next_picture = 0;
    let mut sent: u64 = 0;
    let mut clock = tokio::time::interval(Duration::from_secs(1) / rate.get());
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            entered = device.accept() => {
                viewer = Some(entered.ok_or_eyre("the listener failed")?);
                playing = false;
                println!("a viewer connected");
            }
            event = async { viewer.as_mut()?.next().await }, if viewer.is_some() => match event {
                // The file has a keyframe only at its start.
                Some(Event::KeyframeRequest) => next_picture = 0,
                Some(Event::Ready) => {
                    if let Some(viewer) = &viewer {
                        // As the direct way, it is only used while it takes all input.
                        let input = json!({"keyboard": true, "mouse": true, "fineWheel": true});
                        let state = json!({"ready": true, "fps": rate, "guestInput": input});
                        viewer.notify("videoInputState", &state);
                    }
                    playing = true;
                    next_picture = 0;
                }
                // It offers no terminal and takes no files.
                Some(
                    Event::Input(HidInput::KeepAlive)
                    | Event::Notification { .. }
                    | Event::Voice(_)
                    | Event::TerminalInput(_)
                    | Event::TerminalText(_)
                    | Event::FileData(_),
                ) => {}
                Some(Event::Input(input)) => println!("{input:?}"),
                Some(Event::Call(call)) => println!("refused {} {}", call.method(), call.params()),
                None => {
                    viewer = None;
                    println!("the viewer left");
                }
            },
            _ = clock.tick(), if playing => {
                if let (Some(viewer), Some(picture)) = (&viewer, pictures.get(next_picture)) {
                    viewer.send_video(VideoFrame {
                        time_90khz: sent * VIDEO_CLOCK / u64::from(rate.get()),
                        data: Arc::clone(picture),
                        loses_last_packet: false,
                    });
                    sent += 1;
                    next_picture = (next_picture + 1) % pictures.len();
                }
            }
        }
    }
}

/// Splits the file before every access unit delimiter.
fn pictures(clip: &[u8]) -> Vec<Arc<[u8]>> {
    let mut starts: Vec<_> = clip
        .windows(DELIMITER.len())
        .enumerate()
        .filter(|(_, bytes)| *bytes == DELIMITER)
        .map(|(start, _)| start)
        .collect();
    starts.push(clip.len());
    starts
        .windows(2)
        .filter_map(|bounds| match bounds {
            &[start, end] => clip.get(start..end).map(Arc::from),
            _ => None,
        })
        .collect()
}
