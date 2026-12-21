//! Owned FFmpeg objects and error conversion, shared by every backend.

use std::ffi::c_int;
use std::ptr::NonNull;

use jetkvm_desktop_ffmpeg_sys as ffi;

use super::DecodeError;
use crate::frame::{ChromaSiting, ColorMatrix, ColorSpace, Siting};

/// An owned FFmpeg frame.
pub(super) struct Frame(NonNull<ffi::AVFrame>);

// SAFETY: the frame is owned exclusively, and FFmpeg's frame and buffer references are
// counted atomically, so a frame may be released on another thread than the decoder's.
unsafe impl Send for Frame {}

impl Frame {
    pub(super) fn alloc() -> Result<Self, DecodeError> {
        // SAFETY: `av_frame_alloc` returns a new frame or null.
        NonNull::new(unsafe { ffi::av_frame_alloc() })
            .map(Self)
            .ok_or_else(|| alloc_error("av_frame_alloc"))
    }

    pub(super) fn as_ptr(&self) -> *mut ffi::AVFrame {
        self.0.as_ptr()
    }

    pub(super) fn get(&self) -> &ffi::AVFrame {
        // SAFETY: the frame is valid for as long as `self` lives.
        unsafe { self.0.as_ref() }
    }

    /// Whether the frame holds no picture.
    pub(super) fn is_empty(&self) -> bool {
        self.get().buf.first().is_none_or(|buffer| buffer.is_null())
    }

    /// Moves the picture out of `self` into a new frame, leaving `self` empty.
    pub(super) fn take(&mut self) -> Result<Self, DecodeError> {
        let taken = Self::alloc()?;
        // SAFETY: both frames are valid; the new frame is empty, and moving leaves `self`
        // empty.
        unsafe { ffi::av_frame_move_ref(taken.as_ptr(), self.as_ptr()) };
        Ok(taken)
    }

    /// Returns how the samples map to colours.
    pub(super) fn color_space(&self) -> ColorSpace {
        let raw = self.get();
        let matrix = match raw.colorspace {
            ffi::AVColorSpace::AVCOL_SPC_BT470BG | ffi::AVColorSpace::AVCOL_SPC_SMPTE170M => {
                ColorMatrix::Bt601
            }
            _ => ColorMatrix::Bt709,
        };
        ColorSpace {
            matrix,
            full_range: raw.color_range == ffi::AVColorRange::AVCOL_RANGE_JPEG,
            chroma_siting: chroma_siting(raw.chroma_location),
        }
    }
}

/// Returns where FFmpeg's chroma `location` sits the chroma; a stream that does not say
/// sits it left, as H.264 and H.265 do by default.
fn chroma_siting(location: ffi::AVChromaLocation) -> ChromaSiting {
    use ffi::AVChromaLocation as Location;
    let (horizontal, vertical) = match location {
        Location::AVCHROMA_LOC_CENTER => (Siting::Midway, Siting::Midway),
        Location::AVCHROMA_LOC_TOPLEFT => (Siting::First, Siting::First),
        Location::AVCHROMA_LOC_TOP => (Siting::Midway, Siting::First),
        Location::AVCHROMA_LOC_BOTTOMLEFT => (Siting::First, Siting::Second),
        Location::AVCHROMA_LOC_BOTTOM => (Siting::Midway, Siting::Second),
        _ => (Siting::First, Siting::Midway),
    };
    ChromaSiting {
        horizontal,
        vertical,
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let mut frame = self.0.as_ptr();
        // SAFETY: the frame was allocated by `av_frame_alloc` and is owned here.
        unsafe { ffi::av_frame_free(&raw mut frame) };
    }
}

/// An owned FFmpeg packet.
pub(super) struct Packet(NonNull<ffi::AVPacket>);

// SAFETY: the packet is owned exclusively and carries no thread affinity.
unsafe impl Send for Packet {}

impl Packet {
    pub(super) fn alloc() -> Result<Self, DecodeError> {
        // SAFETY: `av_packet_alloc` returns a new packet or null.
        NonNull::new(unsafe { ffi::av_packet_alloc() })
            .map(Self)
            .ok_or_else(|| alloc_error("av_packet_alloc"))
    }

    /// Replaces the packet's payload with a padded copy of `data`.
    ///
    /// FFmpeg's bitstream readers may read `AV_INPUT_BUFFER_PADDING_SIZE` bytes past the
    /// end, which `av_new_packet` allocates and zeroes.
    pub(super) fn fill(&mut self, data: &[u8]) -> Result<(), DecodeError> {
        let size = c_int::try_from(data.len()).map_err(|_| DecodeError::Ffmpeg {
            step: "av_new_packet",
            message: "access unit too large".into(),
        })?;
        // SAFETY: the packet is exclusively owned and valid; `av_new_packet` allocates
        // `size` bytes plus zeroed padding, and `data` has exactly `size` readable bytes.
        let code = unsafe {
            let packet = self.0.as_ptr();
            ffi::av_packet_unref(packet);
            let code = ffi::av_new_packet(packet, size);
            if code == 0 {
                std::ptr::copy_nonoverlapping(data.as_ptr(), (*packet).data, data.len());
            }
            code
        };
        check("av_new_packet", code)
    }

    pub(super) fn as_ptr(&self) -> *mut ffi::AVPacket {
        self.0.as_ptr()
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        let mut packet = self.0.as_ptr();
        // SAFETY: the packet was allocated by `av_packet_alloc` and is owned here.
        unsafe { ffi::av_packet_free(&raw mut packet) };
    }
}

/// An owned FFmpeg codec context, which also owns its hardware device reference.
pub(super) struct CodecContext(NonNull<ffi::AVCodecContext>);

// SAFETY: the context is used by one thread at a time; FFmpeg decoders are not tied to the
// thread that opened them.
unsafe impl Send for CodecContext {}

impl CodecContext {
    pub(super) fn alloc(decoder: *const ffi::AVCodec) -> Result<Self, DecodeError> {
        // SAFETY: `decoder` is a valid descriptor from `avcodec_find_decoder`.
        NonNull::new(unsafe { ffi::avcodec_alloc_context3(decoder) })
            .map(Self)
            .ok_or_else(|| alloc_error("avcodec_alloc_context3"))
    }

    pub(super) fn as_ptr(&self) -> *mut ffi::AVCodecContext {
        self.0.as_ptr()
    }

    pub(super) fn get(&self) -> &ffi::AVCodecContext {
        // SAFETY: the context is valid for as long as `self` lives.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for CodecContext {
    fn drop(&mut self) {
        let mut context = self.0.as_ptr();
        // SAFETY: the context was allocated by `avcodec_alloc_context3` and is owned here;
        // freeing it also releases `hw_device_ctx`.
        unsafe { ffi::avcodec_free_context(&raw mut context) };
    }
}

/// An owned reference to an FFmpeg buffer, such as a hardware device or frames context.
pub(super) struct BufferRef(NonNull<ffi::AVBufferRef>);

impl BufferRef {
    /// Takes ownership of a reference FFmpeg returned.
    pub(super) fn new(raw: *mut ffi::AVBufferRef, step: &'static str) -> Result<Self, DecodeError> {
        NonNull::new(raw).map(Self).ok_or_else(|| alloc_error(step))
    }

    /// Gives the reference to FFmpeg, which releases it.
    pub(super) fn into_raw(self) -> *mut ffi::AVBufferRef {
        let raw = self.0.as_ptr();
        std::mem::forget(self);
        raw
    }
}

impl Drop for BufferRef {
    fn drop(&mut self) {
        let mut reference = self.0.as_ptr();
        // SAFETY: the reference is owned here and released once.
        unsafe { ffi::av_buffer_unref(&raw mut reference) };
    }
}

pub(super) fn check(step: &'static str, code: c_int) -> Result<(), DecodeError> {
    if code < 0 {
        Err(ffmpeg_error(step, code))
    } else {
        Ok(())
    }
}

pub(super) fn ffmpeg_error(step: &'static str, code: c_int) -> DecodeError {
    let mut buffer = [0 as std::ffi::c_char; 128];
    // SAFETY: the buffer is writable for its length, and `av_strerror` terminates it.
    let message = unsafe {
        ffi::av_strerror(code, buffer.as_mut_ptr(), buffer.len());
        std::ffi::CStr::from_ptr(buffer.as_ptr())
    };
    DecodeError::Ffmpeg {
        step,
        message: message.to_string_lossy().into_owned(),
    }
}

pub(super) fn alloc_error(step: &'static str) -> DecodeError {
    DecodeError::Ffmpeg {
        step,
        message: "out of memory".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Each of FFmpeg's chroma locations maps to its siting, and an unspecified one to left.
    #[test]
    fn chroma_locations_map_to_their_siting() {
        use ffi::AVChromaLocation as Location;
        let siting = |horizontal, vertical| ChromaSiting {
            horizontal,
            vertical,
        };
        for (location, expected) in [
            (
                Location::AVCHROMA_LOC_UNSPECIFIED,
                siting(Siting::First, Siting::Midway),
            ),
            (
                Location::AVCHROMA_LOC_LEFT,
                siting(Siting::First, Siting::Midway),
            ),
            (
                Location::AVCHROMA_LOC_CENTER,
                siting(Siting::Midway, Siting::Midway),
            ),
            (
                Location::AVCHROMA_LOC_TOPLEFT,
                siting(Siting::First, Siting::First),
            ),
            (
                Location::AVCHROMA_LOC_TOP,
                siting(Siting::Midway, Siting::First),
            ),
            (
                Location::AVCHROMA_LOC_BOTTOMLEFT,
                siting(Siting::First, Siting::Second),
            ),
            (
                Location::AVCHROMA_LOC_BOTTOM,
                siting(Siting::Midway, Siting::Second),
            ),
        ] {
            assert_that!(chroma_siting(location), eq(expected), "{location:?}");
        }
    }
}
