//! What the system has told of a window, which stays true for whoever has the window next.

use winit::dpi::PhysicalPosition;
use winit::event::{DeviceId, WindowEvent};
use winit::keyboard::ModifiersState;
use winit::window::{Theme, Window};

/// The facts of a window that the system tells only as they change.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Facts {
    /// Whether it has the keyboard focus.
    pub is_focused: bool,
    /// Modifiers that count for the next key, including Sticky Keys.
    pub modifiers: ModifiersState,
    /// Whether nothing of it is on the screen, where the system says so.
    pub is_occluded: bool,
    /// Where the pointer was last, as Windows does not say so again when it comes back to the same place.
    pub pointer: Option<PhysicalPosition<f64>>,
    /// Whether the pointer is over it.
    pub is_pointed_at: bool,
    /// Whether the viewer filled the screen when it last looked.
    was_full: bool,
}

impl Facts {
    /// Returns whether the desktop changed full screen before this viewer event or the end of the batch.
    pub fn follow_viewer(&mut self, is_full: bool, event: Option<&WindowEvent>) -> bool {
        let changed = std::mem::replace(&mut self.was_full, is_full) != is_full;
        if changed {
            // Only a move in the new window tells us where a click would land.
            self.pointer = None;
        }
        if let Some(event) = event {
            self.take(event);
        }
        changed
    }

    pub fn take(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::Focused(is_focused) => {
                self.is_focused = *is_focused;
                if !is_focused {
                    self.modifiers = ModifiersState::empty();
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::Occluded(is_occluded) => self.is_occluded = *is_occluded,
            WindowEvent::CursorMoved { position, .. } => self.pointer = Some(*position),
            WindowEvent::CursorEntered { .. } => self.is_pointed_at = true,
            WindowEvent::CursorLeft { .. } => self.is_pointed_at = false,
            _ => {}
        }
    }
}

#[cfg(target_os = "macos")]
pub fn appkit_window(
    window: &Window,
) -> color_eyre::eyre::Result<objc2::rc::Retained<objc2_app_kit::NSWindow>> {
    use color_eyre::eyre::{self, OptionExt as _};
    use objc2_app_kit::NSView;
    use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

    let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
        eyre::bail!("the window has no AppKit view");
    };
    // SAFETY: winit lends its live NSView on the main thread for the lifetime of the window.
    #[expect(unsafe_code, reason = "winit hands out the view as a pointer")]
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window().ok_or_eyre("the view has no window")
}

/// Returns what translates the input of `window` for `egui`, which knows these `facts` from the start.
pub fn egui_input(
    egui: egui::Context,
    window: &Window,
    facts: Facts,
    theme: Option<Theme>,
) -> egui_winit::State {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "display scale factors are small numbers"
    )]
    let scale = window.scale_factor() as f32;
    let mut input = egui_winit::State::new(
        egui,
        egui::ViewportId::ROOT,
        window,
        Some(scale),
        theme,
        None,
    );
    // It takes it that the window has none, which one before it may have left on.
    window.set_ime_allowed(false);
    let pointer = facts.pointer.filter(|_| facts.is_pointed_at);
    let moved = pointer.map(|position| WindowEvent::CursorMoved {
        device_id: DeviceId::dummy(),
        position,
    });
    for event in moved
        .into_iter()
        .chain([WindowEvent::Focused(facts.is_focused)])
    {
        let _ = input.on_window_event(window, &event);
    }
    input
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Whoever takes over the window knows what was told of it before, and nothing that the user did there.
    #[gtest]
    fn a_window_keeps_what_the_system_told_of_it() {
        let device_id = DeviceId::dummy();
        let position = PhysicalPosition::new(20.0, 30.0);
        let mut facts = Facts::default();
        for event in [
            WindowEvent::Focused(true),
            WindowEvent::CursorEntered { device_id },
            WindowEvent::CursorMoved {
                device_id,
                position,
            },
            WindowEvent::Occluded(true),
            WindowEvent::CloseRequested,
        ] {
            facts.take(&event);
        }
        let all = Facts {
            is_focused: true,
            modifiers: ModifiersState::empty(),
            is_occluded: true,
            pointer: Some(position),
            is_pointed_at: true,
            was_full: false,
        };
        expect_that!(facts, eq(all));
        facts.take(&WindowEvent::CursorLeft { device_id });
        facts.take(&WindowEvent::Occluded(false));
        let left = Facts {
            is_occluded: false,
            is_pointed_at: false,
            ..all
        };
        expect_that!(facts, eq(left));
    }
}
