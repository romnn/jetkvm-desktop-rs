//! Draws with wgpu into an offscreen target and reads the result back, for the renderer's
//! tests and benchmarks.
//!
//! [`Gpu::new`] takes the adapter `WGPU_ADAPTER_NAME` names, if any, so a run can pick a
//! CPU adapter such as lavapipe by name.

use std::fs::File;
use std::path::Path;
use std::time::Duration;

/// How long a readback waits for the GPU before it gives up.
const WAIT: Duration = Duration::from_secs(60);

/// What can go wrong on the way to a device or back from it.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The async runtime that waits for the adapter could not start.
    #[error("failed to start the runtime")]
    Runtime(#[from] std::io::Error),
    /// No adapter matches.
    #[error("no GPU adapter")]
    Adapter(#[from] wgpu::RequestAdapterError),
    /// The adapter gives no device with the features asked for.
    #[error("no GPU device")]
    Device(#[from] wgpu::RequestDeviceError),
    /// The GPU did not finish in time, or was lost.
    #[error("the GPU did not finish")]
    Poll(#[from] wgpu::PollError),
    /// The readback buffer did not map.
    #[error("the readback did not map")]
    Map(#[from] wgpu::MapRangeError),
    /// The image file could not be created.
    #[error("failed to create the image file")]
    File(#[source] std::io::Error),
    /// The image could not be written.
    #[error("failed to write the image")]
    Image(#[from] png::EncodingError),
}

/// A device to draw with and its queue.
pub struct Gpu {
    /// What the adapter is: its name, backend and kind.
    pub info: wgpu::AdapterInfo,
    /// The device.
    pub device: wgpu::Device,
    /// The device's queue.
    pub queue: wgpu::Queue,
}

impl Gpu {
    /// Opens a device on the adapter `WGPU_ADAPTER_NAME` names, or else on the default one,
    /// with those of the `wanted` features the adapter has, through the API that `WGPU_BACKEND`
    /// names, such as `gl`.
    ///
    /// # Errors
    ///
    /// Returns an error if no adapter or device is available.
    pub fn new(wanted: wgpu::Features) -> Result<Self, Error> {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = runtime.block_on(wgpu::util::initialize_adapter_from_env_or_default(
            &instance, None,
        ))?;
        let (device, queue) =
            runtime.block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_features: wanted & adapter.features(),
                ..wgpu::DeviceDescriptor::default()
            }))?;
        Ok(Self {
            info: adapter.get_info(),
            device,
            queue,
        })
    }

    /// Submits `encoder`, waits for the GPU to finish it, and returns the bytes of `buffer`,
    /// which `encoder` fills and which maps for reading.
    ///
    /// # Errors
    ///
    /// Returns an error if the GPU does not finish in time or the buffer does not map.
    pub fn read(
        &self,
        encoder: wgpu::CommandEncoder,
        buffer: &wgpu::Buffer,
    ) -> Result<Vec<u8>, Error> {
        let submission = self.queue.submit([encoder.finish()]);
        // A failed mapping shows when the range is taken.
        buffer.map_async(wgpu::MapMode::Read, .., |_| {});
        self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(WAIT),
        })?;
        let bytes = buffer.get_mapped_range(..)?.to_vec();
        buffer.unmap();
        Ok(bytes)
    }
}

/// A texture to draw into, of four bytes per pixel.
pub struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl Target {
    /// Creates a target of `width` by `height` pixels in `format`, which has four bytes per
    /// pixel.
    #[must_use]
    pub fn new(gpu: &Gpu, width: u32, height: u32, format: wgpu::TextureFormat) -> Self {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self { texture, view }
    }

    /// Begins a pass on `encoder` that clears the target to transparent black and draws
    /// into it, timed into `timestamps` when given.
    pub fn pass<'encoder>(
        &self,
        encoder: &'encoder mut wgpu::CommandEncoder,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> wgpu::RenderPass<'encoder> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("offscreen"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timestamps,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }

    /// Copies the target after what `encoder` draws, submits it, and returns the target's
    /// pixels in rows.
    ///
    /// # Errors
    ///
    /// Returns an error if the GPU does not finish in time or the copy does not map.
    pub fn pixels(
        &self,
        gpu: &Gpu,
        mut encoder: wgpu::CommandEncoder,
    ) -> Result<Vec<[u8; 4]>, Error> {
        let wgpu::Extent3d { width, height, .. } = self.texture.size();
        // Rows of a copy start at aligned offsets.
        let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("offscreen readback"),
            size: u64::from(row * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(height),
                },
            },
            self.texture.size(),
        );
        let bytes = gpu.read(encoder, &readback)?;
        Ok(bytes
            .chunks(row as usize)
            .flat_map(|row| row.as_chunks::<4>().0.iter().take(width as usize).copied())
            .collect())
    }

    /// Writes the target's [`pixels`](Self::pixels) after what `encoder` draws, in a format of
    /// red, green, blue and alpha, to `file` as a PNG.
    ///
    /// # Errors
    ///
    /// Returns an error if the pixels cannot be read or the file cannot be written.
    pub fn save(&self, gpu: &Gpu, encoder: wgpu::CommandEncoder, file: &Path) -> Result<(), Error> {
        let wgpu::Extent3d { width, height, .. } = self.texture.size();
        let pixels: Vec<u8> = self
            .pixels(gpu, encoder)?
            .into_iter()
            .flat_map(without_opacity)
            .collect();
        let mut image = png::Encoder::new(File::create(file).map_err(Error::File)?, width, height);
        image.set_color(png::ColorType::Rgba);
        image.set_compression(png::Compression::High);
        Ok(image.write_header()?.write_image_data(&pixels)?)
    }
}

/// Undoes that drawing multiplies the colors by their opacity, which a PNG holds beside them.
fn without_opacity([red, green, blue, alpha]: [u8; 4]) -> [u8; 4] {
    let [red, green, blue] = [red, green, blue].map(|color| {
        let whole = (u32::from(color) * 255 + u32::from(alpha) / 2).checked_div(alpha.into());
        u8::try_from(whole.unwrap_or(0)).unwrap_or(u8::MAX)
    });
    [red, green, blue, alpha]
}
