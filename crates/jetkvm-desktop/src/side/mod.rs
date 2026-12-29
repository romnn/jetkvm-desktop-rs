//! The side window: the stream's metrics, the power controls and the settings, beside the
//! viewer.
//!
//! The thread of the windows owns the window, its input and everything it tells, and hands
//! each to the thread of [`worker`], which draws it.

pub mod canvas;
mod counter;
mod diagram;
mod graph;
#[cfg(test)]
pub mod hero;
pub mod history;
mod metrics;
pub mod path;
mod power;
#[cfg(test)]
pub mod preview;
mod settings;
pub mod snapshot;
pub mod theme;
pub mod view;
mod worker;

use std::sync::Arc;

use color_eyre::eyre;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{UserAttentionType, Window, WindowId, WindowLevel};

use self::snapshot::Snapshot;
use self::worker::{Inbox, Worker};
use crate::{UserEvent, graphics};

const TITLE: &str = concat!(env!("CARGO_PKG_NAME"), " Statistics");
const SIZE: LogicalSize<f64> = LogicalSize::new(312.0, 834.0);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(312.0, 418.0);

/// What the viewer is drawn with, which the side window shares unless it is OpenGL.
pub struct Graphics<'a> {
    pub instance: &'a wgpu::Instance,
    pub adapter: &'a wgpu::Adapter,
}

/// Where the one side window there is at a time stands.
#[derive(Default)]
pub enum Side {
    #[default]
    Closed,
    Open(SideWindow),
    /// Its thread has not let go of its surface yet.
    Closing {
        side: SideWindow,
        next: Next,
    },
}

/// What follows once a closing side window is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Nothing,
    Open,
    Quit,
}

/// The side window, from opening it until its thread has let go of its surface.
pub struct SideWindow {
    window: Arc<Window>,
    input: egui_winit::State,
    inbox: Arc<Inbox>,
    /// Whether it has its Metrics tab open, with which it begins.
    is_on_metrics: bool,
    /// Whether nothing of it is on the screen, where the platform says so.
    is_occluded: bool,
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
            .with_title(TITLE)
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
        let inbox = Arc::new(Inbox::new(snapshot, window.inner_size()));
        // The surface is created here, as macOS allows it on the main thread only.
        let (surface, adapter) = if graphics.adapter.get_info().backend == wgpu::Backend::Gl {
            let instance = graphics::opengl(event_loop.owned_display_handle());
            let surface = instance.create_surface(Arc::clone(&window))?;
            let options = wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..wgpu::RequestAdapterOptions::default()
            };
            let adapter = runtime.block_on(instance.request_adapter(&options))?;
            (surface, adapter)
        } else {
            let surface = graphics.instance.create_surface(Arc::clone(&window))?;
            (surface, graphics.adapter.clone())
        };
        Worker {
            inbox: Arc::clone(&inbox),
            redraws: graphics::needs_frame_callbacks(&adapter, &window)
                .then(|| Arc::clone(&window)),
            surface,
            adapter,
            runtime: runtime.clone(),
            proxy: proxy.clone(),
        }
        .spawn()?;
        let mut side = Self {
            window,
            input,
            inbox,
            is_on_metrics: true,
            is_occluded: false,
        };
        side.hand_over_input();
        Ok(side)
    }

    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    pub fn look_at_metrics(&mut self, is_on_metrics: bool) {
        self.is_on_metrics = is_on_metrics;
    }

    /// Whether the user can see the Metrics tab, as far as the system tells.
    ///
    /// Some do not tell of a window that is hidden, such as Wayland and Windows, and it counts as seen there.
    pub fn shows_metrics(&self) -> bool {
        self.is_on_metrics && !self.is_occluded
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

    /// Hands `event` to the thread that draws.
    pub fn on_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::Resized(size) => self.inbox.put_size(*size),
            WindowEvent::Occluded(is_occluded) => self.is_occluded = *is_occluded,
            WindowEvent::RedrawRequested => {
                if self.inbox.take_redraw() {
                    self.window.request_redraw();
                }
                return;
            }
            // The viewer takes the files.
            WindowEvent::HoveredFile(_)
            | WindowEvent::HoveredFileCancelled
            | WindowEvent::DroppedFile(_) => return,
            // The window has no use for the other buttons and keys, some of which make
            // egui-winit wait for the clipboard to paste it.
            WindowEvent::MouseInput { button, .. } if *button != MouseButton::Left => return,
            // A key held down counts once, as a digit of a PIN does.
            WindowEvent::KeyboardInput { event, .. }
                if event.repeat || !operates(&event.logical_key) =>
            {
                return;
            }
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

/// Whether `key` moves between the window's controls or uses one, such as the field for a TV's
/// PIN.
fn operates(key: &Key) -> bool {
    match key {
        Key::Named(key) => matches!(
            key,
            NamedKey::Tab
                | NamedKey::Enter
                | NamedKey::Space
                | NamedKey::Escape
                | NamedKey::Backspace
        ),
        Key::Character(text) => text.chars().all(|character| character.is_ascii_digit()),
        Key::Unidentified(_) | Key::Dead(_) => false,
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
