//! Speaks into the microphone that a computer has for its viewers: a tone that says by its pitch which
//! second it is, by the clock of this computer.
//!
//! It is 1000 Hz in each second that ends with 0, 1200 Hz in one that ends with 1, and so on up to
//! 2800 Hz.
//!
//! Usage: `cargo run --example microphone -- <address>`
//!
//! The standard input says `on` or `off`.
//! It prints `ready`, then `on` or `off` once that is done, or `refused` with the reason.
//! It prints `ended` with the reason when the computer ends it.
//!
//! It records nothing here.

mod common;

use std::f32::consts::TAU;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_client::microphone::{self, Offer, Voice, VoicePacket};
use jetkvm_desktop_client::session::{Cipher, Destination, Session, SessionOptions, VideoCodecs};

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    let address = std::env::args().nth(1);
    let address = address.ok_or_eyre("usage: microphone <address>")?.parse()?;

    // Neither the video nor the sound is needed; a closed receiver makes the session discard them.
    let (video, _) = std::sync::mpsc::sync_channel(1);
    let (audio, _) = std::sync::mpsc::sync_channel(1);
    let mut options = SessionOptions {
        cipher: Cipher::default(),
        destination: Destination::any(address),
        acquaintance: common::acquaintance()?,
        codecs: VideoCodecs {
            h265: true,
            h264: true,
        },
        video_from_computer: false,
        login: None,
        statistics: false,
        tap: None,
    };
    let (session, _events) = Session::connect(&mut options, video, Some(audio)).await?;
    println!("ready");

    let (sender, mut lines) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut speaking: Option<Voice> = None;
    loop {
        let line = tokio::select! {
            () = session.closed() => eyre::bail!("the session ended"),
            problem = lost(speaking.as_ref()) => {
                println!("ended: {problem}");
                speaking = None;
                continue;
            }
            line = lines.recv() => line,
        };
        if let Some(voice) = speaking.take() {
            voice.end();
        }
        match line.as_deref() {
            None => break,
            Some("on") => match turn_on(&session).await {
                Ok(voice) => {
                    speaking = Some(voice);
                    println!("on");
                }
                Err(err) => println!("refused: {err:#}"),
            },
            Some("off") => {
                microphone::switch(&session, false).await?;
                println!("off");
            }
            Some(line) => eyre::bail!("no such line: {line}"),
        }
    }
    session.close();
    session.closed().await;
    Ok(())
}

async fn turn_on(session: &Session) -> eyre::Result<Voice> {
    let offer = microphone::offer(session).await?;
    eyre::ensure!(offer == Offer::Takes, "it has no microphone: {offer:?}");
    let voice = session.open_voice().ok_or_eyre("it takes no voice")?;
    microphone::switch(session, true).await?;
    tokio::spawn(speak(voice.clone()));
    Ok(voice)
}

/// Waits until the computer ends the voice, and returns why.
async fn lost(voice: Option<&Voice>) -> String {
    if let Some(voice) = voice {
        voice.ended().await;
        if let Some(problem) = voice.problem() {
            return problem.into();
        }
    }
    std::future::pending().await
}

/// Sends each packet once its last sample would have been recorded, until the `voice` ends.
async fn speak(voice: Voice) {
    let codec = voice.codec();
    let samples = codec.samples(codec.packet_time());
    let start = Instant::now();
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut elapsed = Duration::ZERO;
    while voice.is_open() {
        let samples = (0..samples)
            .map(|sample| {
                let time = since + elapsed + Duration::from_secs(sample) / codec.sample_rate();
                // Each pitch has whole waves in a second, so one goes over into the next.
                let into_second = Duration::from_nanos(time.subsec_nanos().into());
                let pitch = u16::try_from(1_000 + 200 * (time.as_secs() % 10)).unwrap_or(u16::MAX);
                0.5 * (f32::from(pitch) * TAU * into_second.as_secs_f32()).sin()
            })
            .collect();
        let recorded = start + elapsed;
        elapsed += codec.packet_time();
        tokio::time::sleep_until((start + elapsed).into()).await;
        voice.send(VoicePacket { samples, recorded });
    }
}
