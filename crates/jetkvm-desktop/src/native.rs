//! What the system has told of a window, which stays true for whoever has the window next.

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{DeviceId, ElementState, WindowEvent};
use winit::keyboard::ModifiersState;
use winit::window::{Theme, Window};

/// Keeps Windows from delivering the same touch contact as a mouse event too.
#[cfg(windows)]
pub fn filter_promoted_touch<T: 'static>(builder: &mut winit::event_loop::EventLoopBuilder<T>) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMessageExtraInfo, MSG, WM_MOUSEFIRST, WM_MOUSELAST,
    };
    use winit::platform::windows::EventLoopBuilderExtWindows as _;

    // SAFETY: Winit lends a live `MSG` before dispatch on the thread that owns the message queue,
    // where `GetMessageExtraInfo` reads the extra info for that message.
    #[expect(unsafe_code, reason = "winit exposes the native message as a pointer")]
    let promoted = |message: *const std::ffi::c_void| unsafe {
        let kind = (*message.cast::<MSG>()).message;
        (WM_MOUSEFIRST..=WM_MOUSELAST).contains(&kind)
            && is_promoted_touch_info(GetMessageExtraInfo().0)
    };
    builder.with_msg_hook(promoted);
}

/// Windows marks mouse messages promoted from pen or touch with `0xff51_5700` and sets bit `0x80`
/// for touch alone.
#[cfg(any(windows, test))]
fn is_promoted_touch_info(extra: isize) -> bool {
    (extra.cast_unsigned() & 0xffff_ff80) == 0xff51_5780
}

/// The facts of a window that the system tells only as they change.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Facts {
    /// Whether it has the keyboard focus.
    pub is_focused: bool,
    /// Modifiers that count for the next key, including Sticky Keys.
    pub modifiers: ModifiersState,
    /// Whether nothing of it is on the screen, where the system says so.
    is_occluded: bool,
    size: PhysicalSize<u32>,
    /// Where the pointer was last, as Windows does not say so again when it comes back to the same place.
    pub pointer: Option<PhysicalPosition<f64>>,
    /// Whether the pointer is over it.
    pub is_pointed_at: bool,
    /// The click that gives focus can itself report a new pointer position before the press.
    just_focused: bool,
    /// Whether the viewer filled the screen when it last looked.
    was_full: bool,
}

impl Facts {
    pub fn new(size: PhysicalSize<u32>) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }

    /// Windows reports a minimized window as a resize to zero.
    /// Elsewhere a window can change size while it stays covered.
    pub fn drawable_size(&self) -> Option<PhysicalSize<u32>> {
        let size = self.size;
        (!self.is_occluded && size.width != 0 && size.height != 0).then_some(size)
    }

    /// Returns whether the desktop changed full screen before this viewer event or the end of the batch.
    pub fn follow_viewer(&mut self, is_full: bool, event: Option<&WindowEvent>) -> bool {
        let changed = std::mem::replace(&mut self.was_full, is_full) != is_full;
        if changed {
            // Only a move in the new window tells us where a click would land.
            self.pointer = None;
        }
        if let Some(event) = event {
            self.take(event);
        } else {
            // A keyboard switch gives focus without a mouse release.
            self.just_focused = false;
        }
        changed
    }

    pub fn take(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::Resized(size) => self.size = *size,
            WindowEvent::Focused(is_focused) => {
                self.is_focused = *is_focused;
                self.just_focused = *is_focused;
                if !is_focused {
                    self.modifiers = ModifiersState::empty();
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::Occluded(is_occluded) => self.is_occluded = *is_occluded,
            WindowEvent::CursorMoved { position, .. } => self.pointer = Some(*position),
            WindowEvent::MouseInput {
                state: ElementState::Released,
                ..
            } => self.just_focused = false,
            WindowEvent::CursorEntered { .. } => self.is_pointed_at = true,
            WindowEvent::CursorLeft { .. } => self.is_pointed_at = false,
            _ => {}
        }
    }

    /// A click into a viewer with a live keyboard grant can go through as it gains focus.
    pub fn already_had_keyboard(&mut self) {
        self.just_focused = false;
    }

    /// With the pointer in the picture, a click without keyboard ownership only gives focus.
    pub fn can_press(&self, local_pointer: bool, has_keyboard: bool) -> bool {
        local_pointer
            || if self.is_focused {
                !self.just_focused
            } else {
                has_keyboard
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
    use winit::event::MouseButton;

    /// The press that brings the viewer back from the side window can arrive either side of focus.
    #[gtest]
    fn returning_to_a_pointer_in_the_picture_only_moves_it() {
        let device_id = DeviceId::dummy();
        let moved = |x| WindowEvent::CursorMoved {
            device_id,
            position: PhysicalPosition::new(x, 30.0),
        };
        let click = |state| WindowEvent::MouseInput {
            device_id,
            state,
            button: MouseButton::Left,
        };
        let mut away = Facts::default();
        away.take(&WindowEvent::Focused(true));
        away.take(&moved(20.0));
        away.follow_viewer(false, None);
        away.take(&WindowEvent::Focused(false));

        // X11 can repeat the last position and a macOS press can supply a new one.
        for (focus_first, x) in [(false, 20.0), (true, 20.0), (true, 40.0)] {
            let mut facts = away;
            if focus_first {
                facts.take(&WindowEvent::Focused(true));
            }
            facts.take(&moved(x));
            facts.take(&click(ElementState::Pressed));
            expect_that!(facts.can_press(false, facts.is_focused), eq(false));
            expect_that!(facts.can_press(true, facts.is_focused), eq(true));
            if !focus_first {
                facts.take(&WindowEvent::Focused(true));
            }
            facts.take(&click(ElementState::Released));
            facts.take(&click(ElementState::Pressed));
            expect_that!(facts.can_press(false, facts.is_focused), eq(true));
        }

        // After switching back with the keyboard the user can click without moving the mouse.
        away.take(&WindowEvent::Focused(true));
        away.follow_viewer(false, None);
        away.take(&click(ElementState::Pressed));
        expect_that!(away.can_press(false, true), eq(true));
    }

    #[gtest]
    fn uncovering_and_restoring_the_size_are_independent() {
        let size = PhysicalSize::new(800, 600);
        let mut facts = Facts::new(size);
        expect_that!(facts.drawable_size(), some(eq(size)));
        facts.take(&WindowEvent::Resized(PhysicalSize::default()));
        expect_that!(facts.drawable_size(), none());
        facts.take(&WindowEvent::Occluded(true));
        facts.take(&WindowEvent::Resized(size));
        expect_that!(facts.drawable_size(), none());
        facts.take(&WindowEvent::Occluded(false));
        expect_that!(facts.drawable_size(), some(eq(size)));
    }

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
            size: PhysicalSize::default(),
            pointer: Some(position),
            is_pointed_at: true,
            just_focused: true,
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

    /// Pen input keeps its mouse messages on Windows, while touch-promoted ones are dropped.
    #[gtest]
    fn only_touch_promoted_mouse_messages_match_the_windows_filter() {
        let sign_extended = |low: usize| (!0xffff_ffff_usize | low).cast_signed();
        for info in [
            0,
            0xff51_5700_usize.cast_signed(),
            0xff51_5701_usize.cast_signed(),
            0xff51_577f_usize.cast_signed(),
            sign_extended(0xff51_5700),
            sign_extended(0xff51_577f),
        ] {
            expect_that!(is_promoted_touch_info(info), eq(false), "{info:#x}");
        }
        for info in [
            0xff51_5780_usize.cast_signed(),
            0xff51_5781_usize.cast_signed(),
            0xff51_57ff_usize.cast_signed(),
            sign_extended(0xff51_5780),
            sign_extended(0xff51_57ff),
        ] {
            expect_that!(is_promoted_touch_info(info), eq(true), "{info:#x}");
        }
    }
}
