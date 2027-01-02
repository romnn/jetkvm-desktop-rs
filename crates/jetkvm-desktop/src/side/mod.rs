//! The side window: the stream's metrics, the power controls and the settings, beside the
//! viewer.
//!
//! The thread of the windows owns the window, its input and everything it tells, and hands
//! each to [`worker`], which draws it on a thread of its own.

pub mod canvas;
mod computers;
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
mod sound_calibration;
pub mod theme;
mod tvs;
pub mod view;
mod worker;

use std::sync::Arc;

use color_eyre::eyre;
use parking_lot::Mutex;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId, WindowLevel};

use self::computers::HEADER;
use self::snapshot::Snapshot;
use self::worker::{Artist, Inbox};
use crate::WindowProxy;
use crate::clipboard::LocalClipboard;
use crate::drawing::{Drawing, Gate};
use crate::graphics::{self, Devices, Role};
use crate::native::{self, Facts};
use crate::placement;

/// What the window is called, also in the menu bar and where the viewer offers it.
pub const TITLE: &str = "Controls";
/// The same action is in the side window and in the menu bar.
pub const TVS: &str = "Stream to a TV";
pub const SIZE: LogicalSize<f64> = LogicalSize::new(312.0, 834.0 + HEADER as f64);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(312.0, 418.0 + HEADER as f64);
/// The space between the viewer and the side window.
pub const GAP: f64 = 12.0;

/// The same action appears at the viewer's top edge and in the side window.
pub fn full_screen_label(is_full: bool) -> &'static str {
    if is_full {
        "Exit Full Screen"
    } else {
        "Full Screen"
    }
}

/// The side window, until it is dropped.
pub struct SideWindow {
    access: accesskit_winit::Adapter,
    drawing: Drawing,
    input: egui_winit::State,
    /// What the viewer that has it now shows there.
    inbox: Arc<Mutex<Arc<Inbox>>>,
    /// Whether it has its Metrics tab open, with which it begins.
    is_on_metrics: bool,
    facts: Facts,
}

impl SideWindow {
    /// Opens the window beside that of the `viewer`, which shows `snapshot` until
    /// [`Self::show`] brings a newer one.
    pub fn open(
        event_loop: &ActiveEventLoop,
        devices: &Devices,
        viewer: &Window,
        proxy: &WindowProxy,
        snapshot: Snapshot,
        clipboard: LocalClipboard,
    ) -> eyre::Result<Self> {
        let mut attributes = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(placement::side_window(viewer))
            .with_min_inner_size(LEAST_SIZE)
            // The viewer keeps the keyboard.
            .with_active(false);
        if let Some(position) = beside(viewer) {
            attributes = attributes.with_position(position);
        }
        let (window, access) = devices.egui_window(event_loop, attributes)?;
        let facts = Facts::new(window.inner_size());
        let gate = Arc::new(Gate::new(facts.drawable_size()));
        let inbox = Inbox::new(snapshot, proxy.clone(), window.id(), Arc::clone(&gate));
        let inbox = Arc::new(Mutex::new(Arc::new(inbox)));
        let input = input_of(&window, facts);
        let artist = Artist::new(Arc::clone(&inbox), Some(clipboard));
        let mut side = Self {
            access,
            drawing: devices.draw(Role::Side, window, gate, artist)?,
            input,
            inbox,
            is_on_metrics: true,
            facts,
        };
        side.hand_over_input();
        Ok(side)
    }

    /// Belongs to another viewer from now on, of which it shows `snapshot`, and nothing of the last one.
    pub fn hand_over(&mut self, snapshot: Snapshot, proxy: &WindowProxy) {
        let gate = Arc::clone(&self.drawing.gate);
        let inbox = Inbox::new(snapshot, proxy.clone(), self.id(), gate);
        *self.inbox.lock() = Arc::new(inbox);
        self.input = input_of(&self.drawing.window, self.facts);
        self.is_on_metrics = true;
        self.hand_over_input();
    }

    pub fn look_at_metrics(&mut self, is_on_metrics: bool) {
        self.is_on_metrics = is_on_metrics;
    }

    /// Whether the user can see the Metrics tab, as far as the system tells.
    pub fn shows_metrics(&self) -> bool {
        self.is_on_metrics && self.facts.drawable_size().is_some()
    }

    /// Whether it has the keyboard, as far as the system tells.
    pub fn is_focused(&self) -> bool {
        self.facts.is_focused
    }

    pub fn id(&self) -> WindowId {
        self.drawing.id()
    }

    pub fn show(&self, snapshot: Snapshot) {
        self.inbox.lock().put_snapshot(snapshot);
    }

    /// Opens the panel with the TVs.
    pub fn show_tvs(&self) {
        self.inbox.lock().show_tvs();
    }

    /// Brings the window to the front, for a click in the `viewer` or its menu.
    pub fn focus(&self, viewer: &Window) {
        graphics::bring_to_front(&self.drawing.window, viewer);
    }

    pub fn window(&self) -> &Window {
        &self.drawing.window
    }

    pub fn keep_on_top(&self, on_top: bool) {
        self.drawing.window.set_window_level(if on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });
    }

    /// Takes from `event` what it tells of the window, whoever has that.
    pub fn on_change(&mut self, event: &WindowEvent) {
        self.access.process_event(&self.drawing.window, event);
        self.facts.take(event);
        match event {
            WindowEvent::Resized(_) | WindowEvent::Occluded(_) => self.hand_over_input(),
            WindowEvent::RedrawRequested if self.drawing.on_redraw() => self.drawing.gate.wake(),
            _ => {}
        }
    }

    pub fn on_access(&mut self, event: accesskit_winit::WindowEvent) {
        use accesskit_winit::WindowEvent;
        match event {
            WindowEvent::ActionRequested(request) => {
                self.input
                    .egui_input_mut()
                    .events
                    .push(egui::Event::AccessKitActionRequest(request));
                self.hand_over_input();
            }
            WindowEvent::InitialTreeRequested | WindowEvent::AccessibilityDeactivated => {
                self.inbox
                    .lock()
                    .read(event == WindowEvent::InitialTreeRequested);
            }
        }
    }

    pub fn publish_tree(&mut self) {
        let tree = self.inbox.lock().take_tree();
        if let Some(tree) = tree {
            self.access.update_if_active(|| tree);
        }
    }

    /// Hands `event` to the thread that draws.
    pub fn on_event(&mut self, event: &WindowEvent) {
        self.on_change(event);
        match event {
            WindowEvent::RedrawRequested | WindowEvent::Resized(_) | WindowEvent::Occluded(_) => {
                return;
            }
            // The viewer takes the files.
            WindowEvent::HoveredFile(_)
            | WindowEvent::HoveredFileCancelled
            | WindowEvent::DroppedFile(_) => return,
            WindowEvent::MouseInput { button, .. } if *button != MouseButton::Left => return,
            // A key held down counts once, as a digit of a PIN does.
            WindowEvent::KeyboardInput { event, .. } if event.repeat => return,
            _ => {}
        }
        if self
            .input
            .on_window_event(&self.drawing.window, event)
            .repaint
        {
            self.hand_over_input();
        }
    }

    fn hand_over_input(&mut self) {
        let input = self.input.take_egui_input(&self.drawing.window);
        // The first frame after a resize needs the new layout before the thread wakes.
        self.inbox.lock().put_input(input);
        self.drawing.gate.put_size(self.facts.drawable_size());
    }
}

/// Returns what translates the input of `window`.
///
/// Its context does no more than that, so the thread that draws, which locks its own for a whole frame, never
/// holds up this one.
fn input_of(window: &Window, facts: Facts) -> egui_winit::State {
    let mut input = native::egui_input(egui::Context::default(), window, facts, window.theme());
    // Reading the clipboard here can stall the viewer's event loop.
    input.set_clipboard_shortcuts(false);
    input
}

/// Where the side window stands to the right of the `viewer`, if the platform tells where that
/// is and its screen has the room.
fn beside(viewer: &Window) -> Option<PhysicalPosition<i32>> {
    let scale = viewer.scale_factor();
    let position = viewer.outer_position().ok()?.cast::<f64>();
    let left = position.x + f64::from(viewer.outer_size().width) + GAP * scale;
    let screen = viewer.current_monitor()?;
    let right = f64::from(screen.position().x) + f64::from(screen.size().width);
    (left + SIZE.width * scale <= right).then(|| PhysicalPosition::new(left, position.y).cast())
}
