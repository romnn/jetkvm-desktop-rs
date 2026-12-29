//! The one key of whose press Windows does not tell.

use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SNAPSHOT};

/// Whether the user holds Print Screen now.
pub fn print_screen_is_down() -> bool {
    // SAFETY: the call only reads the state of a key.
    let state = unsafe { GetAsyncKeyState(i32::from(VK_SNAPSHOT.0)) };
    // Its highest bit says so.
    state < 0
}
