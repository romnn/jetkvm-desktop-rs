//! Connects to a device, records its video for a few seconds, and prints what arrived.
//!
//! Usage: `cargo run --example probe -- <address> [seconds] [output.h265]`

use std::io::Write as _;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_client::session::{Cipher, Session, SessionEvent, SessionOptions, VideoCodecs};
use serde_json::json;

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,jetkvm_client=debug".into()),
        )
        .init();

    let mut arguments = std::env::args().skip(1);
    let address = arguments
        .next()
        .ok_or_eyre("usage: probe <address> [seconds] [output]")?;
    let seconds: u64 = arguments.next().map_or(Ok(5), |value| value.parse())?;
    let output = arguments.next();

    let (video_sender, video) = std::sync::mpsc::sync_channel(8);
    let options = SessionOptions {
        cipher: Cipher::default(),
        address,
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        login: None,
        statistics: false,
    };
    let started = Instant::now();
    let (session, mut events) = Session::connect(options, video_sender).await?;
    println!("answer applied after {:?}", started.elapsed());

    // Record video on a plain thread, as a decoder would.
    let recorder = std::thread::spawn(move || -> eyre::Result<()> {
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
    });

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
                        let state = session.call("getVideoState", json!({})).await?;
                        println!("video state: {state}");
                    }
                    SessionEvent::Rpc { method, .. } => println!("event: {method}"),
                    SessionEvent::Closed(reason) => {
                        println!("closed: {reason:?}");
                        break;
                    }
                    other => println!("{other:?} after {:?}", started.elapsed()),
                }
            }
        }
    }
    session.close();
    // Let the session end so the video channel closes and the recorder finishes.
    while let Some(event) = events.recv().await {
        if matches!(event, SessionEvent::Closed(_)) {
            break;
        }
    }
    recorder
        .join()
        .map_err(|_| eyre::eyre!("recorder panicked"))??;
    Ok(())
}
