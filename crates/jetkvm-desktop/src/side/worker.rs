//! The thread that draws the side window.
//!
//! It animates all the time and waits for its display, so it runs beside the thread of the
//! windows, on a graphics device of its own: neither that wait nor configuring its surface
//! ever holds up the video.
//! See [ADR 21](../../../../adr/0021-a-viewer-and-a-side-window.md).

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::RawInput;
use parking_lot::{Condvar, Mutex};
use winit::dpi::PhysicalSize;
use winit::event_loop::EventLoopProxy;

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
pub struct Inbox {
    waiting: Mutex<Waiting>,
    changed: Condvar,
}

struct Waiting {
    snapshot: Arc<Snapshot>,
    size: PhysicalSize<u32>,
    input: RawInput,
    /// Whether anything changed since the thread last looked.
    changed: bool,
    close: bool,
}

impl Inbox {
    pub fn new(snapshot: Snapshot, size: PhysicalSize<u32>) -> Self {
        Self {
            waiting: Mutex::new(Waiting {
                snapshot: Arc::new(snapshot),
                size,
                input: RawInput::default(),
                changed: true,
                close: false,
            }),
            changed: Condvar::new(),
        }
    }

    pub fn put_snapshot(&self, snapshot: Snapshot) {
        self.change(|waiting| waiting.snapshot = Arc::new(snapshot));
    }

    pub fn put_size(&self, size: PhysicalSize<u32>) {
        self.change(|waiting| waiting.size = size);
    }

    pub fn put_input(&self, newer: RawInput) {
        self.change(|waiting| {
            waiting.input.append(newer);
            drop_stale_moves(&mut waiting.input.events);
        });
    }

    /// Ends the thread at its next step.
    pub fn close(&self) {
        self.change(|waiting| waiting.close = true);
    }

    fn change(&self, change: impl FnOnce(&mut Waiting)) {
        {
            let mut waiting = self.waiting.lock();
            change(&mut waiting);
            waiting.changed = true;
        }
        self.changed.notify_one();
    }

    /// Waits until something changes or `patience` has passed; returns the window's size, or
    /// `None` once the thread shall end.
    fn wait(&self, patience: Duration) -> Option<PhysicalSize<u32>> {
        let mut waiting = self.waiting.lock();
        if !waiting.changed {
            // An endless wait has no deadline to compute.
            match Instant::now().checked_add(patience) {
                Some(deadline) => {
                    self.changed.wait_until(&mut waiting, deadline);
                }
                None => self.changed.wait(&mut waiting),
            }
        }
        waiting.changed = false;
        (!waiting.close).then_some(waiting.size)
    }

    /// Takes the input since the last frame, with the snapshot to show.
    fn take(&self) -> (Arc<Snapshot>, RawInput) {
        let mut waiting = self.waiting.lock();
        (Arc::clone(&waiting.snapshot), waiting.input.take())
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

/// What the thread needs to draw a window.
pub struct Worker {
    pub inbox: Arc<Inbox>,
    pub surface: wgpu::Surface<'static>,
    pub adapter: wgpu::Adapter,
    pub runtime: tokio::runtime::Handle,
    pub proxy: EventLoopProxy<UserEvent>,
}

impl Worker {
    /// Starts the thread, which says with [`UserEvent::SideEnded`] that it has let go of the
    /// window's surface.
    pub fn spawn(self) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("side window".into())
            .spawn(move || {
                let proxy = self.proxy.clone();
                // wgpu panics on some failures, such as a surface it cannot configure.
                let drawn = std::panic::catch_unwind(AssertUnwindSafe(|| self.run()));
                let failed = match drawn {
                    Ok(Ok(())) => false,
                    Ok(Err(err)) => {
                        tracing::error!(%err, "drawing the side window failed");
                        true
                    }
                    Err(_) => true,
                };
                if proxy.send_event(UserEvent::SideEnded { failed }).is_err() {
                    tracing::debug!("the side window ended after the event loop");
                }
            })?;
        Ok(())
    }

    /// Draws until the window closes or loses its surface, which only a new window gets back.
    fn run(self) -> eyre::Result<()> {
        let Self {
            inbox,
            surface,
            adapter,
            runtime,
            proxy,
        } = self;
        let Some(size) = inbox.wait(Duration::ZERO) else {
            return Ok(());
        };
        let mut canvas = Canvas::create(surface, &adapter, size, &runtime)?;
        let context = egui::Context::default();
        context.set_fonts(theme::fonts());
        let started = Instant::now();
        let mut view = View::new();
        let mut patience = Duration::ZERO;
        while let Some(size) = inbox.wait(patience) {
            canvas.resize(size);
            // Waiting for the display here is what paces the animation.
            let texture = match canvas.acquire() {
                Acquired::Texture(texture) => texture,
                Acquired::NotNow => {
                    patience = RETRY;
                    continue;
                }
                Acquired::Lost => return Ok(()),
            };
            let (snapshot, mut input) = inbox.take();
            input.time = Some(started.elapsed().as_secs_f64());
            let mut actions = Vec::new();
            let output = context.run_ui(input, |ui| {
                actions = view.show(ui, &snapshot, Instant::now());
            });
            patience = canvas.draw(texture, &context, output);
            for action in actions {
                if proxy.send_event(UserEvent::Side(action)).is_err() {
                    return Ok(());
                }
            }
        }
        Ok(())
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
    use super::super::preview;
    use super::*;
    use egui::{Event, Modifiers, PointerButton, pos2};
    use googletest::prelude::*;

    fn inbox() -> Inbox {
        Inbox::new(
            preview::snapshot(preview::State::Normal, Instant::now()),
            PhysicalSize::new(312, 790),
        )
    }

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
        let inbox = inbox();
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
        let (_, input) = inbox.take();
        expect_that!(
            input.events,
            eq(&vec![moved(2.0), press(true), press(false), moved(4.0)])
        );
        let (_, input) = inbox.take();
        expect_that!(input.events, is_empty());
    }

    /// A window that stopped drawing forgets the input that piled up, rather than click on
    /// something else once it draws again.
    #[gtest]
    fn input_that_piled_up_is_forgotten() {
        let inbox = inbox();
        for index in 0..=MAX_EVENTS {
            inbox.put_input(RawInput {
                events: vec![press(index % 2 == 0)],
                ..RawInput::default()
            });
        }
        let (_, input) = inbox.take();
        expect_that!(input.events, elements_are![eq(&Event::PointerGone)]);
    }
}
