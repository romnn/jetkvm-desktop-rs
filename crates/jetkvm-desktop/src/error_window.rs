//! An error of the viewer in a window of its own, as there is no console after a double click in
//! the Explorer.

use std::os::windows::io::AsRawHandle as _;

use color_eyre::eyre;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
use windows::core::{HSTRING, w};

/// Shows the error when standard error has no handle, until the user closes the window.
pub fn show(report: &eyre::Report) {
    if !std::io::stderr().as_raw_handle().is_null() {
        return;
    }
    let text = HSTRING::from(format!("{report:#}"));
    // SAFETY: both texts live until the user has closed the window.
    #[expect(unsafe_code, reason = "the call takes the texts as pointers")]
    unsafe {
        MessageBoxW(None, &text, w!("jetkvm-desktop"), MB_ICONERROR)
    };
}
