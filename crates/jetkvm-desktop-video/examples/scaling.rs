//! Measures how long the GPU takes to draw a decoded picture with each scaling algorithm,
//! into targets from a single pixel to beyond its size, and writes what each draws at 800x450
//! to PPM files to compare.
//!
//! Usage: `cargo run --release -p jetkvm-desktop-video --example scaling -- [--nv12] [--draws <n>]
//! <file.h265> [dir]`
//!
//! The picture is the file's 30th, decoded in software, or with `--nv12` by a hardware
//! decoder that reads its pictures back to host memory as NV12; the example opens no Vulkan
//! device to share with a decoder, so unlike the app it never draws pictures the Vulkan
//! decoder keeps on the GPU.
//! It prints the backend and layout it got.
//! The last columns are the picture blurred, by shares of its width that stand for the beginning, the
//! middle and the end of a banner's fade, with the pass that shrinks it for that.
//! Each algorithm and size gets 100 timed draws, or `--draws`, from 1 to 2048.
//! Timing needs the adapter's timestamp queries, which the example asks for only where the
//! adapter has them.
//! `WGPU_ADAPTER_NAME` picks the adapter by name, such as `llvmpipe` for lavapipe on the CPU.

use std::sync::Arc;

use jetkvm_desktop_offscreen::{Gpu, Target};
use jetkvm_desktop_video::{
    AccessUnit, DecodedFrame, Decoder, Scaling, VideoContext, VideoRenderer, Viewport,
};

mod common;

/// The sizes each algorithm draws into: down to a pixel, where area's cost per pixel is
/// largest, the common window sizes, one to one with a 4K picture, and an enlargement.
const TARGETS: [[u32; 2]; 12] = [
    [1, 1],
    [4, 2],
    [16, 9],
    [30, 17],
    [80, 45],
    [384, 216],
    [800, 450],
    [1920, 1080],
    [2560, 1440],
    [3464, 1948],
    [3840, 2160],
    [5120, 2880],
];

/// How strong the blurs are, as standard deviations in shares of the picture's width.
const BLURS: [f32; 3] = [0.1 / 480.0, 0.5 / 480.0, 1.0 / 480.0];

/// The target format, which the PPM files take as it is.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The most timed draws per algorithm and size, each of which writes two of the at most 4096
/// queries a query set holds.
const MOST_DRAWS: u32 = 2048;

/// The usage the example prints when its arguments are wrong.
const USAGE: &str = "usage: scaling [--nv12] [--draws <1..=2048>] <file.h264|file.h265> [dir]";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut nv12 = false;
    let mut draws = 100;
    let mut paths = Vec::new();
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--nv12" => nv12 = true,
            "--draws" => {
                draws = arguments
                    .next()
                    .and_then(|draws| draws.parse().ok())
                    .filter(|draws| (1..=MOST_DRAWS).contains(draws))
                    .ok_or(USAGE)?;
            }
            _ => paths.push(argument),
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let mut paths = paths.iter();
    let path = paths.next().ok_or(USAGE)?;
    let directory = paths.next();

    let gpu = Gpu::new(wgpu::Features::TIMESTAMP_QUERY)?;
    println!(
        "adapter: {} ({:?}, {:?})",
        gpu.info.name, gpu.info.device_type, gpu.info.backend
    );

    let codec = common::codec_of(path);
    let data = std::fs::read(path)?;
    let video = if nv12 {
        VideoContext::default()
    } else {
        VideoContext::software()
    };
    let mut decoder = Decoder::with_context(&video, Arc::default());
    let mut newest = None;
    for (tag, unit) in (0..30).zip(common::access_units(&data, codec)) {
        decoder.decode(AccessUnit {
            codec,
            data: unit,
            after_loss: false,
            tag,
        })?;
        if let Some(frame) = decoder.take_picture()? {
            newest = Some(Decoded {
                frame,
                backend: decoder.backend(),
            });
        }
    }
    let Decoded { frame, backend } = newest.ok_or("the file holds no picture")?;
    let size = frame.size();
    println!(
        "picture: {}x{}, {:?}, decoded by {}",
        size.width,
        size.height,
        frame.layout(),
        backend.unwrap_or("nothing")
    );

    let mut renderer = VideoRenderer::new(&gpu.device, FORMAT);
    renderer.upload(&gpu.device, &gpu.queue, frame)?;

    if gpu
        .device
        .features()
        .contains(wgpu::Features::TIMESTAMP_QUERY)
    {
        table(&gpu, &mut renderer, draws)?;
    } else {
        println!("the adapter has no timestamp queries, so nothing is timed");
    }

    if let Some(directory) = directory {
        for &scaling in Scaling::all() {
            let target = Target::new(&gpu, 800, 450, FORMAT);
            let mut encoder = encoder(&gpu);
            let prepared = renderer
                .prepare(
                    &gpu.device,
                    &gpu.queue,
                    &mut encoder,
                    all_of([800, 450]),
                    scaling,
                    0.0,
                )
                .ok_or("there is no picture")?;
            renderer.draw(&mut target.pass(&mut encoder, None), &prepared);
            let pixels = target.pixels(&gpu, encoder)?;
            let file = std::path::Path::new(directory).join(format!("{scaling}.ppm"));
            let mut ppm = b"P6 800 450 255\n".to_vec();
            ppm.extend(pixels.iter().flat_map(|pixel| &pixel[..3]));
            std::fs::write(&file, ppm)?;
            println!("wrote {}", file.display());
        }
    }
    Ok(())
}

/// A decoded picture and the backend that handed it out.
struct Decoded {
    frame: DecodedFrame,
    backend: Option<&'static str>,
}

/// Prints a table of the median and 99th percentile GPU time of `draws` draws per algorithm
/// and target size.
fn table(
    gpu: &Gpu,
    renderer: &mut VideoRenderer,
    draws: u32,
) -> Result<(), jetkvm_desktop_offscreen::Error> {
    println!("GPU time per draw, median / p99, in ms, over {draws} draws:");
    print!("{:>11}", "");
    for &scaling in Scaling::all() {
        print!("{:>18}", scaling.name());
    }
    for blur in BLURS {
        print!("{:>18}", format!("blur 1/{:.0}", 1.0 / blur));
    }
    println!();
    for target in TARGETS {
        let [width, height] = target;
        print!("{:>11}", format!("{width}x{height}"));
        let scalings = Scaling::all().iter().map(|&scaling| (scaling, 0.0));
        let blurs = BLURS.map(|blur| (Scaling::Bilinear, blur));
        for (scaling, blur) in scalings.chain(blurs) {
            let mut times = time(gpu, renderer, target, scaling, blur, draws)?;
            times.sort_by(f64::total_cmp);
            let at = |fraction: f64| {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    clippy::cast_precision_loss,
                    reason = "an index into a few hundred times"
                )]
                let index = ((times.len() as f64 - 1.0) * fraction).round() as usize;
                times.get(index).copied().unwrap_or_default()
            };
            print!("{:>18}", format!("{:.3} / {:.3}", at(0.5), at(0.99)));
        }
        println!();
    }
    Ok(())
}

/// Returns a new command encoder.
fn encoder(gpu: &Gpu) -> wgpu::CommandEncoder {
    gpu.device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default())
}

/// Returns all of a target of `width` by `height`.
fn all_of([width, height]: [u32; 2]) -> Viewport {
    #[expect(clippy::cast_precision_loss, reason = "target sizes fit an f32")]
    let [width, height] = [width as f32, height as f32];
    Viewport {
        x: 0.0,
        y: 0.0,
        width,
        height,
    }
}

/// Draws the picture `draws` times into a target of `size` with `scaling`, blurred by `blur`, and
/// returns how long each draw took on the GPU, in milliseconds.
fn time(
    gpu: &Gpu,
    renderer: &mut VideoRenderer,
    size: [u32; 2],
    scaling: Scaling,
    blur: f32,
    draws: u32,
) -> Result<Vec<f64>, jetkvm_desktop_offscreen::Error> {
    let [width, height] = size;
    let viewport = all_of(size);
    let target = Target::new(gpu, width, height, FORMAT);
    // Begins the time before the passes that come before the draw, with next to nothing to clear.
    let start = Target::new(gpu, 1, 1, FORMAT);
    let queries = gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("draws"),
        ty: wgpu::QueryType::Timestamp,
        count: 2 * draws,
    });
    let bytes = u64::from(2 * draws) * 8;
    let resolved = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("resolved"),
        size: bytes,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: bytes,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = encoder(gpu);
    for index in 0..draws {
        let timestamps = |begin, end| wgpu::RenderPassTimestampWrites {
            query_set: &queries,
            beginning_of_pass_write_index: begin,
            end_of_pass_write_index: end,
        };
        start.pass(&mut encoder, Some(timestamps(Some(2 * index), None)));
        let prepared = renderer.prepare(
            &gpu.device,
            &gpu.queue,
            &mut encoder,
            viewport,
            scaling,
            blur,
        );
        let mut pass = target.pass(&mut encoder, Some(timestamps(None, Some(2 * index + 1))));
        if let Some(prepared) = &prepared {
            renderer.draw(&mut pass, prepared);
        }
    }
    encoder.resolve_query_set(&queries, 0..2 * draws, &resolved, 0);
    encoder.copy_buffer_to_buffer(&resolved, 0, &readback, 0, bytes);
    let ticks: Vec<u64> = gpu
        .read(encoder, &readback)?
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .collect();
    let period = f64::from(gpu.queue.get_timestamp_period());
    #[expect(clippy::cast_precision_loss, reason = "tick counts of at most seconds")]
    let times = ticks
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[begin, end]| end.saturating_sub(*begin) as f64 * period / 1e6)
        .collect();
    Ok(times)
}
