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
pub mod theme;
pub mod view;
mod worker;

use std::sync::Arc;

use color_eyre::eyre;
use parking_lot::Mutex;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId, WindowLevel};

use self::computers::HEADER;
use self::snapshot::Snapshot;
use self::worker::{Artist, Inbox};
use crate::WindowProxy;
use crate::drawing::{Drawing, Gate};
use crate::graphics::{self, Devices, Role};
use crate::native::{self, Facts};

/// What the window is called, also in the menu bar and where the viewer offers it.
pub const TITLE: &str = "Controls";
const SIZE: LogicalSize<f64> = LogicalSize::new(312.0, 834.0 + HEADER as f64);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(312.0, 418.0 + HEADER as f64);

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
    reader: bool,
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
        let (window, access) = devices.egui_window(event_loop, attributes)?;
        let gate = Arc::new(Gate::new(window.inner_size()));
        let inbox = Inbox::new(
            snapshot,
            proxy.clone(),
            window.id(),
            Arc::clone(&gate),
            false,
        );
        let inbox = Arc::new(Mutex::new(Arc::new(inbox)));
        let input = input_of(&window, Facts::default());
        let artist = Artist::new(Arc::clone(&inbox));
        let mut side = Self {
            access,
            drawing: devices.draw(Role::Side, window, gate, artist)?,
            input,
            reader: false,
            inbox,
            is_on_metrics: true,
            facts: Facts::default(),
        };
        side.hand_over_input();
        Ok(side)
    }

    /// Belongs to another viewer from now on, of which it shows `snapshot`, and nothing of the last one.
    pub fn hand_over(&mut self, snapshot: Snapshot, proxy: &WindowProxy) {
        let gate = Arc::clone(&self.drawing.gate);
        let inbox = Inbox::new(snapshot, proxy.clone(), self.id(), gate, self.reader);
        *self.inbox.lock() = Arc::new(inbox);
        self.input = input_of(&self.drawing.window, self.facts);
        self.is_on_metrics = true;
        self.hand_over_input();
    }

    pub fn look_at_metrics(&mut self, is_on_metrics: bool) {
        self.is_on_metrics = is_on_metrics;
    }

    /// Whether the user can see the Metrics tab, as far as the system tells.
    ///
    /// Some do not tell of a window that is hidden, such as Wayland and Windows, and it counts as seen there.
    pub fn shows_metrics(&self) -> bool {
        self.is_on_metrics && !self.facts.is_occluded
    }

    pub fn id(&self) -> WindowId {
        self.drawing.id()
    }

    pub fn show(&self, snapshot: Snapshot) {
        self.inbox.lock().put_snapshot(snapshot);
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
            WindowEvent::Resized(size) => self.drawing.put_size(*size),
            WindowEvent::RedrawRequested if self.drawing.on_redraw() => self.drawing.gate.wake(),
            WindowEvent::Occluded(false) => self.drawing.gate.wake(),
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
                self.reader = event == WindowEvent::InitialTreeRequested;
                self.inbox.lock().read(self.reader);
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
            // The viewer takes the files.
            WindowEvent::RedrawRequested
            | WindowEvent::HoveredFile(_)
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
        self.inbox.lock().put_input(input);
    }
}

/// Returns what translates the input of `window`.
///
/// Its context does no more than that, so the thread that draws, which locks its own for a whole frame, never
/// holds up this one.
fn input_of(window: &Window, facts: Facts) -> egui_winit::State {
    native::egui_input(egui::Context::default(), window, facts, window.theme())
}

/// Whether `key` moves between the window's controls or uses one, such as a menu or the field for a TV's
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
                | NamedKey::ArrowUp
                | NamedKey::ArrowDown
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
