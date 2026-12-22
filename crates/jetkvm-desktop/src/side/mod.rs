//! The side window: the stream's metrics, the power controls and the settings, beside the
//! viewer.
//!
//! The thread of the windows owns the window, its input and everything it tells, and hands
//! each to the thread of [`worker`], which draws it.

mod counter;
mod graph;
pub mod history;
mod metrics;
mod power;
#[cfg(test)]
mod preview;
mod settings;
pub mod snapshot;
pub mod theme;
mod view;
mod worker;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use color_eyre::eyre;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::window::{UserAttentionType, Window, WindowId, WindowLevel};

use self::snapshot::Snapshot;
pub use self::worker::Ended;
use self::worker::{Inbox, Worker};
use crate::UserEvent;

const SIZE: LogicalSize<f64> = LogicalSize::new(312.0, 790.0);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(312.0, 420.0);

/// How long quitting waits for the thread that draws, which its display may hold up for about
/// a second.
const FINISH_TIMEOUT: Duration = Duration::from_secs(2);

/// What the side window is drawn with, shared with the viewer.
pub struct Graphics<'a> {
    pub instance: &'a wgpu::Instance,
    pub adapter: &'a wgpu::Adapter,
}

/// The side window while it is open.
pub struct SideWindow {
    window: Arc<Window>,
    input: egui_winit::State,
    inbox: Arc<Inbox>,
    /// Disconnects once the thread that draws has let go of the window.
    running: Receiver<()>,
}

impl SideWindow {
    /// Opens the window, which shows `snapshot` until [`Self::show`] brings a newer one.
    pub fn open(
        event_loop: &ActiveEventLoop,
        graphics: &Graphics<'_>,
        runtime: &tokio::runtime::Handle,
        proxy: &EventLoopProxy<UserEvent>,
        viewer: &Window,
        snapshot: Snapshot,
    ) -> eyre::Result<Self> {
        let mut attributes = Window::default_attributes()
            .with_title("JetKVM Statistics")
            .with_inner_size(SIZE)
            .with_min_inner_size(LEAST_SIZE)
            // The viewer keeps the keyboard.
            .with_active(false);
        if let Some(position) = beside(viewer) {
            attributes = attributes.with_position(position);
        }
        let window = Arc::new(event_loop.create_window(attributes)?);
        // Its context only translates input, so the thread that draws, which locks its own
        // for a whole frame, never holds up this one.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "display scale factors are small numbers"
        )]
        let input = egui_winit::State::new(
            egui::Context::default(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );
        let inbox = Arc::new(Inbox::default());
        inbox.put_snapshot(snapshot);
        let (alive, running) = std::sync::mpsc::channel();
        // The surface is created here, as macOS allows it on the main thread only.
        Worker {
            inbox: Arc::clone(&inbox),
            surface: graphics.instance.create_surface(Arc::clone(&window))?,
            adapter: graphics.adapter.clone(),
            size: window.inner_size(),
            runtime: runtime.clone(),
            proxy: proxy.clone(),
            window: window.id(),
        }
        .spawn(alive)?;
        let mut side = Self {
            window,
            input,
            inbox,
            running,
        };
        side.hand_over_input();
        Ok(side)
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    pub fn show(&self, snapshot: Snapshot) {
        self.inbox.put_snapshot(snapshot);
    }

    pub fn focus(&self) {
        self.window.set_minimized(false);
        self.window.focus_window();
        // Wayland lets no app take the focus, so there this points the user at the window.
        self.window
            .request_user_attention(Some(UserAttentionType::Informational));
    }

    pub fn keep_on_top(&self, on_top: bool) {
        self.window.set_window_level(if on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });
    }

    /// Takes the window off the screen; [`UserEvent::SideEnded`] says when it can be dropped.
    pub fn close(&self) {
        self.window.set_visible(false);
        self.inbox.close();
    }

    /// Closes the window for good and waits until its thread has let go of it, as the app quits.
    pub fn finish(self) {
        self.inbox.close();
        if self.running.recv_timeout(FINISH_TIMEOUT) == Err(RecvTimeoutError::Timeout) {
            tracing::warn!("the side window still waits for its display");
        }
    }

    /// Hands `event` to the thread that draws.
    pub fn on_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::Resized(size) => self.inbox.put_size(*size),
            // The thread that draws asks for no redraws.
            WindowEvent::RedrawRequested => return,
            _ => {}
        }
        if self.input.on_window_event(&self.window, event).repaint {
            self.hand_over_input();
        }
    }

    fn hand_over_input(&mut self) {
        self.inbox
            .put_input(self.input.take_egui_input(&self.window));
    }
}

/// Where the side window stands to the right of the `viewer`, if the platform tells where that
/// is and its screen has the room.
fn beside(viewer: &Window) -> Option<PhysicalPosition<i32>> {
    const GAP: f64 = 12.0;
    let scale = viewer.scale_factor();
    let position = viewer.outer_position().ok()?.cast::<f64>();
    let left = position.x + f64::from(viewer.outer_size().width) + GAP * scale;
    let screen = viewer.current_monitor()?;
    let right = f64::from(screen.position().x) + f64::from(screen.size().width);
    (left + SIZE.width * scale <= right).then(|| PhysicalPosition::new(left, position.y).cast())
}
