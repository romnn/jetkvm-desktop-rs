//! The window that asks which computer to connect to, and before that for the password of this viewer.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use color_eyre::eyre;
use egui::{FullOutput, Key, Ui};
use parking_lot::Mutex;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

use crate::app::after;
use crate::clipboard::{Fields, LocalClipboard};
use crate::drawing::{Artist, Drawing, FRAME, Frame, Gate};
use crate::graphics::{Devices, Role};
use crate::native::{self, Facts};
use crate::side::theme;
use crate::{WindowProxy, placement};

const SIZE: LogicalSize<f64> = LogicalSize::new(340.0, 480.0);
const LEAST_SIZE: LogicalSize<f64> = LogicalSize::new(300.0, 340.0);

/// The window while it is open, which leaves the screen when this is dropped.
pub struct AskingWindow {
    access: accesskit_winit::Adapter,
    reader: bool,
    drawing: Drawing,
    fields: Fields,
    painted: Arc<Mutex<Option<Painted>>>,
    facts: Facts,
    /// When it has to be drawn again without anything happening before, if ever.
    redraw_at: Option<Instant>,
}

/// What the user pressed in a window that was drawn.
pub struct Drawn {
    /// Whether that closes any window.
    pub closes: bool,
    pub escaped: bool,
}

/// The list can close before its drawing thread presents the report.
#[derive(Debug)]
pub struct Report {
    text: String,
    shown: AtomicBool,
}

impl Report {
    pub fn new(text: String) -> Self {
        Self {
            text,
            shown: AtomicBool::new(false),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_shown(&self) -> bool {
        self.shown.load(Ordering::Relaxed)
    }

    pub fn unseen(&self) -> Option<String> {
        (!self.is_shown()).then(|| self.text.clone())
    }
}

/// The newest shapes and the report they contain, if any.
#[derive(Default)]
struct Painted {
    output: FullOutput,
    report: Option<Arc<Report>>,
}

impl Drop for Painted {
    fn drop(&mut self) {
        // egui requires that whoever leaves changes undone says so.
        self.output.textures_delta.clear();
    }
}

/// Draws what is [`Painted`].
struct Painter {
    context: egui::Context,
    painted: Arc<Mutex<Option<Painted>>>,
    drawn: Option<Arc<Report>>,
}

impl Artist for Painter {
    fn is_ready(&self) -> bool {
        self.painted.lock().is_some()
    }

    fn draw(&mut self) -> Frame {
        let mut painted = self.painted.lock();
        let Painted { output, report } = painted.get_or_insert_default();
        self.drawn = report.take();
        Frame {
            context: self.context.clone(),
            // The shapes stay for a frame that only the system wants, as after a change of the size.
            output: FullOutput {
                textures_delta: std::mem::take(&mut output.textures_delta),
                shapes: output.shapes.clone(),
                pixels_per_point: output.pixels_per_point,
                ..FullOutput::default()
            },
        }
    }

    fn presented(&mut self) {
        if let Some(report) = self.drawn.take() {
            report.shown.store(true, Ordering::Relaxed);
        }
    }
}

impl AskingWindow {
    pub fn open(
        event_loop: &ActiveEventLoop,
        devices: &Devices,
        title: &str,
    ) -> eyre::Result<Self> {
        let attributes = Window::default_attributes()
            .with_title(title)
            .with_min_inner_size(LEAST_SIZE);
        let attributes = placement::center(event_loop, attributes, SIZE);
        let (window, access) = devices.egui_window(event_loop, attributes)?;
        let context = egui::Context::default();
        theme::dress(&context);
        let facts = Facts::new(window.inner_size());
        let input = native::egui_input(context.clone(), &window, facts, window.theme());
        let painted = Arc::default();
        let artist = Painter {
            context,
            painted: Arc::clone(&painted),
            drawn: None,
        };
        let gate = Arc::new(Gate::new(facts.drawable_size()));
        Ok(Self {
            access,
            reader: false,
            drawing: devices.draw(Role::List, window, gate, artist)?,
            fields: Fields::new(input),
            painted,
            facts,
            redraw_at: Some(Instant::now()),
        })
    }

    /// Whether it has this `id`.
    pub fn is(&self, id: WindowId) -> bool {
        self.drawing.id() == id
    }

    /// Brings it to the front, whose field takes what the user types.
    pub fn focus(&self) {
        self.drawing.window.set_minimized(false);
        self.drawing.window.focus_window();
    }

    /// Has it drawn once all that has happened by now is taken in.
    pub fn redraw(&mut self) {
        self.redraw_at = Some(Instant::now());
    }

    /// Returns when it has to be drawn again without anything happening before, if ever.
    pub fn redraw_at(&self) -> Option<Instant> {
        self.redraw_at
    }

    pub fn on_access(&mut self, event: accesskit_winit::WindowEvent) {
        use accesskit_winit::WindowEvent;
        match event {
            WindowEvent::InitialTreeRequested => {
                self.reader = true;
                self.fields.input.egui_ctx().enable_accesskit();
            }
            WindowEvent::AccessibilityDeactivated => {
                self.reader = false;
                self.fields.input.egui_ctx().disable_accesskit();
            }
            WindowEvent::ActionRequested(request) => self
                .fields
                .input
                .egui_input_mut()
                .events
                .push(egui::Event::AccessKitActionRequest(request)),
        }
        self.redraw();
    }

    /// Takes an event of the window, after which `proxy` tells it to draw what is pasted.
    pub fn on_event(
        &mut self,
        clipboard: &LocalClipboard,
        event: &WindowEvent,
        proxy: &WindowProxy,
    ) {
        self.access.process_event(&self.drawing.window, event);
        self.facts.take(event);
        let mut redraws = false;
        match event {
            WindowEvent::RedrawRequested => redraws = self.drawing.on_redraw(),
            WindowEvent::Resized(_) | WindowEvent::Occluded(_) => {
                // Only a fresh layout can wake the drawing thread after the window returns.
                if self.facts.drawable_size().is_none() {
                    self.drawing.gate.put_size(None);
                } else {
                    redraws = true;
                }
            }
            _ => {}
        }
        // egui answers every redraw with a request for the next.
        if !matches!(event, WindowEvent::RedrawRequested) {
            let window = &self.drawing.window;
            redraws |= self.fields.on_event(clipboard, window, event, proxy);
        }
        if redraws {
            self.redraw();
        }
    }

    /// Draws what `show` does, with the `report` in it if there is one, unless that is not due.
    pub fn draw_if_due(
        &mut self,
        clipboard: &LocalClipboard,
        report: Option<Arc<Report>>,
        show: impl FnMut(&mut Ui),
    ) -> Option<Drawn> {
        self.redraw_at.take_if(|due| *due <= Instant::now())?;
        if !self.reader && self.facts.drawable_size().is_none() {
            return None;
        }
        let window = &self.drawing.window;
        let input = self.fields.take(window);
        let context = self.fields.input.egui_ctx().clone();
        // egui may run it more than once for a frame.
        let mut output = context.run_ui(input, show);
        clipboard.copy_field(&mut output.platform_output);
        let mut platform = std::mem::take(&mut output.platform_output);
        if let Some(tree) = platform.accesskit_update.take() {
            self.access.update_if_active(|| tree);
        }
        self.fields.input.handle_platform_output(window, platform);
        let viewports = std::mem::take(&mut output.viewport_output);
        let delays = viewports.values().map(|viewport| viewport.repaint_delay);
        // The thread draws at the pace of the display, and nothing more often than that is worth it here.
        let size = self.facts.drawable_size();
        self.redraw_at = size.and_then(|_| after(delays.min().unwrap_or(Duration::MAX).max(FRAME)));
        {
            let mut painted = self.painted.lock();
            let frame = painted.get_or_insert_default();
            frame.output.append(output);
            frame.report = report;
        }
        self.drawing.gate.put_size(size);
        Some(context.input(|input| Drawn {
            // The menu bar of a Mac has no item for this key.
            closes: input.modifiers.mac_cmd && input.key_pressed(Key::W),
            escaped: input.key_pressed(Key::Escape),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn only_a_presented_list_consumes_the_report() {
        let report = Arc::new(Report::new("One file failed.".into()));
        let mut painter = Painter {
            context: egui::Context::default(),
            painted: Arc::new(Mutex::new(Some(Painted::default()))),
            drawn: None,
        };
        // A question can be on the way to the screen as the list replaces it.
        painter.draw();
        painter.painted.lock().get_or_insert_default().report = Some(Arc::clone(&report));
        painter.presented();
        painter.draw();
        expect_that!(report.unseen(), some(eq("One file failed.")));
        painter.presented();
        expect_that!(report.unseen(), none());
    }
}
