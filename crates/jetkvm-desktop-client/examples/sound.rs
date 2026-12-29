//! Records the sound of a directly connected computer without playing it locally.
//!
//! Run `cargo run --example sound -- <address>` and wait for `ready`.
//! Send `on` or `off` on standard input to report playback and wait for the same word back.
//! Each `save <file>` writes the left channel since the last save as 48 kHz signed 16-bit PCM.
//! The reply is `began recording` once the file is ready and the next recording has begun.

mod common;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_client::audio::{self, AudioCodec, EncodedAudio};
use jetkvm_desktop_client::session::{
    Audio, Cipher, Destination, Expected, Session, SessionOptions, VideoCodecs,
};
use opus_rs::OpusDecoder;
use parking_lot::Mutex;

/// The samples of a second.
const RATE: u64 = 48_000;

/// The frames of a packet, 10 ms.
const FRAMES: usize = 480;

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    let address = std::env::args()
        .nth(1)
        .ok_or_eyre("usage: sound <address>")?
        .parse()?;

    let (video, _) = std::sync::mpsc::sync_channel(1);
    let (sender, packets) = std::sync::mpsc::sync_channel(8);
    let mut options = SessionOptions {
        cipher: Cipher::default(),
        destination: Destination {
            addresses: vec![address],
            expected: Expected::Computer(None),
        },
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
    let (session, _events) =
        Session::connect(&mut options, video, Some(Audio::Sound(sender))).await?;
    let recording = Arc::new(Mutex::new(Recording::new()));
    let listener = std::thread::spawn({
        let recording = Arc::clone(&recording);
        move || listen(&packets, &recording)
    });
    println!("ready");

    let (sender, mut lines) = tokio::sync::mpsc::channel(1);
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if sender.blocking_send(line).is_err() {
                break;
            }
        }
    });
    loop {
        let line = tokio::select! {
            () = session.closed() => eyre::bail!("the session ended"),
            line = lines.recv() => line,
        };
        match line.as_deref() {
            None => break,
            Some(line @ ("on" | "off")) => {
                // The Mac check exercises the call before the service gets its release version.
                let supported = audio::set_played(&session, line == "on").await?;
                eyre::ensure!(supported, "OS Services does not support playback reports");
                println!("{line}");
            }
            Some(line) => {
                let file = line.strip_prefix("save ").ok_or_eyre("no such line")?;
                let ended = std::mem::replace(&mut *recording.lock(), Recording::new());
                ended.save(file)?;
                println!("began recording");
            }
        }
    }
    session.close();
    listener
        .join()
        .map_err(|_| eyre::eyre!("the listener panicked"))?
}

fn listen(packets: &Receiver<EncodedAudio>, recording: &Mutex<Recording>) -> eyre::Result<()> {
    let mut opus =
        OpusDecoder::new(48_000, 2).map_err(|err| eyre::eyre!("no Opus decoder: {err}"))?;
    let mut frames = [[0.0; 2]; FRAMES];
    while let Ok(packet) = packets.recv() {
        eyre::ensure!(packet.codec == AudioCodec::Opus, "expected Opus audio");
        let decoded = opus
            .decode(&packet.data, FRAMES, frames.as_flattened_mut())
            .map_err(|err| eyre::eyre!("a broken packet: {err}"))?;
        eyre::ensure!(decoded == FRAMES, "unexpected Opus packet duration");
        recording.lock().add(&packet, &frames);
    }
    Ok(())
}

struct Recording {
    began: Instant,
    /// The first packet's position in the stream and in this recording.
    first: Option<(u64, usize)>,
    samples: Vec<i16>,
}

impl Recording {
    fn new() -> Self {
        Self {
            began: Instant::now(),
            first: None,
            samples: Vec::new(),
        }
    }

    /// Returns how many samples have passed since it began.
    fn elapsed(&self) -> usize {
        usize::try_from(self.began.elapsed().as_micros() * u128::from(RATE) / 1_000_000)
            .unwrap_or(usize::MAX)
    }

    fn add(&mut self, packet: &EncodedAudio, frames: &[[f32; 2]]) {
        let elapsed = self.elapsed();
        let (position, start) = *self
            .first
            .get_or_insert((packet.position, elapsed.saturating_sub(FRAMES)));
        // A gap in the stream can leave at most the elapsed time silent.
        let since_first =
            usize::try_from(packet.position.saturating_sub(position)).unwrap_or(elapsed);
        let at = start.saturating_add(since_first).min(elapsed);
        self.samples.resize(at.max(self.samples.len()), 0);
        self.samples.extend(frames.iter().map(|[left, _]| {
            #[expect(clippy::cast_possible_truncation, reason = "it is clamped to 16 bits")]
            let sample = (left.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
            sample
        }));
    }

    fn save(mut self, file: &str) -> std::io::Result<()> {
        let elapsed = self.elapsed();
        self.samples.resize(elapsed.max(self.samples.len()), 0);
        let bytes: Vec<u8> = self
            .samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        std::fs::write(file, bytes)
    }
}
