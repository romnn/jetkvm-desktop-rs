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

use jetkvm_video::{Acceleration, AccessUnit, Codec, Decoder, VideoContext};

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
    let extension = std::path::Path::new(&path)
        .extension()
        .and_then(|extension| extension.to_str());
    let codec = if extension.is_some_and(|extension| extension.eq_ignore_ascii_case("h264")) {
        Codec::H264
    } else {
        Codec::H265
    };
    let data = std::fs::read(&path)?;
    let units = access_units(&data, codec);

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
    let graphics = runtime.block_on(jetkvm_video::request_device(
        &adapter,
        Acceleration::Hardware,
    ))?;
    Ok(graphics.video)
}

/// Splits an Annex B stream into access units, each with its start codes.
fn access_units(data: &[u8], codec: Codec) -> Vec<&[u8]> {
    let starts: Vec<usize> = (0..data.len().saturating_sub(2))
        .filter(|&at| data.get(at..at + 3) == Some(&[0, 0, 1]))
        .map(|at| {
            if at > 0 && data.get(at - 1) == Some(&0) {
                at - 1
            } else {
                at
            }
        })
        .collect();
    let mut units = Vec::new();
    let mut unit_start = None;
    let mut has_picture = false;
    for (index, &start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(data.len());
        let header = data.get(start..end).map_or(&[][..], |nal| {
            let offset = if nal.starts_with(&[0, 0, 0, 1]) { 4 } else { 3 };
            nal.get(offset..).unwrap_or_default()
        });
        let (picture, opens_unit) = classify(header, codec);
        // A new access unit begins at its first picture's first slice, or at the parameter
        // sets and messages that come before it.
        if opens_unit
            && has_picture
            && let Some(begin) = unit_start.replace(start)
        {
            units.extend(data.get(begin..start));
            has_picture = false;
        }
        unit_start.get_or_insert(start);
        has_picture |= picture;
    }
    if let Some(begin) = unit_start {
        units.extend(data.get(begin..));
    }
    units
}

/// Returns whether the NAL unit starting with `header` carries a slice, and whether it
/// opens a new access unit when the current one already has a picture.
fn classify(header: &[u8], codec: Codec) -> (bool, bool) {
    let (Some(&first), second) = (header.first(), header.get(1).copied().unwrap_or(0)) else {
        return (false, false);
    };
    match codec {
        Codec::H264 => {
            let kind = first & 0x1f;
            // A slice whose first macroblock is 0 starts a picture.
            let slice = (1..=5).contains(&kind);
            let opens = matches!(kind, 6..=9 | 14..=18) || (slice && second & 0x80 != 0);
            (slice, opens)
        }
        Codec::H265 => {
            let kind = (first >> 1) & 0x3f;
            let third = header.get(2).copied().unwrap_or(0);
            // A slice segment flagged first in its picture starts one.
            let slice = kind <= 31;
            let opens =
                matches!(kind, 32..=35 | 39 | 41..=44 | 48..=55) || (slice && third & 0x80 != 0);
            (slice, opens)
        }
    }
}
