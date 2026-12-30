//! Presentation options give the viewer Command+Tab and Command+H while the window has focus.
//! A local monitor gives the view first use of menu shortcuts such as Command+Q.
//! The system still handles Spotlight, screenshots and Force Quit.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::{NonNull, null_mut};
use std::rc::Rc;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{runtime::NSObjectProtocol as _, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationPresentationOptions as Options, NSEvent, NSEventMask,
    NSEventModifierFlags as Flags, NSRunningApplication, NSWorkspace,
};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::platform::scancode::PhysicalKeyExtScancode as _;
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::Window;

use super::{Destination, destination};
use crate::shortcut::{self, Shortcut};
use crate::{WindowProxy, input::Stroke, keymap};

/// Brings the keys to the window while it is on.
pub struct Guard {
    /// The address of the window's view.
    view: Option<usize>,
    shortcuts: Rc<[Shortcut]>,
    monitor: Option<Retained<AnyObject>>,
    presses: Rc<RefCell<Presses>>,
}

#[derive(Default)]
struct Presses {
    full: bool,
    down: HashMap<KeyCode, Destination>,
}

impl Guard {
    /// Makes one that is off.
    pub fn new(window: &Window, shortcuts: &[Shortcut], _proxy: &WindowProxy) -> Self {
        let handle = window.window_handle().map(|handle| handle.as_raw());
        let view = match handle {
            Ok(RawWindowHandle::AppKit(handle)) => Some(handle.ns_view.addr().get()),
            _ => None,
        };
        Self {
            view,
            shortcuts: shortcuts.into(),
            monitor: None,
            presses: Rc::default(),
        }
    }

    /// Turns it on or off.
    ///
    /// `AppKit` sets its own options when full screen begins and ends.
    pub fn set(&mut self, on: bool, full: bool) {
        self.presses.borrow_mut().full = full;
        if on && self.monitor.is_none() {
            self.monitor = self.view.and_then(|view| {
                pass_keys_on(view, Rc::clone(&self.shortcuts), Rc::clone(&self.presses))
            });
        } else if !on {
            self.end_monitor();
        }
        // AppKit cannot make an exception once it has disabled switching or hiding apps.
        let keeps_command = self
            .shortcuts
            .iter()
            .any(|shortcut| shortcut.modifiers.super_key());
        present(self.monitor.is_some() && !keeps_command);
    }

    /// The menu can decline a shortcut and return it to the view.
    pub fn destination(&self, stroke: Stroke) -> Option<Stroke> {
        let Some(code) = stroke.code else {
            return Some(stroke);
        };
        let mut presses = self.presses.borrow_mut();
        if !stroke.state.is_pressed() {
            presses.down.remove(&code);
            return Some(stroke);
        }
        match presses.down.get(&code) {
            Some(Destination::Desktop) => None,
            Some(&owner) => Some(stroke.captured(owner == Destination::Exit)),
            None => Some(stroke),
        }
    }

    fn end_monitor(&mut self) {
        if let Some(monitor) = self.monitor.take() {
            // SAFETY: this is the monitor that AppKit gave, and it is removed once.
            unsafe { NSEvent::removeMonitor(&monitor) };
            self.presses.borrow_mut().down.clear();
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        present(false);
        self.end_monitor();
    }
}

fn cooperative_app() -> Option<Retained<NSApplication>> {
    let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
    app.respondsToSelector(sel!(yieldActivationToApplication:))
        .then_some(app)
}

fn is_other_viewer(other: &NSRunningApplication) -> bool {
    let current = NSRunningApplication::currentApplication();
    current.executableURL().is_some_and(|executable| {
        *other != *current && other.executableURL().as_ref() == Some(&executable)
    })
}

/// Yields activation to every other running viewer with the same executable on macOS 14 and newer.
pub fn yield_focus(_guard: &mut Guard) {
    if let Some(app) = cooperative_app() {
        for other in NSWorkspace::sharedWorkspace().runningApplications() {
            if is_other_viewer(&other) {
                app.yieldActivationToApplication(&other);
            }
        }
    }
}

/// Activates this viewer window on macOS 14 and newer while another viewer is frontmost.
pub fn take_focus(guard: &Guard) -> bool {
    let Some(app) = cooperative_app() else {
        return false;
    };
    let Some(frontmost) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
        return false;
    };
    if !is_other_viewer(&frontmost) {
        return false;
    }
    app.activate();
    if let Some(address) = guard.view
        && let Some(window) = app.windows().into_iter().find(|window| {
            window
                .contentView()
                .is_some_and(|view| Retained::as_ptr(&view).addr() == address)
        })
    {
        window.makeKeyAndOrderFront(None);
    }
    true
}

pub fn revoke_focus(_guard: &mut Guard) {}

/// Has macOS leave the shortcuts between apps to this one, or take them again.
fn present(on: bool) {
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main_thread);
    let now = app.presentationOptions();
    let ours = Options::DisableProcessSwitching | Options::DisableHideApplication;
    // AppKit throws for an app that keeps the user from others while the Dock always shows.
    let wanted = if on {
        now | ours | Options::AutoHideDock
    } else if now.contains(Options::FullScreen) {
        now.difference(ours)
    } else if now.intersects(ours) {
        now.difference(ours | Options::AutoHideDock)
    } else {
        now
    };
    if wanted != now {
        app.setPresentationOptions(wanted);
    }
}

/// Leave local shortcuts to the menu bar, including Lock Screen.
fn owner(event: &NSEvent, code: KeyCode, shortcuts: &[Shortcut], full: bool) -> Destination {
    let flags = event.modifierFlags();
    let mut held = ModifiersState::empty();
    held.set(ModifiersState::CONTROL, flags.contains(Flags::Control));
    held.set(ModifiersState::ALT, flags.contains(Flags::Option));
    held.set(ModifiersState::SHIFT, flags.contains(Flags::Shift));
    held.set(ModifiersState::SUPER, flags.contains(Flags::Command));
    let meant = event
        .charactersIgnoringModifiers()
        .and_then(|text| text.to_string().chars().next())
        .and_then(shortcut::letter)
        .unwrap_or(code);
    destination(shortcuts, held, meant, full)
}

fn pass_keys_on(
    address: usize,
    shortcuts: Rc<[Shortcut]>,
    presses: Rc<RefCell<Presses>>,
) -> Option<Retained<AnyObject>> {
    let handler = RcBlock::new(move |event: NonNull<NSEvent>| {
        // SAFETY: AppKit passes a valid event, which outlives the call.
        let key = unsafe { event.as_ref() };
        let view = MainThreadMarker::new()
            .and_then(|main_thread| key.window(main_thread))
            .and_then(|window| window.contentView())
            .filter(|view| Retained::as_ptr(view).addr() == address);
        if let Some(view) = view {
            if let Some(code) = keymap::code(PhysicalKey::from_scancode(key.keyCode().into())) {
                let mut presses = presses.borrow_mut();
                if !key.isARepeat() {
                    let owner = owner(key, code, &shortcuts, presses.full);
                    presses.down.insert(code, owner);
                }
                if presses.down.get(&code) == Some(&Destination::Desktop) {
                    return event.as_ptr();
                }
            }
            view.keyDown(key);
            null_mut()
        } else {
            event.as_ptr()
        }
    });
    // SAFETY: the handler returns the event that it was given, or none.
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler) }
}
