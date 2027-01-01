//! The threads that draw the windows of egui beside the video.
//!
//! A frame may have to wait for its display, so it is drawn beside the thread of the windows, on a graphics
//! device of its own: neither such a wait nor configuring its surface ever holds up the video.
//! See [ADR 21](../../../adr/0021-a-viewer-and-a-side-window.md).

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use egui::FullOutput;
use parking_lot::{Condvar, Mutex};
use winit::dpi::PhysicalSize;
use winit::window::{Window, WindowId};

use crate::graphics;
use crate::pipeline::NextAttempt;
use crate::side::canvas::{self, Acquired, Canvas};

/// The shortest time between two frames, a little less than one at 60 Hz, so that a display
/// that paces them too never skips one.
pub const FRAME: Duration = Duration::from_millis(14);

/// What decides on the thread what a window shows.
pub trait Artist: Send {
    /// Whether there is anything to draw yet.
    fn is_ready(&self) -> bool {
        true
    }

    /// Returns the next frame.
    fn draw(&mut self) -> Frame;

    /// Updates a screen reader without acquiring a surface texture.
    fn read(&mut self) {}

    /// Hears that the last frame is on the screen.
    fn presented(&mut self) {}

    /// Hears that there was nothing to draw on.
    fn skipped(&mut self) {}
}

pub struct Frame {
    pub context: egui::Context,
    pub output: FullOutput,
}

/// Draws one window after the other, each until it closes, on a thread and a graphics device of its own.
///
/// There is one for each window that is open once at a time, so however often that closes and opens again,
/// at most one waits for a thread that a driver holds up.
pub struct Drawer {
    instance: wgpu::Instance,
    next: Arc<NextAttempt<Job>>,
}

/// A window to draw.
struct Job {
    /// The surface goes before the window.
    target: Target,
    window: Arc<Window>,
    gate: Arc<Gate>,
    artist: Box<dyn Artist>,
}

/// The main thread creates every surface, as macOS requires.
pub struct Target {
    surface: wgpu::Surface<'static>,
    setup: Setup,
}

enum Setup {
    /// The first window keeps the device and configuration that proved the driver.
    Ready(Opened, wgpu::SurfaceConfiguration),
    /// Later windows leave configuration to the drawing thread so the video never waits for it.
    Later(Option<wgpu::Adapter>),
}

/// A drawer keeps its device until it fails because opening another can stall decoding.
struct Opened {
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    lost: Arc<AtomicBool>,
}

/// How drawing a window ends without a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over {
    Closed,
    /// The window lost its surface or the device that draws on it.
    Lost,
}

/// A window that is drawn, until this is dropped.
///
/// The window leaves the screen then, and goes once the thread has let go of its surface.
pub struct Drawing {
    pub window: Arc<Window>,
    pub gate: Arc<Gate>,
}

/// A window whose thread has let go of it: because it was closed, or because it lost its surface, which
/// only a new window gets back, or because of a `failure`.
///
/// The window goes with this, which some systems want on the thread of the windows.
#[derive(Debug)]
pub struct Ended {
    pub window: Arc<Window>,
    pub failure: Option<eyre::Report>,
}

/// What the thread waits for.
pub struct Gate {
    waiting: Mutex<Waiting>,
    changed: Condvar,
}

struct Waiting {
    size: Option<PhysicalSize<u32>>,
    /// Whether the next frame may be presented, which only OpenGL under Wayland withholds.
    permission: Permission,
    /// Whether anything changed since the thread last looked.
    changed: bool,
    reader: bool,
    close: bool,
}

/// Whether the next frame may be presented, where the compositor has to ask for it first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    Granted,
    /// A frame was presented, and winit may have chosen a redraw before that.
    Presented,
    /// The next redraw is one that winit withheld until the compositor asked for another frame.
    Requested,
}

/// What a redraw of the window is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Redraw {
    /// The system wants to see the window again.
    Content,
    /// It was under way already, so the event loop has to ask for another one.
    Again,
    /// It permits the next frame.
    Permission,
}

impl Drawer {
    /// Starts the thread and calls `end` whenever it lets go of a window.
    pub fn begin(
        instance: wgpu::Instance,
        runtime: tokio::runtime::Handle,
        end: impl Fn(Ended) + Send + 'static,
    ) -> eyre::Result<Self> {
        let next = Arc::<NextAttempt<Job>>::default();
        std::thread::Builder::new().name("window".into()).spawn({
            let (next, instance) = (Arc::clone(&next), instance.clone());
            move || {
                let mut device = None;
                while let Some(job) = next.take() {
                    let window = Arc::clone(&job.window);
                    // wgpu panics on some failures, such as a surface it cannot configure.
                    let drawn = std::panic::catch_unwind(AssertUnwindSafe(|| {
                        draw(job, &instance, &mut device, &runtime)
                    }));
                    // Even a panic from a lost device lets a new window try again.
                    let drawn = if device.as_ref().is_some_and(Opened::is_lost) {
                        Ok(Over::Lost)
                    } else {
                        drawn.unwrap_or_else(|_| Err(eyre::eyre!("it crashed")))
                    };
                    if !matches!(drawn, Ok(Over::Closed)) {
                        device = None;
                    }
                    let failure = drawn.wrap_err("drawing a window failed").err();
                    if let Some(err) = &failure {
                        tracing::error!("{err:#}");
                    }
                    end(Ended { window, failure });
                }
            }
        })?;
        Ok(Self { instance, next })
    }

    pub fn target(
        &self,
        window: &Arc<Window>,
        adapter: Option<wgpu::Adapter>,
    ) -> eyre::Result<Target> {
        Ok(Target {
            surface: self.instance.create_surface(Arc::clone(window))?,
            setup: Setup::Later(adapter),
        })
    }

    /// Draws the window once the thread has let go of the one before.
    pub fn draw(
        &self,
        window: Arc<Window>,
        gate: Arc<Gate>,
        target: Target,
        artist: impl Artist + 'static,
    ) -> Drawing {
        self.next.put(Job {
            target,
            window: Arc::clone(&window),
            gate: Arc::clone(&gate),
            artist: Box::new(artist),
        });
        Drawing { window, gate }
    }
}

impl Target {
    pub fn first(
        surface: wgpu::Surface<'static>,
        adapter: wgpu::Adapter,
        size: PhysicalSize<u32>,
        runtime: &tokio::runtime::Handle,
    ) -> eyre::Result<Self> {
        let (opened, config) = Opened::for_window(adapter, &surface, size, runtime)?;
        Ok(Self {
            surface,
            setup: Setup::Ready(opened, config),
        })
    }
}

impl Drop for Drawer {
    fn drop(&mut self) {
        self.next.close();
    }
}

impl Drawing {
    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Takes a redraw of the window, and returns whether that is to show its content again.
    pub fn on_redraw(&self) -> bool {
        let redraw = self.gate.take_redraw();
        if redraw == Redraw::Again {
            self.window.request_redraw();
        }
        redraw == Redraw::Content
    }
}

impl Drop for Drawing {
    fn drop(&mut self) {
        self.window.set_visible(false);
        self.gate.close();
    }
}

impl Gate {
    pub fn new(size: Option<PhysicalSize<u32>>) -> Self {
        Self {
            waiting: Mutex::new(Waiting {
                size,
                permission: Permission::Granted,
                changed: true,
                reader: false,
                close: false,
            }),
            changed: Condvar::new(),
        }
    }

    /// Has the thread draw another frame.
    pub fn wake(&self) {
        self.change(|_| {});
    }

    pub fn put_size(&self, size: Option<PhysicalSize<u32>>) {
        self.change(|waiting| waiting.size = size);
    }

    pub fn set_reader(&self, enabled: bool) {
        self.change(|waiting| waiting.reader = enabled);
    }

    pub fn has_reader(&self) -> bool {
        self.waiting.lock().reader
    }

    /// Ends the thread at its next step.
    fn close(&self) {
        self.change(|waiting| waiting.close = true);
    }

    fn change(&self, change: impl FnOnce(&mut Waiting)) {
        {
            let mut waiting = self.waiting.lock();
            change(&mut waiting);
            waiting.changed = true;
            if waiting.size.is_none() && !waiting.reader && !waiting.close {
                return;
            }
        }
        self.changed.notify_one();
    }

    /// Takes a redraw of the window, which may permit the next frame.
    fn take_redraw(&self) -> Redraw {
        let mut waiting = self.waiting.lock();
        match waiting.permission {
            Permission::Granted => Redraw::Content,
            Permission::Presented => {
                // Winit chooses the next redraw only after this one was handled, and so after the
                // frame callback was registered.
                waiting.permission = Permission::Requested;
                Redraw::Again
            }
            Permission::Requested => {
                waiting.permission = Permission::Granted;
                self.changed.notify_one();
                Redraw::Permission
            }
        }
    }

    /// Withholds the next frame until [`Self::take_redraw`] permits it.
    fn presented(&self) {
        self.waiting.lock().permission = Permission::Presented;
    }

    /// Hidden windows answer a reader only on changes, never on an animation deadline.
    fn wait(&self, patience: Duration, mut read: impl FnMut()) -> Option<PhysicalSize<u32>> {
        let mut waiting = self.waiting.lock();
        self.changed
            .wait_while_for(&mut waiting, |w| !w.changed, patience);
        loop {
            if waiting.close {
                return None;
            }
            if let Some(size) = waiting.size
                && waiting.permission == Permission::Granted
            {
                waiting.changed = false;
                return Some(size);
            }
            if waiting.reader && waiting.changed {
                waiting.changed = false;
                drop(waiting);
                read();
                waiting = self.waiting.lock();
            } else {
                self.changed.wait(&mut waiting);
            }
        }
    }
}

/// Draws a window until it closes or loses its surface or device.
fn draw(
    job: Job,
    instance: &wgpu::Instance,
    opened: &mut Option<Opened>,
    runtime: &tokio::runtime::Handle,
) -> eyre::Result<Over> {
    let Job {
        target: Target { surface, setup },
        window,
        gate,
        mut artist,
    } = job;
    let Some(size) = gate.wait(Duration::ZERO, || artist.read()) else {
        return Ok(Over::Closed);
    };
    let (drawing, config) = match (setup, opened) {
        (Setup::Ready(first, config), slot) => (slot.insert(first), config),
        (Setup::Later(_), Some(device)) => {
            let config = device.configure(&surface, size, runtime)?;
            (device, config)
        }
        (Setup::Later(adapter), slot @ None) => {
            let adapter = match adapter {
                Some(adapter) => adapter,
                None => {
                    graphics::adapter(instance, &surface, wgpu::PowerPreference::LowPower, runtime)?
                }
            };
            let (device, config) = Opened::for_window(adapter, &surface, size, runtime)?;
            (slot.insert(device), config)
        }
    };
    let is_paced = graphics::needs_frame_callbacks(&drawing.adapter, &window);
    let mut canvas = Canvas::create(
        surface,
        config,
        drawing.device.clone(),
        drawing.queue.clone(),
    );
    let mut patience = Duration::ZERO;
    while !drawing.is_lost() {
        let Some(size) = gate.wait(patience, || artist.read()) else {
            return Ok(Over::Closed);
        };
        // Vulkan never takes back an image that was acquired for nothing, and has but a few.
        if !artist.is_ready() {
            patience = Duration::MAX;
            continue;
        }
        let begun = Instant::now();
        canvas.resize(size);
        let texture = match canvas.acquire() {
            Acquired::Texture(texture) => texture,
            Acquired::NotNow { again } => {
                artist.skipped();
                patience = again;
                continue;
            }
            Acquired::Lost => return Ok(Over::Lost),
        };
        let Frame { context, output } = artist.draw();
        if is_paced {
            window.pre_present_notify();
        }
        patience = canvas.draw(texture, &context, output);
        if is_paced {
            gate.presented();
            window.request_redraw();
        }
        artist.presented();
        // Neither the animation nor input may ask for more frames.
        std::thread::sleep(FRAME.saturating_sub(begun.elapsed()));
        // Both count from where this frame began.
        patience = patience.saturating_sub(begun.elapsed());
    }
    Ok(Over::Lost)
}

impl Opened {
    fn for_window(
        adapter: wgpu::Adapter,
        surface: &wgpu::Surface<'_>,
        size: PhysicalSize<u32>,
        runtime: &tokio::runtime::Handle,
    ) -> eyre::Result<(Self, wgpu::SurfaceConfiguration)> {
        let (device, queue) = runtime.block_on(canvas::request_device(&adapter))?;
        // wgpu can report a lost device only here, even when the surface still exists.
        let lost = Arc::new(AtomicBool::new(false));
        device.set_device_lost_callback({
            let lost = Arc::clone(&lost);
            move |_, message| {
                tracing::warn!(%message, "the window lost its graphics device");
                lost.store(true, Ordering::Relaxed);
            }
        });
        let opened = Self {
            adapter,
            device,
            queue,
            lost,
        };
        let config = opened.configure(surface, size, runtime)?;
        Ok((opened, config))
    }

    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    fn configure(
        &self,
        surface: &wgpu::Surface<'_>,
        size: PhysicalSize<u32>,
        runtime: &tokio::runtime::Handle,
    ) -> eyre::Result<wgpu::SurfaceConfiguration> {
        let config =
            graphics::configure(runtime, surface, &self.adapter, &self.device, size, false)?;
        if self.is_lost() {
            eyre::bail!("the graphics device was lost while configuring the window");
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn gate() -> Gate {
        Gate::new(Some(PhysicalSize::new(312, 790)))
    }

    /// A redraw that winit chose before the frame was presented permits no other frame, only the one
    /// that the event loop asked for after it.
    #[gtest]
    fn a_redraw_under_way_permits_no_frame() {
        let gate = gate();
        let permission = || gate.waiting.lock().permission;

        // A redraw that no frame waits for
        expect_that!(gate.take_redraw(), eq(Redraw::Content));
        expect_that!(permission(), eq(Permission::Granted));

        // Under way as the frame was presented
        gate.presented();
        expect_that!(gate.take_redraw(), eq(Redraw::Again));
        expect_that!(permission(), eq(Permission::Requested));

        // Asked for by the event loop
        expect_that!(gate.take_redraw(), eq(Redraw::Permission));
        assert_that!(permission(), eq(Permission::Granted));

        // The next frame has the size the window got meanwhile
        let size = PhysicalSize::new(624, 1580);
        gate.put_size(Some(size));
        expect_that!(gate.wait(Duration::MAX, || {}), some(eq(size)));
        expect_that!(permission(), eq(Permission::Granted));
    }

    /// Even a graph that asks for another frame immediately has to wait for the window.
    #[gtest]
    fn a_hidden_window_waits_for_its_new_size() {
        let gate = Arc::new(gate());
        gate.put_size(None);
        gate.set_reader(true);
        gate.wake();
        let (read, is_read) = std::sync::mpsc::channel();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn({
            let gate = Arc::clone(&gate);
            move || {
                let size = gate.wait(Duration::ZERO, || {
                    read.send(()).ok();
                });
                send.send(size).ok();
            }
        });
        // Only a window that gets no frame answers its reader.
        expect_that!(is_read.recv(), ok(eq(())));
        // Most likely it waits again after this, and would miss a size that wakes nobody.
        std::thread::sleep(Duration::from_millis(30));
        let size = PhysicalSize::new(500, 700);
        gate.put_size(Some(size));
        // The limit ends a wait that misses the size.
        let waited = receive.recv_timeout(Duration::from_secs(10));
        expect_that!(waited, ok(some(eq(size))));
    }

    /// A reader can ask again while the compositor withholds the next frame.
    #[gtest]
    fn reading_a_hidden_window_needs_no_frame() {
        let gate = gate();
        gate.presented();
        gate.put_size(None);
        gate.set_reader(true);
        let mut reads = 0;
        let size = gate.wait(Duration::ZERO, || {
            reads += 1;
            if reads == 1 {
                gate.wake();
            } else {
                gate.close();
            }
        });
        expect_that!(size, none());
        expect_that!(reads, eq(2));
    }

    /// Closing the window ends the thread's wait for either of the two redraws.
    #[gtest]
    fn closing_needs_no_redraw() {
        for permission in [Permission::Presented, Permission::Requested] {
            let gate = gate();
            gate.waiting.lock().permission = permission;
            gate.put_size(None);
            gate.close();
            expect_that!(gate.wait(Duration::MAX, || {}), none());
        }
    }
}
