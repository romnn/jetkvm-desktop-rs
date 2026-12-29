//! Physical key state on Windows.

use jetkvm_desktop_client::hid::KeyUsage;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MAPVK_VSC_TO_VK_EX, MapVirtualKeyW, VK_RETURN,
    VK_SNAPSHOT,
};
use winit::keyboard::PhysicalKey;
use winit::platform::scancode::PhysicalKeyExtScancode as _;

/// Whether the user holds Print Screen now.
pub fn print_screen_is_down() -> bool {
    is_down(VK_SNAPSHOT.0)
}

fn is_down(key: u16) -> bool {
    // SAFETY: the call only reads the state of a key.
    let state = unsafe { GetAsyncKeyState(i32::from(key)) };
    // Its highest bit says so.
    state < 0
}

pub fn held_keys() -> Vec<KeyUsage> {
    (8..=254)
        // Windows reports both Enter keys as one virtual key.
        .filter(|&key| key != VK_RETURN.0 && is_down(key))
        .filter_map(|key| {
            let key = u32::from(key);
            // SAFETY: the inputs are numbers and both calls only consult the system key map.
            let (scan, mapped) = unsafe {
                let scan = MapVirtualKeyW(key, MAPVK_VK_TO_VSC_EX);
                (scan, MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX))
            };
            // Generic modifier keys map back to their side-specific virtual keys.
            (mapped == key).then(|| PhysicalKey::from_scancode(scan))
        })
        .filter_map(super::code)
        .filter_map(super::usage)
        .collect()
}
