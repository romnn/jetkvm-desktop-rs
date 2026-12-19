//! Decoding on an FFmpeg hardware device whose pictures are read back to host memory, which
//! the `nvdec` and `vaapi` backends share.

use std::ffi::c_int;
use std::ptr;

use ffmpeg_sys_next as ffi;

use super::ffmpeg::{BufferRef, Frame, check};
use super::{Backend, DecodeError};
use crate::frame::{ColorSpace, FrameSize, Nv12, Picture, Plane};

/// A backend that decodes on a hardware device of one type and reads each picture back.
pub(super) struct HostReadback {
    pub(super) name: &'static str,
    pub(super) device_type: ffi::AVHWDeviceType,
}

impl Backend for HostReadback {
    fn name(&self) -> &'static str {
        self.name
    }

    fn device_type(&self) -> ffi::AVHWDeviceType {
        self.device_type
    }

    fn device(&self) -> Result<BufferRef, DecodeError> {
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
        BufferRef::new(device, "av_hwdevice_ctx_create")
    }

    fn picture(&mut self, frame: Frame) -> Result<Picture, DecodeError> {
        let host = Frame::alloc()?;
        // SAFETY: both frames are valid; the host frame is empty, so FFmpeg allocates it in
        // the hardware frame's software format.
        check("av_hwframe_transfer_data", unsafe {
            ffi::av_hwframe_transfer_data(host.as_ptr(), frame.as_ptr(), 0)
        })?;
        // SAFETY: as above; this copies the colour metadata.
        check("av_frame_copy_props", unsafe {
            ffi::av_frame_copy_props(host.as_ptr(), frame.as_ptr())
        })?;
        // Dropping `frame` here returns its hardware surface to the decoder's pool.
        Ok(Picture::Host(HostPicture::new(host)?))
    }
}

/// An NV12 picture in host memory, with planes checked to hold the rows they claim.
pub(crate) struct HostPicture {
    frame: Frame,
    size: FrameSize,
}

impl HostPicture {
    fn new(frame: Frame) -> Result<Self, DecodeError> {
        let raw = frame.get();
        if raw.format != ffi::AVPixelFormat::AV_PIX_FMT_NV12 as c_int {
            return Err(DecodeError::PixelFormat(raw.format));
        }
        let (Ok(width), Ok(height)) = (u32::try_from(raw.width), u32::try_from(raw.height)) else {
            return Err(DecodeError::PixelFormat(raw.format));
        };
        if width == 0 || height == 0 {
            return Err(DecodeError::PixelFormat(raw.format));
        }
        let chroma_row_bytes = width.div_ceil(2).saturating_mul(2);
        let plane_valid = |index: usize, min_row_bytes: u32, rows: u32| -> bool {
            let Some(&data) = raw.data.get(index) else {
                return false;
            };
            let Some(&stride) = raw.linesize.get(index) else {
                return false;
            };
            let Ok(bytes_per_row) = u32::try_from(stride) else {
                return false;
            };
            !data.is_null()
                && bytes_per_row >= min_row_bytes
                && (bytes_per_row as usize)
                    .checked_mul(rows as usize)
                    .is_some()
        };
        if !plane_valid(0, width, height) || !plane_valid(1, chroma_row_bytes, height.div_ceil(2)) {
            return Err(DecodeError::PixelFormat(raw.format));
        }
        Ok(Self {
            frame,
            size: FrameSize { width, height },
        })
    }

    pub(crate) fn size(&self) -> FrameSize {
        self.size
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        self.frame.color_space()
    }

    pub(crate) fn nv12(&self) -> Nv12<'_> {
        Nv12 {
            luma: self.plane(0, self.size.height),
            chroma: self.plane(1, self.size.height.div_ceil(2)),
        }
    }

    fn plane(&self, index: usize, rows: u32) -> Plane<'_> {
        let raw = self.frame.get();
        let data = raw.data.get(index).copied().unwrap_or(ptr::null_mut());
        let stride = raw.linesize.get(index).copied().unwrap_or(0);
        let bytes_per_row = u32::try_from(stride).unwrap_or(0);
        let length = bytes_per_row as usize * rows as usize;
        let bytes = if data.is_null() || length == 0 {
            &[][..]
        } else {
            // SAFETY: `new` checked that FFmpeg allocated `rows` rows of `linesize` bytes
            // for this plane, and `self.frame` keeps them alive for as long as the borrow
            // lasts.
            unsafe { std::slice::from_raw_parts(data, length) }
        };
        Plane {
            bytes,
            bytes_per_row,
            rows,
        }
    }
}
