//! The thread that draws the side window.
//!
//! It animates all the time and waits for its display, so it runs beside the thread of the
//! windows, on a graphics device of its own: neither that wait nor configuring its surface
//! ever holds up the video.
//! See [ADR 21](../../../../adr/0021-a-viewer-and-a-side-window.md).

use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::RawInput;
use parking_lot::{Condvar, Mutex};
use winit::dpi::PhysicalSize;
use winit::event_loop::EventLoopProxy;
use winit::window::WindowId;

use super::snapshot::Snapshot;
use super::theme;
use super::view::View;
use crate::UserEvent;

/// How long a frame that found nothing to draw on, as while the window is covered, waits
/// before it tries again.
const RETRY: Duration = Duration::from_millis(100);

/// The input events that may wait for the thread; past them the window forgets what was
/// going on in it rather than replay it late.
const MAX_EVENTS: usize = 512;

/// What waits for the drawing thread: the newest snapshot and size, and the input since its
/// last frame.
#[derive(Default)]
pub struct Inbox {
    waiting: Mutex<Waiting>,
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    snapshot: Option<Snapshot>,
    size: Option<PhysicalSize<u32>>,
    input: Option<RawInput>,
    close: bool,
}

impl Inbox {
    pub fn put_snapshot(&self, snapshot: Snapshot) {
        self.waiting.lock().snapshot = Some(snapshot);
        self.changed.notify_one();
    }

    pub fn put_size(&self, size: PhysicalSize<u32>) {
        self.waiting.lock().size = Some(size);
        self.changed.notify_one();
    }

    pub fn put_input(&self, newer: RawInput) {
        {
            let mut waiting = self.waiting.lock();
            let input = waiting.input.get_or_insert_default();
            input.append(newer);
            drop_stale_moves(&mut input.events);
        }
        self.changed.notify_one();
    }

    /// Ends the thread at its next step.
    pub fn close(&self) {
        self.waiting.lock().close = true;
        self.changed.notify_one();
    }

    /// Takes what waits, once something does or `patience` has passed.
    fn take(&self, patience: Duration) -> Waiting {
        let mut waiting = self.waiting.lock();
        let idle = waiting.snapshot.is_none()
            && waiting.size.is_none()
            && waiting.input.is_none()
            && !waiting.close;
        if idle && !patience.is_zero() {
            // An endless wait has no deadline to compute.
            match Instant::now().checked_add(patience) {
                Some(deadline) => {
                    self.changed.wait_until(&mut waiting, deadline);
                }
                None => self.changed.wait(&mut waiting),
            }
        }
        std::mem::take(&mut *waiting)
    }
}

/// Keeps only the last of the pointer moves in a row, and past [`MAX_EVENTS`] nothing but the
/// pointer having left, so no press is replayed without its release.
fn drop_stale_moves(events: &mut Vec<egui::Event>) {
    events.dedup_by(|later, earlier| {
        let moves = matches!(
            (&*later, &*earlier),
            (egui::Event::PointerMoved(_), egui::Event::PointerMoved(_))
        );
        if moves {
            std::mem::swap(later, earlier);
        }
        moves
    });
    if events.len() > MAX_EVENTS {
        events.clear();
        events.push(egui::Event::PointerGone);
    }
}

/// How the thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// It was told to, or could not draw at all.
    Closed,
    /// The surface was lost, which only a new window gets back.
    SurfaceLost,
}

/// What the thread needs to draw a window.
pub struct Worker {
    pub inbox: Arc<Inbox>,
    pub surface: wgpu::Surface<'static>,
    pub adapter: wgpu::Adapter,
    pub size: PhysicalSize<u32>,
    pub runtime: tokio::runtime::Handle,
    pub proxy: EventLoopProxy<UserEvent>,
    /// Names the window as the thread reports its end.
    pub window: WindowId,
}

impl Worker {
    /// Starts the thread, which reports its end as [`UserEvent::SideEnded`] and holds `alive`
    /// until it has let go of the window.
    pub fn spawn(self, alive: Sender<()>) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("side window".into())
            .spawn(move || {
                let proxy = self.proxy.clone();
                let window = self.window;
                let ended = self.run().unwrap_or_else(|err| {
                    tracing::error!(%err, "drawing the side window failed");
                    Ended::Closed
                });
                // By now the surface is gone, so the window may go too.
                // ast-grep-ignore: no-explicit-drop
                drop(alive);
                if proxy
                    .send_event(UserEvent::SideEnded { window, ended })
                    .is_err()
                {
                    tracing::debug!("the side window ended after the event loop");
                }
            })?;
        Ok(())
    }

    fn run(self) -> eyre::Result<Ended> {
        let Self {
            inbox,
            surface,
            adapter,
            size,
            runtime,
            proxy,
            window: _,
        } = self;
        let mut canvas = Canvas::create(surface, &adapter, size, &runtime)?;
        let context = egui::Context::default();
        context.set_fonts(theme::fonts());
        let started = Instant::now();
        let mut view = View::new();
        let mut snapshot: Option<Snapshot> = None;
        let mut input = RawInput::default();
        let mut patience = Duration::ZERO;
        loop {
            let waiting = inbox.take(patience);
            if waiting.close {
                return Ok(Ended::Closed);
            }
            if let Some(size) = waiting.size {
                canvas.resize(size);
            }
            if let Some(newer) = waiting.input {
                input.append(newer);
            }
            snapshot = waiting.snapshot.or(snapshot);
            let Some(snapshot) = &snapshot else {
                patience = Duration::MAX;
                continue;
            };
            // Waiting for the display here is what paces the animation.
            let texture = match canvas.acquire() {
                Acquired::Texture(texture) => texture,
                Acquired::NotNow => {
                    patience = RETRY;
                    continue;
                }
                Acquired::Lost => return Ok(Ended::SurfaceLost),
            };
            input.time = Some(started.elapsed().as_secs_f64());
            let events = std::mem::take(&mut input.events);
            let frame_input = RawInput {
                events,
                ..input.clone()
            };
            let mut actions = Vec::new();
            let output = context.run_ui(frame_input, |ui| {
                actions = view.show(ui, snapshot, Instant::now());
            });
            patience = canvas.draw(texture, &context, output);
            for action in actions {
                if proxy.send_event(UserEvent::Side(action)).is_err() {
                    return Ok(Ended::Closed);
                }
            }
        }
    }
}

enum Acquired {
    Texture(wgpu::SurfaceTexture),
    /// The window shows nothing at the moment.
    NotNow,
    Lost,
}

/// The surface and what draws on it.
struct Canvas {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: egui_wgpu::Renderer,
}

impl Canvas {
    fn create(
        surface: wgpu::Surface<'static>,
        adapter: &wgpu::Adapter,
        size: PhysicalSize<u32>,
        runtime: &tokio::runtime::Handle,
    ) -> eyre::Result<Self> {
        let (device, queue) =
            runtime.block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("side window"),
                // The window draws a few thousand triangles, so memory counts more than speed.
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..wgpu::DeviceDescriptor::default()
            }))?;
        let capabilities = surface.get_capabilities(adapter);
        // egui blends in gamma space, which a surface that encodes again would undo.
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(|format| !format.is_srgb())
            .or_else(|| capabilities.formats.first().copied())
            .ok_or_else(|| eyre::eyre!("the surface supports no format"))?;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: Vec::new(),
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&device, &config);
        let renderer = egui_wgpu::Renderer::new(
            &device,
            format,
            egui_wgpu::RendererOptions {
                msaa_samples: 1,
                ..egui_wgpu::RendererOptions::default()
            },
        );
        Ok(Self {
            surface,
            device,
            queue,
            config,
            renderer,
        })
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        let most = self.device.limits().max_texture_dimension_2d;
        let (width, height) = (size.width.min(most), size.height.min(most));
        // A minimized window has no size, and keeps the one it had.
        if width > 0 && height > 0 && (width, height) != (self.config.width, self.config.height) {
            (self.config.width, self.config.height) = (width, height);
            self.surface.configure(&self.device, &self.config);
        }
    }

    fn acquire(&mut self) -> Acquired {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => Acquired::Texture(texture),
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                Acquired::NotNow
            }
            wgpu::CurrentSurfaceTexture::Lost => Acquired::Lost,
            other => {
                tracing::trace!(?other, "no side window texture this time");
                Acquired::NotNow
            }
        }
    }

    /// Draws and presents one frame; returns how long egui wants the next to wait.
    fn draw(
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
                label: Some("side window"),
            });
        let mut commands =
            self.renderer
                .update_buffers(&self.device, &self.queue, &mut encoder, &jobs, &screen);
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("side window"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, pos2};
    use googletest::prelude::*;

    fn press(pressed: bool) -> Event {
        Event::PointerButton {
            pos: pos2(1.0, 1.0),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    /// Moves in a row collapse into the newest one, and a click between them keeps its place.
    #[gtest]
    fn only_the_newest_move_waits() {
        let inbox = Inbox::default();
        let moved = |x| Event::PointerMoved(pos2(x, 0.0));
        for event in [
            moved(1.0),
            moved(2.0),
            press(true),
            press(false),
            moved(3.0),
            moved(4.0),
        ] {
            inbox.put_input(RawInput {
                events: vec![event],
                ..RawInput::default()
            });
        }
        let events = inbox.take(Duration::ZERO).input.map(|input| input.events);
        expect_that!(
            events,
            some(eq(&vec![moved(2.0), press(true), press(false), moved(4.0)]))
        );
        expect_that!(inbox.take(Duration::ZERO).input.is_none(), eq(true));
    }

    /// A window that stopped drawing forgets the input that piled up, rather than click on
    /// something else once it draws again.
    #[gtest]
    fn input_that_piled_up_is_forgotten() {
        let inbox = Inbox::default();
        for index in 0..=MAX_EVENTS {
            inbox.put_input(RawInput {
                events: vec![press(index % 2 == 0)],
                ..RawInput::default()
            });
        }
        let events = inbox.take(Duration::ZERO).input.map(|input| input.events);
        expect_that!(events, some(elements_are![eq(&Event::PointerGone)]));
    }
}
