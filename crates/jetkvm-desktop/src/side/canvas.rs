//! Draws egui on a window that shows nothing else.

use std::time::Duration;

use winit::dpi::PhysicalSize;

use crate::drawing::FRAME;
use crate::graphics;

/// How long a window that got no texture for an unknown reason waits before it asks again.
const RETRY: Duration = Duration::from_secs(1);

/// What there is to draw on.
pub enum Acquired {
    Texture(wgpu::SurfaceTexture),
    /// The window shows nothing at the moment, and is to be asked `again` after this time.
    NotNow {
        again: Duration,
    },
    Lost,
}

/// Opens a device for such windows.
pub async fn request_device(
    adapter: &wgpu::Adapter,
) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
    let descriptor = wgpu::DeviceDescriptor {
        label: Some("egui windows"),
        // A window draws a few thousand triangles, so memory counts more than speed.
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        // An old GPU with OpenGL has less than the default.
        required_limits: wgpu::Limits::default().or_worse_values_from(&adapter.limits()),
        ..wgpu::DeviceDescriptor::default()
    };
    adapter.request_device(&descriptor).await
}

/// A window's surface and what draws on it.
pub struct Canvas {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: egui_wgpu::Renderer,
}

impl Canvas {
    pub fn create(
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Self {
        let renderer = egui_wgpu::Renderer::new(
            &device,
            config.format,
            egui_wgpu::RendererOptions {
                msaa_samples: 1,
                ..egui_wgpu::RendererOptions::default()
            },
        );
        Self {
            surface,
            device,
            queue,
            config,
            renderer,
        }
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        // A minimized window has no size, and keeps the one it had.
        if let Some(PhysicalSize { width, height }) = graphics::surface_size(&self.device, size)
            && (width, height) != (self.config.width, self.config.height)
        {
            (self.config.width, self.config.height) = (width, height);
            self.surface.configure(&self.device, &self.config);
        }
    }

    pub fn acquire(&mut self) -> Acquired {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => Acquired::Texture(texture),
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                Acquired::NotNow { again: FRAME }
            }
            wgpu::CurrentSurfaceTexture::Lost => Acquired::Lost,
            // The window tells once it is visible again.
            wgpu::CurrentSurfaceTexture::Occluded => Acquired::NotNow {
                again: Duration::MAX,
            },
            // Some systems do not say that the window is covered, and have let this wait for a second.
            other => {
                tracing::trace!(?other, "no texture for the window this time");
                Acquired::NotNow { again: RETRY }
            }
        }
    }

    /// Draws and presents one frame; returns how long egui wants the next to wait.
    pub fn draw(
        &mut self,
        texture: wgpu::SurfaceTexture,
        context: &egui::Context,
        output: egui::FullOutput,
    ) -> Duration {
        let jobs = context.tessellate(output.shapes, output.pixels_per_point);
        let mut textures_delta = output.textures_delta;
        for (id, deltas) in &textures_delta.set {
            for delta in deltas {
                self.renderer
                    .update_texture(&self.device, &self.queue, *id, delta);
            }
        }
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: output.pixels_per_point,
        };
        let target = texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("egui window"),
            });
        let mut commands =
            self.renderer
                .update_buffers(&self.device, &self.queue, &mut encoder, &jobs, &screen);
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("egui window"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            self.renderer.render(&mut pass, &jobs, &screen);
        }
        commands.push(encoder.finish());
        self.queue.submit(commands);
        self.queue.present(texture);
        for id in &textures_delta.free {
            self.renderer.free_texture(id);
        }
        // Every change is applied, which egui requires to be acknowledged.
        textures_delta.clear();
        output
            .viewport_output
            .values()
            .map(|viewport| viewport.repaint_delay)
            .min()
            .unwrap_or(Duration::MAX)
    }
}
