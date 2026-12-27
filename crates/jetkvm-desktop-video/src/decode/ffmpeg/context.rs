//! An open FFmpeg decoder, and the hardware format it settles on with FFmpeg.

use std::ffi::{c_int, c_void};
use std::mem;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jetkvm_desktop_ffmpeg_sys as ffi;

use super::owned::{BufferRef, Frame, Packet, alloc_error, check};
use super::{Backend, DecodeError, FramesSetup, Hardware};
use crate::frame::Codec;

/// An open FFmpeg decoder, with everything FFmpeg reads and writes through its raw context.
pub(super) struct CodecContext {
    raw: NonNull<ffi::AVCodecContext>,
    /// Read by `select_hardware_format` through the raw context's `opaque`, for a decoder on
    /// a hardware device.
    negotiation: Option<Arc<Negotiation>>,
    /// Carries each access unit to the decoder.
    packet: Packet,
    /// Where the decoder writes the next picture it completes.
    received: Frame,
}

// SAFETY: the context is used by one thread at a time; FFmpeg decoders are not tied to the
// thread that opened them.
unsafe impl Send for CodecContext {}

/// What the decoder asked FFmpeg for, and whether FFmpeg offered it.
struct Negotiation {
    /// The hardware pixel format of the backend.
    wanted: ffi::AVPixelFormat,
    /// How the backend creates its hardware frames, if not FFmpeg's way.
    frames: Option<FramesSetup>,
    /// Whether the backend cannot take the stream: FFmpeg offered no `wanted` format, which
    /// it does when the hardware cannot take the stream's configuration or failed to set up
    /// frames for it, or the backend's own frames could not be set up.
    /// It is the one decoding failure that proves a backend incompatible.
    refused: AtomicBool,
}

impl Negotiation {
    /// Returns the pointer that `select_hardware_format` reads the negotiation through, valid
    /// for as long as an `Arc` of it lives.
    ///
    /// It has to stay valid while its owner moves, which a pointer into a `Box` does not.
    fn as_opaque(self: &Arc<Self>) -> *mut c_void {
        Arc::as_ptr(self).cast_mut().cast()
    }
}

impl CodecContext {
    /// Opens a decoder for `codec` on the hardware device of `backend`, or on the CPU for a
    /// backend without one.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::Unsupported`] when `backend` does not decode `codec`, and any
    /// other [`DecodeError`] when its device or the decoder does not open.
    pub(super) fn open(codec: Codec, backend: &dyn Backend) -> Result<Self, DecodeError> {
        let codec_id = match codec {
            Codec::H264 => ffi::AVCodecID::AV_CODEC_ID_H264,
            Codec::H265 => ffi::AVCodecID::AV_CODEC_ID_HEVC,
        };
        // SAFETY: the call takes any ID and returns a static descriptor or null.
        let decoder = unsafe { ffi::avcodec_find_decoder(codec_id) };
        if decoder.is_null() || !backend.decodes(codec) {
            return Err(DecodeError::Unsupported { codec });
        }
        // A hardware device, and the format the decoder is asked for on it.
        let (device, negotiation) = match backend.hardware()? {
            Some(Hardware {
                device_type,
                device,
                frames,
            }) => {
                let wanted = hardware_format(decoder, device_type)
                    .ok_or(DecodeError::Unsupported { codec })?;
                let negotiation = Negotiation {
                    wanted,
                    frames,
                    refused: AtomicBool::new(false),
                };
                (Some(device), Some(Arc::new(negotiation)))
            }
            None => (None, None),
        };
        let packet = Packet::alloc()?;
        let received = Frame::alloc()?;
        // SAFETY: `decoder` is not null, so it is one of FFmpeg's static descriptors; the
        // call returns a new context or null.
        let raw = NonNull::new(unsafe { ffi::avcodec_alloc_context3(decoder) })
            .ok_or_else(|| alloc_error("avcodec_alloc_context3"))?;
        // From here on, dropping `context` frees the raw one.
        let mut context = Self {
            raw,
            negotiation,
            packet,
            received,
        };

        // SAFETY: the raw context is new, so nothing else refers to it.
        let settings = unsafe { context.raw.as_mut() };
        // Output each picture as soon as it is decoded, without reordering delay; this
        // also keeps FFmpeg from threading over frames, which would delay each picture.
        settings.flags |= ffi::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
        // FFmpeg would crop a picture in host memory only as far as its planes stay
        // aligned, dropping a small left crop, and a hardware frame only at the right and
        // the bottom.
        // Left on the frame, all of the cropping is applied by `Visible`, the same way on
        // every backend.
        settings.apply_cropping = 0;
        if let (Some(device), Some(negotiation)) = (device, &context.negotiation) {
            settings.hw_device_ctx = device.into_raw();
            settings.opaque = negotiation.as_opaque();
            settings.get_format = Some(select_hardware_format);
            settings.thread_count = 1;
        } else {
            settings.thread_type = ffi::FF_THREAD_SLICE;
            settings.thread_count = software_threads();
        }
        // SAFETY: the raw context was allocated for `decoder` and is not open yet.
        // It owns the device reference given to it above, and `opaque` points at the
        // `Negotiation` that `select_hardware_format` reads there, which `context` keeps
        // until it has freed the raw one.
        check("avcodec_open2", unsafe {
            ffi::avcodec_open2(context.raw.as_ptr(), decoder, ptr::null_mut())
        })?;
        if context.negotiation.is_none() {
            let raw = context.get();
            tracing::info!(
                threads = raw.thread_count,
                slice_threads = raw.active_thread_type & ffi::FF_THREAD_SLICE != 0,
                frame_threads = raw.active_thread_type & ffi::FF_THREAD_FRAME != 0,
                "software decoder threading"
            );
        }
        Ok(context)
    }

    /// Returns how many pictures the stream has the decoder hold back for reordering.
    pub(super) fn reorder_depth(&self) -> c_int {
        self.get().has_b_frames
    }

    fn get(&self) -> &ffi::AVCodecContext {
        // SAFETY: the raw context lives as long as `self`, and FFmpeg writes it only in calls
        // that borrow `self` mutably.
        unsafe { self.raw.as_ref() }
    }

    /// Whether FFmpeg refused the backend for the stream's configuration.
    pub(super) fn refused(&self) -> bool {
        self.negotiation
            .as_ref()
            .is_some_and(|negotiation| negotiation.refused.load(Ordering::Relaxed))
    }

    /// Sends `data`, an access unit, to the decoder, which hands `pts` out with its picture.
    ///
    /// The decoder has room for the unit once [`receive`](Self::receive) has returned `false`
    /// after the one before, and refuses it otherwise.
    pub(super) fn send(&mut self, data: &[u8], pts: i64) -> Result<(), DecodeError> {
        self.packet.fill(data, pts)?;
        // SAFETY: the context is open, and the packet holds the unit with its padding; FFmpeg
        // takes a reference of its own to the unit rather than keep the packet.
        check("avcodec_send_packet", unsafe {
            ffi::avcodec_send_packet(self.raw.as_ptr(), self.packet.as_ptr())
        })
    }

    /// Replaces `newest` with the next picture the decoder has completed, or returns `false`
    /// and leaves it as it is when there is none.
    ///
    /// The next call gives the replaced picture's hardware surface back to the decoder's pool,
    /// before the decoder needs one.
    pub(super) fn receive(&mut self, newest: &mut Option<Frame>) -> Result<bool, DecodeError> {
        // SAFETY: the context is open, and nothing refers to the frame, whose old picture
        // FFmpeg gives back before it writes the next one there.
        let code = unsafe { ffi::avcodec_receive_frame(self.raw.as_ptr(), self.received.as_ptr()) };
        if code == ffi::AVERROR(ffi::EAGAIN) || code == ffi::AVERROR_EOF {
            return Ok(false);
        }
        check("avcodec_receive_frame", code)?;
        // The decoder writes the next picture to the frame of the one replaced, so only a
        // picture that was handed out needs a new one.
        let next = newest.take().map_or_else(Frame::alloc, Ok)?;
        *newest = Some(mem::replace(&mut self.received, next));
        Ok(true)
    }

    /// Makes the decoder fail on a broken slice, which FFmpeg otherwise conceals.
    #[cfg(all(test, not(miri)))]
    pub(super) fn fail_on_broken_slices(&mut self) {
        // SAFETY: nothing else refers to the raw context, whose user may change this flag
        // between calls.
        unsafe { self.raw.as_mut() }.err_recognition |= ffi::AV_EF_EXPLODE;
    }
}

impl Drop for CodecContext {
    fn drop(&mut self) {
        let mut raw = self.raw.as_ptr();
        // SAFETY: the raw context was allocated by `avcodec_alloc_context3` and is owned here;
        // freeing it also releases `hw_device_ctx`.
        // The fields that FFmpeg may still read meanwhile are dropped only after this returns.
        unsafe { ffi::avcodec_free_context(&raw mut raw) };
    }
}

/// The most threads a software decoder slices pictures across, the most FFmpeg recommends.
const MAX_SOFTWARE_THREADS: usize = 16;

/// Returns how many threads a software decoder slices pictures across: every core but one,
/// which stays with the network and the renderer, up to [`MAX_SOFTWARE_THREADS`].
///
/// Slices and wavefronts are decoded in parallel without delaying any picture; a stream of
/// one slice per picture without wavefronts gains nothing from more threads.
fn software_threads() -> c_int {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let threads = cores.saturating_sub(1).clamp(1, MAX_SOFTWARE_THREADS);
    c_int::try_from(threads).unwrap_or(1)
}

/// Returns the pixel format `decoder` produces on a device of `device_type`.
fn hardware_format(
    decoder: *const ffi::AVCodec,
    device_type: ffi::AVHWDeviceType,
) -> Option<ffi::AVPixelFormat> {
    let method = ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX.cast_signed();
    (0..)
        .map_while(|index| {
            // SAFETY: `decoder` is valid; the call returns null past the last configuration.
            unsafe { ffi::avcodec_get_hw_config(decoder, index).as_ref() }
        })
        .find(|config| config.device_type == device_type && config.methods & method != 0)
        .map(|config| config.pix_fmt)
}

/// Picks the backend's hardware format from FFmpeg's offer when the backend accepts the
/// stream, and records whether it does.
///
/// FFmpeg calls this again without the hardware format when setting up hardware frames
/// for the stream fails, so a missing format means the backend cannot take the stream.
unsafe extern "C" fn select_hardware_format(
    context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    if context.is_null() || formats.is_null() {
        return ffi::AVPixelFormat::AV_PIX_FMT_NONE;
    }
    // SAFETY: FFmpeg passes the context this callback was set on, whose `opaque` points at
    // the `Negotiation` of its `CodecContext`, and a list ending in `AV_PIX_FMT_NONE`.
    unsafe {
        let negotiation = &*(*context).opaque.cast::<Negotiation>();
        let mut format = formats;
        while *format != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *format == negotiation.wanted {
                // SAFETY: this is the context's `get_format` callback, and its hardware
                // device is the backend's.
                let accepted = accept_frames(context, negotiation)
                    .inspect_err(|err| tracing::warn!(%err, "the backend refused the stream"));
                negotiation
                    .refused
                    .store(accepted.is_err(), Ordering::Relaxed);
                return if accepted.is_ok() {
                    *format
                } else {
                    ffi::AVPixelFormat::AV_PIX_FMT_NONE
                };
            }
            format = format.add(1);
        }
        negotiation.refused.store(true, Ordering::Relaxed);
    }
    ffi::AVPixelFormat::AV_PIX_FMT_NONE
}

/// Accepts the stream FFmpeg is configuring `context` for when the hardware frames it
/// would decode into hold NV12, the only layout the renderer draws, and sets up the frames
/// of a backend that creates its own.
///
/// FFmpeg creates the same frames itself for the other backends, after this returns.
///
/// # Safety
///
/// `context` must be a codec context inside its `get_format` callback, with the hardware
/// device of the backend `negotiation` belongs to.
unsafe fn accept_frames(
    context: *mut ffi::AVCodecContext,
    negotiation: &Negotiation,
) -> Result<(), DecodeError> {
    let mut raw = ptr::null_mut();
    // SAFETY: the caller passes a context being configured, as this call requires.
    check("avcodec_get_hw_frames_parameters", unsafe {
        ffi::avcodec_get_hw_frames_parameters(
            context,
            (*context).hw_device_ctx,
            negotiation.wanted,
            &raw mut raw,
        )
    })?;
    // `frames` owns the reference from here on, and `raw` stays valid while it lives.
    // SAFETY: the call succeeded, so `raw` is a new reference, which is the caller's to release.
    let frames = unsafe { BufferRef::new(raw, "avcodec_get_hw_frames_parameters") }?;
    // SAFETY: a frames reference's data is its `AVHWFramesContext`.
    let sw_format = unsafe {
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "FFmpeg allocates AVHWFramesContext with av_malloc's maximal alignment"
        )]
        let frames_context = (*raw).data.cast::<ffi::AVHWFramesContext>();
        (*frames_context).sw_format
    };
    if sw_format != ffi::AVPixelFormat::AV_PIX_FMT_NV12 {
        return Err(DecodeError::PixelFormat(sw_format as c_int));
    }
    if let Some(setup) = negotiation.frames {
        // SAFETY: the frames context was just described for the backend's device.
        unsafe { setup(raw) }?;
        // SAFETY: the context is being configured, so its frames reference is FFmpeg's to
        // set and the codec context owns the new one.
        unsafe {
            ffi::av_buffer_unref(&raw mut (*context).hw_frames_ctx);
            (*context).hw_frames_ctx = frames.into_raw();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The callback finds the negotiation after its owner has moved, as it does when `open`
    /// returns, and records there that FFmpeg did not offer the wanted format.
    #[test]
    fn the_callback_reads_a_negotiation_that_moved() {
        let negotiation = Arc::new(Negotiation {
            wanted: ffi::AVPixelFormat::AV_PIX_FMT_VULKAN,
            frames: None,
            refused: AtomicBool::new(false),
        });
        // SAFETY: an `AVCodecContext` is plain data, for which all zeroes is a valid value.
        let mut raw: ffi::AVCodecContext = unsafe { mem::zeroed() };
        raw.opaque = negotiation.as_opaque();
        let moved = std::convert::identity(negotiation);

        let offered = [
            ffi::AVPixelFormat::AV_PIX_FMT_YUV420P,
            ffi::AVPixelFormat::AV_PIX_FMT_NONE,
        ];
        // SAFETY: `opaque` points at the negotiation `moved` keeps, and the list ends in
        // `AV_PIX_FMT_NONE`.
        let chosen = unsafe { select_hardware_format(&raw mut raw, offered.as_ptr()) };
        assert_that!(chosen, eq(ffi::AVPixelFormat::AV_PIX_FMT_NONE));
        assert_that!(moved.refused.load(Ordering::Relaxed), eq(true));
    }

    /// FFmpeg lists the hardware decoders it was built with even without a GPU, and has all of the
    /// system's for both codecs.
    #[test]
    #[cfg_attr(miri, ignore = "FFmpeg lists its decoders")]
    fn ffmpeg_has_the_hardware_decoders() {
        let devices = if cfg!(windows) {
            &[
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
            ][..]
        } else {
            &[
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            ]
        };
        for codec in [
            ffi::AVCodecID::AV_CODEC_ID_H264,
            ffi::AVCodecID::AV_CODEC_ID_HEVC,
        ] {
            // SAFETY: the call takes any codec and returns a static descriptor or null.
            let decoder = unsafe { ffi::avcodec_find_decoder(codec) };
            assert_that!(decoder.is_null(), eq(false));
            for &device in devices {
                assert_that!(
                    hardware_format(decoder, device),
                    some(anything()),
                    "{codec:?} on {device:?}"
                );
            }
        }
    }
}
