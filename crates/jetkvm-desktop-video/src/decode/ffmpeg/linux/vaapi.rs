//! The `vaapi` backend: Intel and AMD decoders through VAAPI, with each picture read back
//! to host memory.
//!
//! The static FFmpeg calls libva through stubs that find each function among the libraries
//! already loaded, the first time it is called, and abort when they find none
//! (`jetkvm-desktop-ffmpeg-sys`'s `build-ffmpeg.sh`).
//! So the backend loads the system's libva before it creates a device, and does not open
//! where libva is missing.

use std::ffi::{CStr, c_char};

use jetkvm_desktop_ffmpeg_sys as ffi;

use crate::decode::ffmpeg::owned::Frame;
use crate::decode::ffmpeg::readback::HostReadback;
use crate::decode::ffmpeg::{Backend, DecodeError, Hardware};
use crate::frame::Picture;

/// The libraries FFmpeg's VAAPI calls go to, in the order they load: libva-drm needs libva.
const LIBRARIES: [&CStr; 2] = [c"libva.so.2", c"libva-drm.so.2"];

pub(super) struct Vaapi {
    readback: HostReadback,
}

pub(super) fn backend() -> Vaapi {
    Vaapi {
        readback: HostReadback {
            name: "vaapi",
            device_type: ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
        },
    }
}

impl Backend for Vaapi {
    fn name(&self) -> &'static str {
        self.readback.name()
    }

    fn hardware(&self) -> Result<Option<Hardware>, DecodeError> {
        load_libva()?;
        self.readback.hardware()
    }

    fn picture(&mut self, frame: Frame) -> Result<Picture, DecodeError> {
        self.readback.picture(frame)
    }
}

/// Loads libva for the whole process, where the stubs' lookups find its functions.
///
/// Once loaded, libva stays: its handles are never closed, and loading it again only finds
/// it loaded.
fn load_libva() -> Result<(), DecodeError> {
    for library in LIBRARIES {
        // SAFETY: `library` is a NUL-terminated name, and loading it runs only the system
        // libva's own initializers.
        let handle = unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if handle.is_null() {
            return Err(DecodeError::Library {
                library: library.to_string_lossy().into_owned(),
                message: dlerror(),
            });
        }
    }
    Ok(())
}

/// Returns why the last `dlopen` on this thread failed.
fn dlerror() -> String {
    // SAFETY: `dlerror` takes no arguments; it returns null or a NUL-terminated message that
    // stays valid until the next `dl*` call on this thread.
    let message: *const c_char = unsafe { libc::dlerror() };
    if message.is_null() {
        return "unknown error".to_owned();
    }
    // SAFETY: `message` is non-null and NUL-terminated, and no `dl*` call comes before the
    // copy.
    unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned()
}
