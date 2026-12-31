//! Asks for the password of this viewer when it starts, in the window that the list takes over after it.
//!
//! It has no settings and no computers, as nothing looks for one before the key is open.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use color_eyre::eyre;
use tokio::runtime::Handle;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::window::{AskingWindow, Drawn};
use crate::clipboard::{Asked, LocalClipboard};
use crate::graphics::Devices;
use crate::pairing::{Locked, StaysLocked};
use crate::question::Unlocking;
use crate::side::theme::Palette;
use crate::{UserEvent, WindowProxy};

/// The question for the password, until the key is open.
pub struct Unlock {
    locked: Arc<Locked>,
    question: Unlocking,
    window: Option<AskingWindow>,
    devices: Rc<Devices>,
    clipboard: LocalClipboard,
    /// Keeps the password that the user copies for it from every computer.
    #[expect(dead_code, reason = "held, never read: the end of it is what counts")]
    asked: Asked,
    runtime: Handle,
    proxy: WindowProxy,
}

impl Unlock {
    pub fn new(
        locked: Locked,
        devices: Rc<Devices>,
        clipboard: LocalClipboard,
        runtime: Handle,
        proxy: WindowProxy,
    ) -> Self {
        Self {
            locked: Arc::new(locked),
            question: Unlocking::new(),
            window: None,
            devices,
            asked: clipboard.ask(),
            clipboard,
            runtime,
            proxy,
        }
    }

    /// Opens the window, unless it is open.
    pub fn open(&mut self, event_loop: &ActiveEventLoop) -> eyre::Result<()> {
        if self.window.is_none() {
            self.window = Some(AskingWindow::open(event_loop, &self.devices, crate::NAME)?);
        }
        Ok(())
    }

    /// Whether the window has this `id`.
    pub fn is(&self, id: WindowId) -> bool {
        self.window.as_ref().is_some_and(|window| window.is(id))
    }

    /// Forgets the window, whose thread has ended.
    pub fn lose_window(&mut self) {
        self.window = None;
    }

    /// Hands over the window for what comes after the question.
    pub fn into_window(self) -> Option<AskingWindow> {
        self.window
    }

    pub fn redraw(&mut self) {
        if let Some(window) = &mut self.window {
            window.redraw();
        }
    }

    /// Returns when the window has to be drawn again without anything happening before, if ever.
    pub fn redraw_at(&self) -> Option<Instant> {
        self.window.as_ref()?.redraw_at()
    }

    /// Asks once more, as the password did not open the key.
    pub fn refuse(&mut self, why: &StaysLocked) {
        self.question.refuse(why);
        self.redraw();
    }

    pub fn on_access(&mut self, event: accesskit_winit::WindowEvent) {
        if let Some(window) = &mut self.window {
            window.on_access(event);
        }
    }

    /// Takes an event of the window; returns whether the user closed it.
    pub fn on_window_event(&mut self, event: &WindowEvent) -> bool {
        if let Some(window) = &mut self.window {
            window.on_event(&self.clipboard, event, &self.proxy);
        }
        matches!(event, WindowEvent::CloseRequested)
    }

    /// Draws the window if that is due, and tries the password that the user entered; returns whether they
    /// closed it.
    pub fn draw_if_due(&mut self) -> bool {
        let Some(window) = &mut self.window else {
            return false;
        };
        let mut entered = None;
        let drawn = window.draw_if_due(&self.clipboard, None, |ui| {
            let palette = Palette::of(ui.ctx().theme());
            ui.painter().rect_filled(ui.max_rect(), 0, palette.surface);
            let typed = self.question.show(ui.ctx(), &palette);
            entered = typed.or(entered.take());
        });
        if let Some(password) = entered {
            let (locked, proxy) = (Arc::clone(&self.locked), self.proxy.clone());
            // It takes about a second, during which the window goes on.
            self.runtime.spawn_blocking(move || {
                proxy.tell(UserEvent::Unlocked(locked.open(&password)));
            });
            // What stands there now is to be drawn.
            window.redraw();
        }
        drawn.is_some_and(|Drawn { closes, .. }| closes)
    }
}
