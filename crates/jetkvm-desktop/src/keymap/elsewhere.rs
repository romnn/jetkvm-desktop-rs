//! Every key as winit reports it, where it misses none that needs help from the system.

use winit::keyboard::{KeyCode, PhysicalKey};

pub fn code(key: PhysicalKey) -> Option<KeyCode> {
    match key {
        PhysicalKey::Code(code) => Some(code),
        PhysicalKey::Unidentified(_) => None,
    }
}

pub fn watch_caps_lock(_pressed: impl Fn() + 'static) {}
