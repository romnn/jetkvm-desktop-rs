//! Decoding on an FFmpeg hardware device whose pictures are read back to host memory, which
//! Linux's `nvdec` and `vaapi` backends and Windows' `d3d11va` share.

use std::ptr;

use jetkvm_desktop_ffmpeg_sys as ffi;

use super::host::HostPicture;
use super::owned::{BufferRef, Frame, check};
use super::{Backend, DecodeError, Hardware};
use crate::frame::Picture;

/// A backend that decodes on a hardware device of one type and reads each picture back.
pub(super) struct HostReadback {
    pub(super) name: &'static str,
    pub(super) device_type: ffi::AVHWDeviceType,
}

impl Backend for HostReadback {
    fn name(&self) -> &'static str {
        self.name
    }

    fn hardware(&self) -> Result<Option<Hardware>, DecodeError> {
        let mut device = ptr::null_mut();
        // SAFETY: `device` receives a new reference on success; the other arguments may be
        // null.
        check("av_hwdevice_ctx_create", unsafe {
            ffi::av_hwdevice_ctx_create(
                &raw mut device,
                self.device_type,
                ptr::null(),
                ptr::null_mut(),
                0,
            )
        })?;
        Ok(Some(Hardware {
            device_type: self.device_type,
            // SAFETY: the call succeeded, so `device` is a new reference, which is the caller's to
            // release.
            device: unsafe { BufferRef::new(device, "av_hwdevice_ctx_create") }?,
            frames: None,
        }))
    }

    fn picture(&mut self, frame: Frame) -> Result<Picture, DecodeError> {
        let host = Frame::alloc()?;
        // SAFETY: both frames are valid; the host frame is empty, so FFmpeg allocates it in
        // the hardware frame's software format.
        check("av_hwframe_transfer_data", unsafe {
            ffi::av_hwframe_transfer_data(host.as_ptr(), frame.as_ptr(), 0)
        })?;
        // SAFETY: both frames are valid, and the call copies only what describes the picture,
        // its colours and cropping, not the picture.
        check("av_frame_copy_props", unsafe {
            ffi::av_frame_copy_props(host.as_ptr(), frame.as_ptr())
        })?;
        // Dropping `frame` here returns its hardware surface to the decoder's pool.
        Ok(Picture::Host(HostPicture::new(host)?))
    }
}
