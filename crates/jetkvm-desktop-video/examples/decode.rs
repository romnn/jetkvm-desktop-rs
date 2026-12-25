//! Decodes an Annex B H.264 or H.265 file as fast as it can, in software unless asked for
//! hardware, and prints how long each picture took, to measure whether a machine keeps up
//! with a stream.
//!
//! Usage: `cargo run --release --example decode -- [--hardware] <file.h264|file.h265>`
//!
//! Limit the cores with `taskset` to stand in for a smaller machine; `RUST_LOG=info` shows
//! the threads FFmpeg decodes with and the backends tried.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_desktop_video::{Acceleration, AccessUnit, Decoder, VideoContext};

mod common;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let hardware = arguments.iter().any(|argument| argument == "--hardware");
    let path = arguments
        .iter()
        .find(|argument| !argument.starts_with("--"))
        .ok_or("usage: decode [--hardware] <file.h264|file.h265>")?
        .clone();
    let codec = common::codec_of(&path);
    let data = std::fs::read(&path)?;
    let units = common::access_units(&data, codec);

    let video = if hardware {
        hardware_context()?
    } else {
        VideoContext::software()
    };
    let mut decoder = Decoder::with_context(&video, Arc::default());
    let mut times = Vec::with_capacity(units.len());
    let mut pictures = 0;
    let started = Instant::now();
    for (tag, unit) in (0..).zip(&units) {
        let start = Instant::now();
        decoder.decode(AccessUnit {
            codec,
            data: unit,
            after_loss: false,
            tag,
        })?;
        pictures += usize::from(decoder.take_picture()?.is_some());
        times.push(start.elapsed());
    }
    let total = started.elapsed();
    times.sort();
    let at = |fraction: f64| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "an index into a list of a few thousand times"
        )]
        let index = ((times.len() as f64 - 1.0) * fraction).round() as usize;
        times.get(index).copied().unwrap_or_default()
    };
    let milliseconds = |time: Duration| time.as_secs_f64() * 1000.0;
    println!(
        "{path} ({}): {} units, {pictures} pictures in {:.2} s; per unit: mean {:.2} ms, median {:.2} ms, p99 {:.2} ms, max {:.2} ms",
        decoder.backend().unwrap_or("no backend"),
        units.len(),
        total.as_secs_f64(),
        milliseconds(total) / f64::from(u32::try_from(units.len().max(1))?),
        milliseconds(at(0.5)),
        milliseconds(at(0.99)),
        milliseconds(at(1.0)),
    );
    Ok(())
}

/// Opens a graphics device on the default adapter, shared with the hardware decoder where
/// it can be, for decoding in hardware.
fn hardware_context() -> Result<VideoContext, Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let instance = wgpu::Instance::default();
    let adapter =
        runtime.block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let graphics = runtime.block_on(jetkvm_desktop_video::request_device(
        &adapter,
        Acceleration::Hardware,
    ))?;
    Ok(graphics.video)
}
