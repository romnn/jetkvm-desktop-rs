//! Decodes an Annex B H.264 or H.265 file as fast as it can, in software unless asked for
//! hardware, and prints how long each picture took, to measure whether a machine keeps up
//! with a stream.
//!
//! Usage:
//!
//! - `cargo run --release -p jetkvm-desktop-video --example decode -- [--hardware] <file.h264|file.h265>`
//! - `cargo run --release -p jetkvm-desktop-video --example decode -- --compare [--rounds <n>] <file.h264|file.h265>`
//!
//! With `--compare`, decodes, uploads and draws every picture into an offscreen target in
//! alternating rounds (`rounds`, default 5) on both hardware paths: host upload
//! ([`VideoContext::default`]) and the shared GPU path ([`jetkvm_desktop_video::request_device`],
//! Metal zero-copy on macOS and Vulkan video on Linux).
//!
//! Limit the cores with `taskset` to stand in for a smaller machine; `RUST_LOG=info` shows
//! the threads FFmpeg decodes with and the backends tried.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jetkvm_desktop_offscreen::{Gpu, Target};
use jetkvm_desktop_video::{
    Acceleration, AccessUnit, Codec, Decoder, FrameSize, GraphicsDevice, Scaling, VideoContext,
    VideoRenderer, Viewport,
};

mod common;

const USAGE: &str = "usage: decode [--hardware | --compare [--rounds <n>]] <file.h264|file.h265>";
const DEFAULT_ROUNDS: usize = 5;
const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let mut hardware = false;
    let mut compare = false;
    let mut rounds = DEFAULT_ROUNDS;
    let mut path = None;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--hardware" => hardware = true,
            "--compare" => compare = true,
            "--rounds" => {
                rounds = arguments
                    .next()
                    .and_then(|value| value.parse().ok())
                    .filter(|&value| value >= 1)
                    .ok_or(USAGE)?;
            }
            flag if flag.starts_with("--") => return Err(USAGE.into()),
            _ => path = Some(argument),
        }
    }
    let path = path.ok_or(USAGE)?;
    let codec = common::codec_of(&path);
    let data = std::fs::read(&path)?;
    let units = common::access_units(&data, codec);

    if compare {
        return run_compare(&path, codec, &units, rounds);
    }

    let video = if hardware {
        open_hardware()?.graphics.video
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
    println!(
        "{path} ({}): {} units, {pictures} pictures in {:.2} s; per unit: mean {:.2} ms, median {:.2} ms, p99 {:.2} ms, max {:.2} ms",
        decoder.backend().unwrap_or("no backend"),
        units.len(),
        total.as_secs_f64(),
        milliseconds(total) / f64::from(u32::try_from(units.len().max(1))?),
        milliseconds(percentile(&times, 0.5)),
        milliseconds(percentile(&times, 0.99)),
        milliseconds(percentile(&times, 1.0)),
    );
    Ok(())
}

/// An opened graphics device together with its adapter info.
struct HardwareDevice {
    info: wgpu::AdapterInfo,
    graphics: GraphicsDevice,
}

/// Opens a graphics device on the default adapter, shared with the hardware decoder where
/// it can be, for decoding in hardware.
fn open_hardware() -> Result<HardwareDevice, Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let instance = wgpu::Instance::default();
    let adapter =
        runtime.block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let info = adapter.get_info();
    let graphics = runtime.block_on(jetkvm_desktop_video::request_device(
        &adapter,
        Acceleration::Hardware,
    ))?;
    Ok(HardwareDevice { info, graphics })
}

/// Timings collected for one full pass over the clip.
struct PassMetrics {
    backend: &'static str,
    pictures: usize,
    total: Duration,
    /// Per-picture time from `decode` until `queue.submit` returns (CPU work including any
    /// host lock, pack and `write_texture`).
    submit: Vec<Duration>,
    /// Per-picture time from `decode` until the GPU finishes the draw.
    done: Vec<Duration>,
}

/// Runs `rounds` alternating passes of host-upload vs GPU-zero-copy decode+draw and prints
/// per-round and pooled median / p95 summaries.
fn run_compare(
    path: &str,
    codec: Codec,
    units: &[&[u8]],
    rounds: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let HardwareDevice { info, graphics } = open_hardware()?;
    println!(
        "adapter: {} ({:?}, {:?})",
        info.name, info.device_type, info.backend
    );
    println!(
        "clip: {path} ({codec:?}, {} units), {rounds} alternating rounds",
        units.len()
    );
    let gpu = Gpu {
        info,
        device: graphics.device.clone(),
        queue: graphics.queue.clone(),
    };
    let host_context = VideoContext::default();
    let gpu_context = graphics.video;

    let mut host_totals = Vec::with_capacity(rounds);
    let mut gpu_totals = Vec::with_capacity(rounds);
    let mut host_submit = Vec::with_capacity(rounds * units.len());
    let mut gpu_submit = Vec::with_capacity(rounds * units.len());
    let mut host_done = Vec::with_capacity(rounds * units.len());
    let mut gpu_done = Vec::with_capacity(rounds * units.len());
    let mut host_backend = "no backend";
    let mut gpu_backend = "no backend";

    for round in 0..rounds {
        let order = if round.is_multiple_of(2) {
            [false, true]
        } else {
            [true, false]
        };
        for use_gpu in order {
            let context = if use_gpu { &gpu_context } else { &host_context };
            let label = if use_gpu { "gpu" } else { "host" };
            let metrics = measure_pass(&gpu, context, codec, units)?;
            println!(
                "round {} {label:>4} ({}): {} pictures in {:.1} ms (submit med {:.2} ms, done med {:.2} ms)",
                round + 1,
                metrics.backend,
                metrics.pictures,
                milliseconds(metrics.total),
                milliseconds(sorted_percentile(&metrics.submit, 0.5)),
                milliseconds(sorted_percentile(&metrics.done, 0.5)),
            );
            if use_gpu {
                gpu_backend = metrics.backend;
                gpu_totals.push(metrics.total);
                gpu_submit.extend(metrics.submit);
                gpu_done.extend(metrics.done);
            } else {
                host_backend = metrics.backend;
                host_totals.push(metrics.total);
                host_submit.extend(metrics.submit);
                host_done.extend(metrics.done);
            }
        }
    }

    print_summary(
        "host",
        host_backend,
        &host_totals,
        &mut host_submit,
        &mut host_done,
    );
    print_summary(
        "gpu",
        gpu_backend,
        &gpu_totals,
        &mut gpu_submit,
        &mut gpu_done,
    );
    Ok(())
}

/// The offscreen render target reused across pictures of the same size.
struct Offscreen {
    size: FrameSize,
    target: Target,
}

/// Decodes, uploads and draws every picture of `units` into an offscreen target, waiting for
/// each draw to complete so both paths measure decode-to-draw latency without unbounded GPU
/// queuing.
fn measure_pass(
    gpu: &Gpu,
    video: &VideoContext,
    codec: Codec,
    units: &[&[u8]],
) -> Result<PassMetrics, Box<dyn std::error::Error>> {
    let mut decoder = Decoder::with_context(video, Arc::default());
    let mut renderer = VideoRenderer::new(&gpu.device, TARGET_FORMAT);
    let mut offscreen: Option<Offscreen> = None;
    let mut submit = Vec::with_capacity(units.len());
    let mut done = Vec::with_capacity(units.len());
    let started = Instant::now();

    for (tag, unit) in (0..).zip(units) {
        let start = Instant::now();
        decoder.decode(AccessUnit {
            codec,
            data: unit,
            after_loss: false,
            tag,
        })?;
        let Some(frame) = decoder.take_picture()? else {
            continue;
        };
        let size = frame.size();
        if !renderer.upload(&gpu.device, &gpu.queue, frame)? {
            continue;
        }
        let draw_target = match &mut offscreen {
            Some(current) if current.size == size => &current.target,
            slot => {
                &slot
                    .insert(Offscreen {
                        size,
                        target: Target::new(gpu, size.width, size.height, TARGET_FORMAT),
                    })
                    .target
            }
        };
        #[expect(
            clippy::cast_precision_loss,
            reason = "video frame dimensions fit an f32"
        )]
        let viewport = Viewport {
            x: 0.0,
            y: 0.0,
            width: size.width as f32,
            height: size.height as f32,
        };
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        renderer.draw(
            &mut draw_target.pass(&mut encoder, None),
            viewport,
            Scaling::Bilinear,
        );
        let submission = gpu.queue.submit([encoder.finish()]);
        submit.push(start.elapsed());
        gpu.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        })?;
        done.push(start.elapsed());
    }
    let total = started.elapsed();
    let backend = decoder.backend().unwrap_or("no backend");
    let pictures = done.len();
    Ok(PassMetrics {
        backend,
        pictures,
        total,
        submit,
        done,
    })
}

fn print_summary(
    label: &str,
    backend: &str,
    totals: &[Duration],
    submit: &mut [Duration],
    done: &mut [Duration],
) {
    let mut totals = totals.to_vec();
    totals.sort();
    submit.sort();
    done.sort();
    println!(
        "summary {label:>4} ({backend}): round med {:.1} ms / p95 {:.1} ms | submit med {:.2} ms / p95 {:.2} ms | done med {:.2} ms / p95 {:.2} ms",
        milliseconds(percentile(&totals, 0.5)),
        milliseconds(percentile(&totals, 0.95)),
        milliseconds(percentile(submit, 0.5)),
        milliseconds(percentile(submit, 0.95)),
        milliseconds(percentile(done, 0.5)),
        milliseconds(percentile(done, 0.95)),
    );
}

fn sorted_percentile(values: &[Duration], fraction: f64) -> Duration {
    let mut sorted = values.to_vec();
    sorted.sort();
    percentile(&sorted, fraction)
}

fn percentile(sorted: &[Duration], fraction: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "an index into a list of frame timings"
    )]
    let index = ((sorted.len() as f64 - 1.0) * fraction).round() as usize;
    sorted.get(index).copied().unwrap_or_default()
}

fn milliseconds(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}
