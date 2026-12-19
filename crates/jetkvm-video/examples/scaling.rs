//! Measures how long the GPU takes to draw a decoded picture with each scaling algorithm,
//! into targets from a fifth of its size to beyond it, and writes what each draws at
//! 800x450 to PPM files to compare.
//!
//! Usage: `cargo run --release -p jetkvm-video --example scaling -- [--nv12] <file.h265> [dir]`
//!
//! The picture is the file's 30th, decoded in software as planar 4:2:0, or with `--nv12`
//! by a hardware decoder that reads its pictures back as NV12.
//! Timing needs the adapter's timestamp queries, which the example asks for only where the
//! adapter has them.

use std::sync::Arc;
use std::time::Instant;

use jetkvm_video::{
    AccessUnit, DecodedFrame, Decoder, Scaling, VideoContext, VideoRenderer, Viewport,
};

mod common;

/// The sizes each algorithm draws into: an extreme reduction, the common window sizes,
/// one to one with a 4K picture, and an enlargement.
const TARGETS: [[u32; 2]; 6] = [
    [384, 216],
    [800, 450],
    [1920, 1080],
    [2560, 1440],
    [3840, 2160],
    [5120, 2880],
];

/// How many timed draws each algorithm and size get.
const DRAWS: u32 = 100;

/// The target format, which the PPM files take as it is.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let nv12 = arguments.iter().any(|argument| argument == "--nv12");
    let mut paths = arguments
        .iter()
        .filter(|argument| !argument.starts_with("--"));
    let path = paths
        .next()
        .ok_or("usage: scaling [--nv12] <file.h264|file.h265> [dir]")?;
    let directory = paths.next();

    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let instance = wgpu::Instance::default();
    let adapter =
        runtime.block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))?;
    let timed = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY);
    let (device, queue) = runtime.block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: if timed {
            wgpu::Features::TIMESTAMP_QUERY
        } else {
            wgpu::Features::empty()
        },
        ..wgpu::DeviceDescriptor::default()
    }))?;
    println!("adapter: {}", adapter.get_info().name);

    let frame = picture(path, nv12)?;
    let size = frame.size();
    println!(
        "picture: {}x{}, {}",
        size.width,
        size.height,
        if nv12 { "NV12" } else { "planar" }
    );

    let started = Instant::now();
    let mut renderer = VideoRenderer::new(&device, FORMAT);
    println!(
        "pipelines built in {:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
    renderer.upload(&device, &queue, frame)?;

    if timed {
        println!("GPU time per draw, median / p99, in ms:");
        print!("{:>11}", "");
        for &scaling in Scaling::all() {
            print!("{:>16}", scaling.name());
        }
        println!();
        for [width, height] in TARGETS {
            print!("{:>11}", format!("{width}x{height}"));
            for &scaling in Scaling::all() {
                let mut draws = time(&device, &queue, &renderer, [width, height], scaling)?;
                draws.sort_by(f64::total_cmp);
                let at = |fraction: f64| {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        clippy::cast_precision_loss,
                        reason = "an index into a hundred times"
                    )]
                    let index = ((draws.len() as f64 - 1.0) * fraction).round() as usize;
                    draws.get(index).copied().unwrap_or_default()
                };
                print!("{:>16}", format!("{:.3} / {:.3}", at(0.5), at(0.99)));
            }
            println!();
        }
    } else {
        println!("the adapter has no timestamp queries, so nothing is timed");
    }

    if let Some(directory) = directory {
        for &scaling in Scaling::all() {
            let pixels = draw(&device, &queue, &renderer, [800, 450], scaling)?;
            let file = std::path::Path::new(directory).join(format!("{scaling}.ppm"));
            let mut ppm = b"P6 800 450 255\n".to_vec();
            ppm.extend(pixels.iter().flat_map(|pixel| &pixel[..3]));
            std::fs::write(&file, ppm)?;
            println!("wrote {}", file.display());
        }
    }
    Ok(())
}

/// Returns the 30th picture of the Annex B file at `path`, or its last if it has fewer,
/// decoded as NV12 when `nv12` and as planar 4:2:0 otherwise.
fn picture(path: &str, nv12: bool) -> Result<DecodedFrame, Box<dyn std::error::Error>> {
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
        newest = decoder.take_picture()?.or(newest);
    }
    Ok(newest.ok_or("the file holds no picture")?)
}

/// Creates a target of `size` to draw into.
fn target(device: &wgpu::Device, [width, height]: [u32; 2]) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

/// Records a pass that draws the picture over all of `view`, of `size`, with `scaling`,
/// timed into `timestamps` when given.
fn record(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    renderer: &VideoRenderer,
    [width, height]: [u32; 2],
    scaling: Scaling,
    timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("video"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations::default(),
        })],
        depth_stencil_attachment: None,
        timestamp_writes: timestamps,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    #[expect(clippy::cast_precision_loss, reason = "target sizes fit an f32")]
    let viewport = Viewport {
        x: 0.0,
        y: 0.0,
        width: width as f32,
        height: height as f32,
    };
    renderer.draw(&mut pass, viewport, scaling);
}

/// Draws the picture [`DRAWS`] times into a target of `size` with `scaling`, and returns
/// how long each draw took on the GPU, in milliseconds.
fn time(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &VideoRenderer,
    size: [u32; 2],
    scaling: Scaling,
) -> Result<Vec<f64>, Box<dyn std::error::Error>> {
    let target = target(device, size);
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("draws"),
        ty: wgpu::QueryType::Timestamp,
        count: 2 * DRAWS,
    });
    let bytes = u64::from(2 * DRAWS) * 8;
    let resolved = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("resolved"),
        size: bytes,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: bytes,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    for draw in 0..DRAWS {
        let timestamps = wgpu::RenderPassTimestampWrites {
            query_set: &queries,
            beginning_of_pass_write_index: Some(2 * draw),
            end_of_pass_write_index: Some(2 * draw + 1),
        };
        record(
            &mut encoder,
            &view,
            renderer,
            size,
            scaling,
            Some(timestamps),
        );
    }
    encoder.resolve_query_set(&queries, 0..2 * DRAWS, &resolved, 0);
    encoder.copy_buffer_to_buffer(&resolved, 0, &readback, 0, bytes);
    queue.submit([encoder.finish()]);
    readback.map_async(wgpu::MapMode::Read, .., |_| {});
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let ticks: Vec<u64> = readback
        .get_mapped_range(..)?
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .collect();
    let period = f64::from(queue.get_timestamp_period());
    #[expect(
        clippy::cast_precision_loss,
        reason = "tick counts of a few milliseconds"
    )]
    let times = ticks
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[begin, end]| end.saturating_sub(*begin) as f64 * period / 1e6)
        .collect();
    Ok(times)
}

/// Draws the picture once into a target of `size` with `scaling`, and returns its RGBA
/// pixels in rows.
fn draw(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &VideoRenderer,
    size: [u32; 2],
    scaling: Scaling,
) -> Result<Vec<[u8; 4]>, Box<dyn std::error::Error>> {
    let [width, height] = size;
    let target = target(device, size);
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let padded = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pixels"),
        size: u64::from(padded * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    record(&mut encoder, &view, renderer, size, scaling, None);
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        target.size(),
    );
    queue.submit([encoder.finish()]);
    readback.map_async(wgpu::MapMode::Read, .., |_| {});
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let pixels = readback
        .get_mapped_range(..)?
        .chunks(padded as usize)
        .flat_map(|row| row.as_chunks::<4>().0.iter().take(width as usize).copied())
        .collect();
    Ok(pixels)
}
