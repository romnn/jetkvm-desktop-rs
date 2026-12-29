//! Connects to a device, records its video for a few seconds, and prints what arrived, the
//! audio packets counted beside it.
//!
//! Usage: `cargo run --example probe -- <address> [seconds] [output.h265]`
//!
//! `CIPHER` takes the values of the setting `cipher`, and `RUST_LOG=dimpl=debug` prints what the two sides
//! settled on.

mod common;

use std::io::Write as _;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_client::audio::EncodedAudio;
use jetkvm_desktop_client::session::{
    Cipher, Destination, EncodedFrame, Session, SessionEvent, SessionOptions, VideoCodecs,
};
use serde_json::json;

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,jetkvm_desktop_client=debug".into()),
        )
        .init();

    let mut arguments = std::env::args().skip(1);
    let address = arguments
        .next()
        .ok_or_eyre("usage: probe <address> [seconds] [output]")?
        .parse()?;
    let seconds: u64 = arguments.next().map_or(Ok(5), |value| value.parse())?;
    let output = arguments.next();

    let (video_sender, video) = std::sync::mpsc::sync_channel(8);
    let (audio_sender, audio) = std::sync::mpsc::sync_channel(8);
    let mut options = SessionOptions {
        cipher: std::env::var("CIPHER").map_or(Ok(Cipher::default()), |cipher| cipher.parse())?,
        destination: Destination::any(address),
        acquaintance: common::acquaintance()?,
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        video_from_computer: true,
        login: None,
        statistics: false,
        tap: None,
    };
    let started = Instant::now();
    let (session, mut events) =
        Session::connect(&mut options, video_sender, Some(audio_sender)).await?;
    println!("answer applied after {:?}", started.elapsed());

    // Record video on a plain thread, as a decoder would.
    let recorder = std::thread::spawn(move || record_video(&video, output));

    // Count audio on a plain thread, as a player would, playing nothing.
    let listener = std::thread::spawn(move || count_audio(&audio));

    let deadline = tokio::time::sleep(Duration::from_secs(seconds));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            () = &mut deadline => break,
            event = events.recv() => {
                let Some(event) = event else { break };
                match event {
                    SessionEvent::InputReady => {
                        println!("input ready after {:?}", started.elapsed());
                        let state = session.call("getVideoState", json!({})).await;
                        // The stand-in for a device refuses every call.
                        let state = state.map_or_else(|err| err.to_string(), |state| state.to_string());
                        println!("video state: {state}");
                    }
                    SessionEvent::Closed(reason) => {
                        println!("closed: {reason:?}");
                        break;
                    }
                    SessionEvent::Connected => println!("connected after {:?}", started.elapsed()),
                }
            }
        }
    }
    session.close();
    // Let the session end so the media channels close and the threads finish.
    while let Some(event) = events.recv().await {
        if matches!(event, SessionEvent::Closed(_)) {
            break;
        }
    }
    recorder
        .join()
        .map_err(|_| eyre::eyre!("recorder panicked"))??;
    listener
        .join()
        .map_err(|_| eyre::eyre!("audio listener panicked"))?;
    Ok(())
}

/// Counts the pictures that arrive until the session ends, writes them to the file `output`, and prints
/// how many there were.
fn record_video(video: &Receiver<EncodedFrame>, output: Option<String>) -> eyre::Result<()> {
    let mut file = output.map(std::fs::File::create).transpose()?;
    let mut frames = 0_u64;
    let mut keyframes = 0_u64;
    let mut bytes = 0_u64;
    let mut first = None;
    while let Ok(frame) = video.recv() {
        first.get_or_insert((Instant::now(), frame.codec));
        frames += 1;
        keyframes += u64::from(frame.keyframe);
        bytes += frame.data.len() as u64;
        if let Some(file) = file.as_mut() {
            file.write_all(&frame.data)?;
        }
    }
    if let Some((at, codec)) = first {
        let elapsed = at.elapsed().as_secs_f64();
        #[expect(clippy::cast_precision_loss, reason = "rates need no exact integers")]
        let (frame_rate, kilobits_per_second) = (
            frames as f64 / elapsed,
            bytes as f64 * 8.0 / 1000.0 / elapsed,
        );
        println!(
            "video: {codec:?}, {frames} frames ({keyframes} keyframes), \
             {frame_rate:.1} fps, {kilobits_per_second:.0} kbit/s",
        );
    } else {
        println!("video: nothing arrived");
    }
    Ok(())
}

/// Counts the audio packets that arrive until the session ends, and prints the count.
fn count_audio(audio: &Receiver<EncodedAudio>) {
    let mut packets = 0_u64;
    let mut gaps = 0_u64;
    let mut first = None;
    while let Ok(packet) = audio.recv() {
        first.get_or_insert(packet.codec);
        packets += 1;
        gaps += u64::from(!packet.contiguous);
    }
    match first {
        Some(codec) => println!("audio: {codec:?}, {packets} packets, {gaps} after a gap"),
        None => println!("audio: nothing arrived"),
    }
}
