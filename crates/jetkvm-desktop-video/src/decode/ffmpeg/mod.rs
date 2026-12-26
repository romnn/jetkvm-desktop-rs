//! Decoding on Linux and Windows through FFmpeg: in hardware with the platform's backends, and
//! in software, which every build has.
//!
//! The decoder walks the backends in the order it prefers them: `vulkan`, which keeps each
//! picture on the GPU, then the platform's hardware backends that read each picture back,
//! those of `linux` or `windows`, then `software`, FFmpeg's own decoders on the CPU.
//! The hardware backends are skipped when the context allows no hardware.
//! [`Fallback`] decides when the next backend takes over: at once when a backend does not
//! open or cannot take the stream's format, and after three failed restarts in a row
//! otherwise; the last backend gives way only to a stream it cannot take.
//!
//! The decoder owns recovery, and a decoder never spans a gap: after lost access units, a
//! skipped picture, a failed decode or a new sequence it skips pictures until the next
//! random-access picture, which opens a fresh decoder; the old one stays only to hand out a
//! picture it completed.
//! Every picture goes to FFmpeg with the chain of parameter sets it uses whenever FFmpeg
//! was not sent that chain last.

mod host;
mod owned;
mod software;
mod visible;

cfg_select! {
    feature = "vulkan" => {
        mod vulkan;
    }
    _ => {
        mod vulkan_disabled;
        use vulkan_disabled as vulkan;
    }
}

// The backends that read each picture back to host memory.
#[cfg(any(windows, feature = "nvdec", feature = "vaapi"))]
mod readback;

cfg_select! {
    target_os = "linux" => {
        mod linux;
        use linux as system;
    }
    windows => {
        mod windows;
        use windows as system;
    }
}

use std::ffi::c_int;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use jetkvm_desktop_ffmpeg_sys as ffi;

use self::owned::{BufferRef, CodecContext, Frame, Packet, check, ffmpeg_error};
use crate::decode::Acceleration;
use crate::decode::annex_b::FirstSlice;
use crate::decode::fallback::{Active, Fallback};
use crate::decode::stream::Feed;
use crate::frame::{AccessUnit, Codec, DecodedFrame, Picture};

pub(crate) use self::host::HostPicture;
pub(crate) use self::vulkan::GpuPicture;
pub use self::vulkan::{VideoContext, request_device};

/// A decoding failure.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// No backend decodes the stream's configuration.
    #[error("no backend decodes this {codec:?} stream")]
    Unsupported {
        /// The stream's codec.
        codec: Codec,
    },
    /// FFmpeg failed at the named step.
    #[error("{step} failed: {message}")]
    Ffmpeg {
        /// The FFmpeg call.
        step: &'static str,
        /// FFmpeg's description of the error.
        message: String,
    },
    /// A system library the backend loads when it opens is missing or does not load.
    #[error("{library} did not load: {message}")]
    Library {
        /// The library's file name.
        library: String,
        /// The dynamic loader's description of the error.
        message: String,
    },
    /// A GPU call failed while handing a picture to the renderer.
    #[error("{step} failed: {message}")]
    Gpu {
        /// The GPU call.
        step: &'static str,
        /// The driver's description of the error.
        message: String,
    },
    /// The decoder returned a pixel format the renderer does not draw.
    #[error("unsupported decoded pixel format {0}")]
    PixelFormat(i32),
    /// A decoded picture's planes do not lie within its buffers or its pool.
    #[error("the decoded picture's planes do not fit its buffers")]
    PictureLayout,
    /// The decoder completed no picture for more access units in a row than the stream
    /// may hold back.
    #[error("the decoder returned no picture for a whole access unit")]
    NoPicture,
    /// A picture uses a parameter set the stream has not carried.
    #[error("a picture refers to a parameter set the stream has not carried")]
    MissingParameterSets,
    /// A NAL unit header ends early, or names an ID outside its range.
    #[error("malformed NAL unit header")]
    MalformedStream,
    /// An access unit holds slices of a picture without its first, so the picture is lost.
    #[error("an access unit holds slices of a picture without its first")]
    PartialPicture,
}

/// One way to run FFmpeg's decoder and hand its pictures to the renderer.
trait Backend: Send {
    /// Names the backend in logs and the HUD.
    fn name(&self) -> &'static str;

    /// Whether the backend can decode `codec` at all, as far as is known before FFmpeg
    /// opens a decoder.
    fn decodes(&self, _codec: Codec) -> bool {
        true
    }

    /// Creates the hardware device a decoder of the backend runs on, or returns `None` for
    /// a backend that decodes on the CPU.
    fn hardware(&self) -> Result<Option<Hardware>, DecodeError>;

    /// Turns a decoded frame into a picture for the renderer.
    fn picture(&mut self, frame: Frame) -> Result<Picture, DecodeError>;
}

/// The FFmpeg hardware device a decoder runs on.
struct Hardware {
    device_type: ffi::AVHWDeviceType,
    device: BufferRef,
    /// How the backend sets up the hardware frames FFmpeg decodes a stream into, or `None`
    /// to leave them to FFmpeg.
    frames: Option<FramesSetup>,
}

/// Initializes `frames`, the hardware frames FFmpeg describes for a stream, the way the
/// backend needs them, and refuses frames the backend cannot hand to the renderer.
///
/// # Safety
///
/// `frames` must be a frames context `avcodec_get_hw_frames_parameters` returned for the
/// backend's device and nothing initialized yet.
type FramesSetup = unsafe fn(frames: *mut ffi::AVBufferRef) -> Result<(), DecodeError>;

/// Returns the backends that can run here, in the order the decoder prefers them: unless
/// `video` allows no hardware, Vulkan video and then the platform's, and software last.
fn backends(video: &VideoContext) -> Vec<Box<dyn Backend>> {
    let mut backends: Vec<Box<dyn Backend>> = Vec::new();
    if video.acceleration() == Acceleration::Hardware {
        backends.extend(vulkan::backend(video));
        backends.extend(system::readback_backends());
    }
    backends.push(Box::new(software::Software));
    backends
}

pub(crate) struct Decoder {
    /// The backends, which one decodes, and the decoder open on it; none takes pictures
    /// until a random-access picture opens one, at the start and after every gap.
    fallback: Fallback<Box<dyn Backend>, OpenDecoder>,
    /// The stream's parameter sets, for its codec.
    feed: Option<Feed>,
    /// Gains one for each picture FFmpeg completes.
    pictures: Arc<AtomicU64>,
}

impl Decoder {
    pub(crate) fn with_context(video: &VideoContext, pictures: Arc<AtomicU64>) -> Self {
        Self {
            fallback: Fallback::new(backends(video)),
            feed: None,
            pictures,
        }
    }

    pub(crate) fn needs_keyframe(&self) -> bool {
        !self.fallback.is_open() && !self.fallback.exhausted()
    }

    pub(crate) fn backend(&self) -> Option<&'static str> {
        self.fallback.active().map(|active| active.backend.name())
    }

    pub(crate) fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // The pictures after a loss may depend on lost ones, whatever this unit carries, so
        // decoding starts afresh at the next random-access picture.
        if unit.after_loss {
            self.fallback.retire();
        }
        let decoded = self.decode_unit(unit);
        if decoded.is_err() {
            // Decoding starts afresh at the next random-access picture.
            self.fallback.retire();
        }
        decoded
    }

    pub(crate) fn skip(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // The pictures after a loss before this unit, or after its skipped picture, may
        // depend on what is missing, so decoding starts afresh at the next random-access
        // picture; the loss counts even when the unit cannot be read.
        if unit.after_loss {
            self.fallback.retire();
        }
        // Only a unit read to hold no coded samples skips no picture; one that cannot be
        // read may have held one, and one with slices but not the first held one.
        let taken = self.take_in(unit.codec, unit.data);
        if !matches!(taken, Ok(None)) {
            self.fallback.retire();
        }
        taken.map(drop)
    }

    /// Takes in the parameter sets of `data`, an access unit of `codec`, and returns the
    /// first slice of its picture, or `None` when it holds no coded samples.
    fn take_in(&mut self, codec: Codec, data: &[u8]) -> Result<Option<FirstSlice>, DecodeError> {
        // A new codec needs a new decoder.
        if self.feed.as_ref().is_some_and(|feed| feed.codec() != codec) {
            self.feed = None;
            self.fallback.retire();
        }
        self.feed
            .get_or_insert_with(|| Feed::new(codec))
            .take_in(data)
    }

    fn decode_unit(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        let AccessUnit {
            codec, data, tag, ..
        } = unit;
        if data.is_empty() {
            return Ok(());
        }
        let Some(slice) = self.take_in(codec, data)? else {
            return Ok(());
        };
        let feed = self.feed.get_or_insert_with(|| Feed::new(codec));
        // A new sequence counts from its first picture on, so that a decoder no backend
        // took asks for a keyframe of the new sequence at once.
        let chain = feed.chain(slice);
        if let Ok(chain) = chain {
            self.fallback.sequence(chain.sequence());
        }
        // Without a decoder that takes pictures, FFmpeg is sent only a picture decoding can
        // start at, which opens a fresh one.
        if !self.fallback.is_open() && !slice.random_access() {
            return Ok(());
        }
        chain?;
        if !self.fallback.is_open() {
            if !open(&mut self.fallback, codec, tag)? {
                return Ok(());
            }
            feed.decoder_opened();
        } else if !self.fallback.admits(slice.kind) {
            return Ok(());
        }
        let packet = feed.packet(slice, data)?;
        let Some(Active { decoder: open, .. }) = self.fallback.active_mut() else {
            return Ok(());
        };
        let sent = open.send(&packet, tag, &self.pictures);
        let refused = open.refused();
        if let Err(err) = &sent {
            let backend = self.fallback.backend().map(|backend| backend.name());
            tracing::warn!(%err, ?backend, ?codec, refused, "decoding failed on the backend");
            // A refused hardware format proves the backend cannot take the stream; any
            // other failure only counts against it.
            if refused {
                self.fallback.incompatible();
            } else {
                self.fallback.failed();
            }
        }
        sent
    }

    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let Some(Active { backend, decoder }) = self.fallback.hand_out() else {
            return Ok(None);
        };
        let name = backend.name();
        let picture = decoder.take_picture(backend.as_mut());
        match &picture {
            Ok(frame) => self
                .fallback
                .handed_out(frame.as_ref().and_then(DecodedFrame::tag)),
            Err(err) => {
                tracing::warn!(%err, backend = name, "handing a picture out failed");
                // A picture in a format the renderer does not take proves the backend
                // cannot take the stream; any other failure only counts against it.
                if matches!(err, DecodeError::PixelFormat(_)) {
                    self.fallback.hand_out_incompatible();
                } else {
                    self.fallback.hand_out_failed();
                }
            }
        }
        picture
    }
}

/// Opens a fresh decoder for `codec` at the random-access picture tagged `tag`, on the
/// current backend of `fallback` or on the next ones as each proves unable to; returns
/// `false`, quietly, once no backend takes the stream.
///
/// A decoder still holding a picture from before goes first, so two never hold the
/// hardware at once.
///
/// # Errors
///
/// Returns [`DecodeError`] when the last backend does not open, or the last that could
/// does not take the stream.
fn open(
    fallback: &mut Fallback<Box<dyn Backend>, OpenDecoder>,
    codec: Codec,
    tag: u64,
) -> Result<bool, DecodeError> {
    fallback.close();
    while let Some(backend) = fallback.backend() {
        let name = backend.name();
        match OpenDecoder::open(codec, backend.as_ref()) {
            Ok(open) => {
                tracing::info!(backend = name, ?codec, "decoder open");
                fallback.install(open, tag);
                return Ok(true);
            }
            Err(err) => {
                tracing::info!(%err, backend = name, "backend unavailable");
                let next = if matches!(err, DecodeError::Unsupported { .. }) {
                    fallback.incompatible()
                } else {
                    fallback.unopened()
                };
                if !next {
                    return Err(err);
                }
            }
        }
    }
    Ok(false)
}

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

/// An open FFmpeg decoder, on one backend's hardware device or on the CPU.
struct OpenDecoder {
    codec_context: CodecContext,
    /// Read by `select_hardware_format` through the context's `opaque`, for a decoder on a
    /// hardware device; boxed so its address stays fixed, and declared after the context so
    /// it outlives it.
    negotiation: Option<Box<Negotiation>>,
    packet: Packet,
    /// Where the decoder writes each picture it completes.
    received: Frame,
    /// The newest completed picture, still on the hardware, or an empty frame.
    newest: Frame,
    /// The picture units sent in a row since the decoder last completed a picture.
    unanswered: c_int,
}

impl OpenDecoder {
    fn open(codec: Codec, backend: &dyn Backend) -> Result<Self, DecodeError> {
        let codec_id = match codec {
            Codec::H264 => ffi::AVCodecID::AV_CODEC_ID_H264,
            Codec::H265 => ffi::AVCodecID::AV_CODEC_ID_HEVC,
        };
        // SAFETY: `avcodec_find_decoder` returns a static descriptor or null.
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
                (Some(device), Some(Box::new(negotiation)))
            }
            None => (None, None),
        };
        let context = Self {
            codec_context: CodecContext::alloc(decoder)?,
            negotiation,
            packet: Packet::alloc()?,
            received: Frame::alloc()?,
            newest: Frame::alloc()?,
            unanswered: 0,
        };
        // SAFETY: the context is freshly allocated and exclusively owned.
        // A device reference moves into it, and freeing the context releases it.
        // `opaque` points at the boxed negotiation, which outlives the context.
        unsafe {
            let raw = &mut *context.codec_context.as_ptr();
            // Output each picture as soon as it is decoded, without reordering delay; this
            // also keeps FFmpeg from threading over frames, which would delay each picture.
            raw.flags |= ffi::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
            // FFmpeg would crop a picture in host memory only as far as its planes stay
            // aligned, dropping a small left crop, and a hardware frame only at the right and
            // the bottom.
            // Left on the frame, all of the cropping is applied by `Visible`, the same way on
            // every backend.
            raw.apply_cropping = 0;
            if let (Some(device), Some(negotiation)) = (device, &context.negotiation) {
                raw.hw_device_ctx = device.into_raw();
                raw.opaque = ptr::from_ref::<Negotiation>(negotiation).cast_mut().cast();
                raw.get_format = Some(select_hardware_format);
                raw.thread_count = 1;
            } else {
                raw.thread_type = ffi::FF_THREAD_SLICE;
                raw.thread_count = software_threads();
            }
        }
        // SAFETY: the context and decoder are valid, and no options are passed.
        check("avcodec_open2", unsafe {
            ffi::avcodec_open2(context.codec_context.as_ptr(), decoder, ptr::null_mut())
        })?;
        if context.negotiation.is_none() {
            let raw = context.codec_context.get();
            tracing::info!(
                threads = raw.thread_count,
                slice_threads = raw.active_thread_type & ffi::FF_THREAD_SLICE != 0,
                frame_threads = raw.active_thread_type & ffi::FF_THREAD_FRAME != 0,
                "software decoder threading"
            );
        }
        Ok(context)
    }

    /// Whether FFmpeg refused the backend for the stream's configuration.
    fn refused(&self) -> bool {
        self.negotiation
            .as_ref()
            .is_some_and(|negotiation| negotiation.refused.load(Ordering::Relaxed))
    }

    /// Decodes `data`, an access unit tagged `tag`, keeping the newest picture it completes
    /// and counting each in `pictures`.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::NoPicture`] once more units in a row than the stream may hold
    /// back for reordering completed no picture.
    fn send(&mut self, data: &[u8], tag: u64, pictures: &AtomicU64) -> Result<(), DecodeError> {
        self.packet.fill(data)?;
        // FFmpeg hands the timestamp of the packet that carried a picture out with the
        // picture.
        // SAFETY: `self.packet` is exclusively owned and valid.
        unsafe { (*self.packet.as_ptr()).pts = tag.cast_signed() };
        let before = pictures.load(Ordering::Relaxed);
        let result = self.send_and_drain(pictures);
        // SAFETY: `self.packet` is exclusively owned and valid.
        unsafe { ffi::av_packet_unref(self.packet.as_ptr()) };
        result?;
        if pictures.load(Ordering::Relaxed) == before {
            self.unanswered += 1;
        } else {
            self.unanswered = 0;
        }
        // With the low-delay flag and no frame threading, FFmpeg holds pictures back only
        // as far as the stream's reorder depth asks, which it keeps in `has_b_frames`.
        if self.unanswered > self.codec_context.get().has_b_frames {
            return Err(DecodeError::NoPicture);
        }
        Ok(())
    }

    /// Sends the packet and drains every completed picture, retrying the send once when
    /// FFmpeg asks for its output to be drained first.
    fn send_and_drain(&mut self, pictures: &AtomicU64) -> Result<(), DecodeError> {
        // SAFETY: the codec context and packet are valid and exclusively owned here.
        let sent =
            unsafe { ffi::avcodec_send_packet(self.codec_context.as_ptr(), self.packet.as_ptr()) };
        if sent == ffi::AVERROR(ffi::EAGAIN) {
            self.drain_frames(pictures)?;
            // SAFETY: as above.
            let retry = unsafe {
                ffi::avcodec_send_packet(self.codec_context.as_ptr(), self.packet.as_ptr())
            };
            check("avcodec_send_packet", retry)?;
        } else {
            check("avcodec_send_packet", sent)?;
        }
        self.drain_frames(pictures)
    }

    /// Drains every picture the decoder has completed, counting each in `pictures`; only the
    /// newest is kept.
    fn drain_frames(&mut self, pictures: &AtomicU64) -> Result<(), DecodeError> {
        loop {
            // SAFETY: the context and the scratch frame are valid and owned here.
            let received = unsafe {
                ffi::avcodec_receive_frame(self.codec_context.as_ptr(), self.received.as_ptr())
            };
            if received == ffi::AVERROR(ffi::EAGAIN) || received == ffi::AVERROR_EOF {
                return Ok(());
            }
            if received < 0 {
                return Err(ffmpeg_error("avcodec_receive_frame", received));
            }
            // SAFETY: both frames are valid.
            // Unreferencing the older picture returns its hardware surface to the
            // decoder's pool, and moving leaves `received` empty.
            unsafe {
                ffi::av_frame_unref(self.newest.as_ptr());
                ffi::av_frame_move_ref(self.newest.as_ptr(), self.received.as_ptr());
            }
            pictures.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Hands the newest picture to the renderer through `backend`.
    fn take_picture(
        &mut self,
        backend: &mut dyn Backend,
    ) -> Result<Option<DecodedFrame>, DecodeError> {
        if self.newest.is_empty() {
            return Ok(None);
        }
        let frame = self.newest.take()?;
        let pts = frame.get().pts;
        let tag = (pts != ffi::AV_NOPTS_VALUE).then_some(pts.cast_unsigned());
        let picture = backend.picture(frame)?;
        Ok(Some(DecodedFrame { picture, tag }))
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
    // the `Negotiation` of its `OpenDecoder`, and a list ending in `AV_PIX_FMT_NONE`.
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
    let frames = BufferRef::new(raw, "avcodec_get_hw_frames_parameters")?;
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

// These tests decode with FFmpeg, which Miri cannot call.
#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::sync::atomic::AtomicUsize;

    /// The FFmpeg linked has every hardware decoder of the system for both codecs, which it
    /// lists on a machine without a GPU too.
    #[test]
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

    /// Empty access units are ignored instead of flushing the decoder into EOF.
    #[test]
    fn empty_access_unit_is_ignored() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::default(), Arc::default());
        decoder.decode(AccessUnit {
            codec: Codec::H265,
            data: &[],
            after_loss: false,
            tag: 0,
        })?;
        assert_that!(decoder.take_picture()?, none());
        Ok(())
    }

    /// Pictures before the first random-access picture are skipped without opening any
    /// hardware, and the decoder asks for a keyframe meanwhile.
    #[test]
    fn dependent_pictures_wait_for_random_access() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::default(), Arc::default());
        // A TRAIL_R slice depends on pictures the decoder never saw.
        decoder.decode(AccessUnit {
            codec: Codec::H265,
            data: &[0, 0, 1, 0x02, 0x01, 0xdd],
            after_loss: false,
            tag: 0,
        })?;
        assert_that!(decoder.fallback.is_open(), eq(false));
        assert_that!(decoder.needs_keyframe(), eq(true));
        Ok(())
    }

    /// A loss reported on a unit that carries only parameter sets still makes the decoder
    /// wait for a random-access picture, so the next dependent picture is not decoded
    /// against the references the loss broke.
    #[test]
    fn loss_on_a_unit_without_a_picture_starts_recovery() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.decode(unit(Codec::H264, &H264_SEQUENCE, 0))?;
        decoder.decode(unit(Codec::H264, &H264_PICTURE, 1))?;
        assert_that!(decoder.needs_keyframe(), eq(false));
        decoder.decode(AccessUnit {
            after_loss: true,
            ..unit(Codec::H264, &H264_SEQUENCE, 2)
        })?;
        assert_that!(decoder.needs_keyframe(), eq(true));
        Ok(())
    }

    /// A loss ends the open decoder's run: it still hands out the picture it completed,
    /// and the next keyframe opens a fresh decoder rather than reach the old one.
    #[test]
    fn a_loss_closes_the_decoder_and_the_keyframe_opens_a_fresh_one() -> googletest::Result<()> {
        let opens = Arc::new(AtomicUsize::new(0));
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.fallback = Fallback::new(vec![Box::new(Counted(Arc::clone(&opens)))]);
        decoder.decode(unit(Codec::H265, &H265_SEQUENCE, 0))?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 1))?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 2))?;
        assert_that!(opens.load(Ordering::Relaxed), eq(1));
        decoder.decode(AccessUnit {
            after_loss: true,
            ..unit(Codec::H265, &H265_SEQUENCE, 3)
        })?;
        assert_that!(decoder.fallback.is_open(), eq(false));
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(eq(2))
        );
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 4))?;
        assert_that!(opens.load(Ordering::Relaxed), eq(2));
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(eq(4))
        );
        Ok(())
    }

    /// A software backend that counts the decoders opened on it.
    struct Counted(Arc<AtomicUsize>);

    impl Backend for Counted {
        fn name(&self) -> &'static str {
            "counted"
        }

        fn hardware(&self) -> Result<Option<Hardware>, DecodeError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(None)
        }

        fn picture(&mut self, frame: Frame) -> Result<Picture, DecodeError> {
            Ok(Picture::Host(HostPicture::new(frame)?))
        }
    }

    /// The software backend decodes both codecs into planar pictures the renderer draws,
    /// and names itself.
    #[test]
    fn software_backend_hands_out_planar_pictures() -> googletest::Result<()> {
        for (codec, sequence, picture) in [
            (Codec::H264, &H264_SEQUENCE[..], &H264_PICTURE[..]),
            (Codec::H265, &H265_SEQUENCE[..], &H265_PICTURE[..]),
        ] {
            let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
            for (tag, data) in [(0, sequence), (1, picture)] {
                decoder.decode(AccessUnit {
                    codec,
                    data,
                    after_loss: false,
                    tag,
                })?;
            }
            assert_that!(decoder.backend(), some(eq("software")));
            let frame = decoder.take_picture()?.or_fail()?;
            assert_that!(frame.tag(), some(eq(1)));
            let Picture::Host(host) = &frame.picture else {
                return fail!("not a host picture");
            };
            assert_that!(host.planes().layout(), eq(crate::frame::Layout::Planar));
            assert_that!(
                host.size(),
                eq(crate::frame::FrameSize {
                    width: 16,
                    height: 16
                })
            );
        }
        Ok(())
    }

    /// Returns `data` as the access unit tagged `tag`, after no loss.
    fn unit(codec: Codec, data: &[u8], tag: u64) -> AccessUnit<'_> {
        AccessUnit {
            codec,
            data,
            after_loss: false,
            tag,
        }
    }

    /// A unit whose picture is skipped still delivers its parameter sets, so the keyframe
    /// after it that uses them decodes.
    #[test]
    fn skipped_unit_keeps_its_parameter_sets() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.skip(unit(Codec::H264, &H264_SEQUENCE, 0))?;
        assert_that!(decoder.needs_keyframe(), eq(true));
        decoder.decode(unit(Codec::H264, &H264_PICTURE, 1))?;
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(eq(1))
        );
        Ok(())
    }

    /// The keyframe after a skipped picture ends the recovery it started, and nothing
    /// carries the skip over to the pictures after that keyframe.
    #[test]
    fn keyframe_after_a_skip_ends_recovery() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.decode(unit(Codec::H265, &H265_SEQUENCE, 0))?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 1))?;
        decoder.skip(unit(Codec::H265, &H265_PICTURE, 2))?;
        assert_that!(decoder.needs_keyframe(), eq(true));
        decoder.decode(AccessUnit {
            after_loss: true,
            ..unit(Codec::H265, &H265_PICTURE, 3)
        })?;
        assert_that!(decoder.needs_keyframe(), eq(false));
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(eq(3))
        );
        Ok(())
    }

    /// A loss before an expired unit counts even when the unit cannot be read.
    #[test]
    fn a_loss_before_an_unreadable_expired_unit_counts() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.decode(unit(Codec::H265, &H265_SEQUENCE, 0))?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 1))?;
        assert_that!(decoder.needs_keyframe(), eq(false));
        // An SPS that ends right after its header.
        let truncated = [0x00, 0x00, 0x00, 0x01, 0x42, 0x01];
        let skipped = decoder.skip(AccessUnit {
            after_loss: true,
            ..unit(Codec::H265, &truncated, 2)
        });
        assert_that!(skipped, err(anything()));
        assert_that!(decoder.needs_keyframe(), eq(true));
        Ok(())
    }

    /// An expired unit that cannot be read ends the decoder's run even without a loss
    /// before it, as it may have held a picture.
    #[test]
    fn an_unreadable_expired_unit_ends_the_run() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.decode(unit(Codec::H265, &H265_SEQUENCE, 0))?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 1))?;
        assert_that!(decoder.needs_keyframe(), eq(false));
        // An SPS that ends right after its header.
        let truncated = [0x00, 0x00, 0x00, 0x01, 0x42, 0x01];
        let skipped = decoder.skip(unit(Codec::H265, &truncated, 2));
        assert_that!(skipped, err(anything()));
        assert_that!(decoder.needs_keyframe(), eq(true));
        Ok(())
    }

    /// An expired unit with a later slice of a picture but not its first ends the
    /// decoder's run, as the picture is lost.
    #[test]
    fn an_expired_unit_without_its_first_slice_ends_the_run() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.decode(unit(Codec::H265, &H265_SEQUENCE, 0))?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 1))?;
        assert_that!(decoder.needs_keyframe(), eq(false));
        // TRAIL_R whose `first_slice_segment_in_pic_flag` is 0.
        let later = [0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0x7f];
        let skipped = decoder.skip(unit(Codec::H265, &later, 2));
        assert_that!(skipped, err(matches_pattern!(DecodeError::PartialPicture)));
        assert_that!(decoder.needs_keyframe(), eq(true));
        Ok(())
    }

    /// An H.264 SPS, PPS and IDR picture of 16 x 16 pixels, whose SPS crops two columns at
    /// the left and two rows at the top, made with FFmpeg's `h264_metadata` filter.
    const H264_CROPPED: [u8; 44] = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x0a, 0xda, 0x7d, 0x57, 0x01, 0x10, 0x00, 0x00,
        0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x20, 0xf1, 0x22, 0x6a, 0x00, 0x00, 0x00, 0x01,
        0x68, 0xce, 0x0f, 0xc8, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x3a, 0x26, 0x28, 0x0e,
    ];

    /// The software decoder leaves the cropping on the picture, which applies the two
    /// columns at the left that FFmpeg would drop to keep its planes aligned.
    #[test]
    fn software_picture_is_cropped_at_the_left_and_top() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.decode(unit(Codec::H264, &H264_CROPPED, 0))?;
        let frame = decoder.take_picture()?.or_fail()?;
        assert_that!(
            frame.size(),
            eq(crate::frame::FrameSize {
                width: 14,
                height: 14
            })
        );
        Ok(())
    }

    /// A software backend under a name of its own, to tell backends apart.
    struct Named(&'static str);

    impl Backend for Named {
        fn name(&self) -> &'static str {
            self.0
        }

        fn hardware(&self) -> Result<Option<Hardware>, DecodeError> {
            Ok(None)
        }

        fn picture(&mut self, frame: Frame) -> Result<Picture, DecodeError> {
            Ok(Picture::Host(HostPicture::new(frame)?))
        }
    }

    /// Returns a decoder with the backends `names`, in their order, that has taken in the
    /// H.265 frame's parameter sets.
    fn decoder_with(names: &[&'static str]) -> googletest::Result<Decoder> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        let backends = names
            .iter()
            .map(|&name| Box::new(Named(name)) as Box<dyn Backend>)
            .collect();
        decoder.fallback = Fallback::new(backends);
        decoder.decode(unit(Codec::H265, &H265_SEQUENCE, 0))?;
        Ok(decoder)
    }

    /// Restarts at the keyframe tagged `tag`, hands its picture out, and then fails on a
    /// broken keyframe.
    ///
    /// FFmpeg conceals broken slices unless told to fail on them, which here stands in for
    /// a backend that fails.
    fn restart_and_fail(decoder: &mut Decoder, tag: u64) -> googletest::Result<()> {
        decoder.decode(unit(Codec::H265, &H265_PICTURE, tag))?;
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(eq(tag))
        );
        let open = decoder.fallback.active_mut().or_fail()?.decoder;
        // SAFETY: the context is open and owned by the decoder, and nothing else uses it.
        unsafe {
            (*open.codec_context.as_ptr()).err_recognition |= ffi::AV_EF_EXPLODE;
        }
        verify_that!(
            decoder.decode(unit(Codec::H265, &H265_BROKEN_PICTURE, tag + 1)),
            err(anything())
        )
    }

    /// Returns the name of the backend the next decoder opens on.
    fn current(decoder: &Decoder) -> Option<&'static str> {
        decoder.fallback.backend().map(|backend| backend.name())
    }

    /// One broken keyframe neither moves a backend on nor ends the last one, which decodes
    /// again at the next keyframe.
    #[test]
    fn one_broken_keyframe_keeps_the_backend() -> googletest::Result<()> {
        for names in [&["first", "last"][..], &["last"]] {
            let mut decoder = decoder_with(names)?;
            restart_and_fail(&mut decoder, 1)?;
            assert_that!(decoder.needs_keyframe(), eq(true));
            assert_that!(current(&decoder), some(eq(names[0])));
            decoder.decode(unit(Codec::H265, &H265_PICTURE, 3))?;
            assert_that!(decoder.backend(), some(eq(names[0])));
        }
        Ok(())
    }

    /// A backend that hands out the keyframes it restarts at but fails on what follows
    /// gives way after three restarts, while the last backend never does.
    #[test]
    fn three_failed_restarts_move_on() -> googletest::Result<()> {
        let mut decoder = decoder_with(&["first", "last"])?;
        for tag in [1, 3, 5] {
            restart_and_fail(&mut decoder, tag)?;
        }
        assert_that!(current(&decoder), some(eq("last")));
        for tag in [7, 9, 11, 13] {
            restart_and_fail(&mut decoder, tag)?;
        }
        assert_that!(current(&decoder), some(eq("last")));
        assert_that!(decoder.needs_keyframe(), eq(true));
        Ok(())
    }

    /// A unit that should give a picture and gives none counts as a failed restart and
    /// asks for a keyframe.
    #[test]
    fn a_unit_without_a_picture_fails() -> googletest::Result<()> {
        let mut decoder = decoder_with(&["first", "last"])?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 1))?;
        assert_that!(
            decoder.decode(unit(Codec::H265, &H265_BROKEN_PICTURE, 2)),
            err(pat!(DecodeError::NoPicture))
        );
        assert_that!(decoder.needs_keyframe(), eq(true));
        assert_that!(decoder.fallback.is_open(), eq(false));
        assert_that!(current(&decoder), some(eq("first")));
        Ok(())
    }

    /// A stream that holds a picture back for reordering gives none for its first unit,
    /// which is no failure.
    #[test]
    fn reordering_delay_is_no_failure() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.decode(unit(Codec::H264, &H264_REORDERED_KEYFRAME, 0))?;
        assert_that!(decoder.take_picture()?, none());
        assert_that!(decoder.needs_keyframe(), eq(false));
        decoder.decode(unit(Codec::H264, &H264_REORDERED_PREDICTED, 1))?;
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(eq(0))
        );
        Ok(())
    }

    /// A new sequence goes back to the first backend.
    #[test]
    fn a_new_sequence_goes_back_to_the_first_backend() -> googletest::Result<()> {
        let mut decoder = decoder_with(&["first", "last"])?;
        for tag in [1, 3, 5] {
            restart_and_fail(&mut decoder, tag)?;
        }
        assert_that!(current(&decoder), some(eq("last")));
        decoder.decode(unit(Codec::H264, &H264_SEQUENCE, 7))?;
        decoder.decode(unit(Codec::H264, &H264_PICTURE, 8))?;
        assert_that!(decoder.backend(), some(eq("first")));
        Ok(())
    }

    /// An expired unit of parameter sets alone loses no picture, so decoding goes on, unless
    /// a loss came before it.
    #[test]
    fn expired_parameter_sets_start_no_recovery() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.decode(unit(Codec::H265, &H265_SEQUENCE, 0))?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 1))?;
        decoder.skip(unit(Codec::H265, &H265_SEQUENCE, 2))?;
        assert_that!(decoder.needs_keyframe(), eq(false));
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(eq(1))
        );
        decoder.skip(AccessUnit {
            after_loss: true,
            ..unit(Codec::H265, &H265_SEQUENCE, 3)
        })?;
        assert_that!(decoder.needs_keyframe(), eq(true));
        Ok(())
    }

    /// A decoder that starts at a CRA picture skips the RASL picture after it, which refers
    /// to pictures it never had, decodes the trailing picture after that, and asks for no
    /// keyframe.
    #[test]
    fn a_start_at_a_cra_picture_skips_its_rasl_pictures() -> googletest::Result<()> {
        let pictures = Arc::new(AtomicU64::new(0));
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::clone(&pictures));
        decoder.decode(unit(Codec::H265, &H265_CRA, 0))?;
        decoder.decode(unit(Codec::H265, &H265_RASL, 1))?;
        assert_that!(decoder.needs_keyframe(), eq(false));
        for (tag, trailing) in (2..).zip(H265_TRAILING) {
            decoder.decode(unit(Codec::H265, trailing, tag))?;
        }
        assert_that!(decoder.needs_keyframe(), eq(false));
        // The stream holds two pictures back for reordering, so of the five pictures sent
        // three are out, the newest a trailing one.
        assert_that!(pictures.load(Ordering::Relaxed), eq(3));
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(ge(2))
        );
        Ok(())
    }

    /// The parameter sets and the CRA picture that opens the second group of pictures of a
    /// 64x64 grey stream that x265 encoded with open groups of pictures and B-frames.
    const H265_CRA: [u8; 116] = [
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x90, 0x09, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x20, 0x81, 0x05, 0x96, 0x56, 0x4a, 0xbc, 0xaf, 0x01,
        0x68, 0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0x00, 0x00,
        0x00, 0x01, 0x44, 0x01, 0xc1, 0x73, 0xd1, 0x89, 0x00, 0x00, 0x01, 0x2a, 0x01, 0xac, 0x14,
        0x4a, 0x49, 0xc6, 0x08, 0xf4, 0x70, 0xee, 0x24, 0x13, 0xc4, 0x59, 0x05, 0x2d, 0xa9, 0xa1,
        0x49, 0x72, 0x80, 0x9c, 0xd0, 0x79, 0x3e, 0x90, 0x97, 0xfb, 0xf0,
    ];
    /// The RASL picture after that CRA picture, which refers to the group before it.
    const H265_RASL: [u8; 23] = [
        0x00, 0x00, 0x00, 0x01, 0x10, 0x01, 0xe0, 0x82, 0x2f, 0x5f, 0xdc, 0x61, 0x49, 0x12, 0xb0,
        0x8c, 0x66, 0x03, 0x62, 0x05, 0x74, 0x08, 0xf8,
    ];
    /// The trailing pictures after that RASL picture, to the end of the stream.
    const H265_TRAILING: [&[u8]; 4] = [
        &[
            0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xd0, 0x41, 0x5f, 0x84, 0x31, 0x8e, 0x11, 0x4b,
            0xf9, 0x8a, 0xe8, 0xc7, 0x77, 0xc0, 0x9f, 0x8a, 0x82,
        ],
        &[
            0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xe0, 0xe4, 0x97, 0xe1, 0x84, 0x84, 0x4a, 0xc0,
            0x8d, 0xca, 0x03, 0x2a, 0x04, 0xdc, 0x08, 0x28,
        ],
        &[
            0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0xe0, 0xc4, 0xff, 0xfa, 0x2c, 0x29, 0x22, 0x56,
            0x8c, 0x66, 0x03, 0x62, 0x05, 0x74, 0x08, 0xf8,
        ],
        &[
            0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xd0, 0x48, 0x9f, 0x5f, 0x71, 0x0c, 0x06, 0x3a,
            0x45, 0x2c, 0xf9, 0x8a, 0xe8, 0xc7, 0x77, 0xc0, 0x9f, 0x8a, 0x82,
        ],
    ];

    /// The SPS of a 16x16 grey frame as x264 encodes it.
    const H264_SEQUENCE: [u8; 25] = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xc0, 0x0a, 0xda, 0x7b, 0x01, 0x10, 0x00, 0x00, 0x03,
        0x00, 0x10, 0x00, 0x00, 0x03, 0x00, 0x28, 0xf1, 0x22, 0x6a,
    ];
    /// The PPS and the IDR picture of that frame.
    const H264_PICTURE: [u8; 18] = [
        0x00, 0x00, 0x00, 0x01, 0x68, 0xce, 0x0f, 0xc8, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x3a,
        0x26, 0x28, 0x0e,
    ];
    /// The VPS and SPS of a 16x16 grey frame as x265 encodes it.
    const H265_SEQUENCE: [u8; 69] = [
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x04, 0x08, 0x00, 0x00, 0x03,
        0x00, 0x9f, 0xa8, 0x00, 0x00, 0x03, 0x00, 0x00, 0x1e, 0xba, 0x02, 0x40, 0x00, 0x00, 0x00,
        0x01, 0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9f, 0xa8, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0xea, 0xaf, 0x0b, 0xc0, 0x5a, 0x02, 0x00, 0x00,
        0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x32, 0x10,
    ];
    /// The PPS and the IDR picture of that frame.
    const H265_PICTURE: [u8; 22] = [
        0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xc1, 0x73, 0xc0, 0x89, 0x00, 0x00, 0x01, 0x28, 0x01,
        0xad, 0xe0, 0xce, 0x1f, 0xbf, 0x0b, 0x80,
    ];

    /// The SPS, PPS and IDR picture of a 16x16 grey stream that x264 encoded with one
    /// B-frame, so its SPS lets the decoder hold one picture back.
    const H264_REORDERED_KEYFRAME: [u8; 43] = [
        0x00, 0x00, 0x00, 0x01, 0x67, 0x4d, 0x40, 0x0a, 0xf6, 0xf6, 0x02, 0x20, 0x00, 0x00, 0x03,
        0x00, 0x20, 0x00, 0x00, 0x06, 0x41, 0xe2, 0x44, 0xa7, 0x00, 0x00, 0x00, 0x01, 0x68, 0xce,
        0x0f, 0xc8, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x03, 0xa2, 0x62, 0x80, 0xe0,
    ];
    /// The P picture after that keyframe in decoding order.
    const H264_REORDERED_PREDICTED: [u8; 10] =
        [0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x28, 0x02, 0xe9, 0x40];

    /// That frame's PPS and IDR picture with a slice type no decoder knows, 3, in its
    /// slice header.
    const H265_BROKEN_PICTURE: [u8; 22] = [
        0x00, 0x00, 0x00, 0x01, 0x44, 0x01, 0xc1, 0x73, 0xc0, 0x89, 0x00, 0x00, 0x01, 0x28, 0x01,
        0xa4, 0xe0, 0xce, 0x1f, 0xbf, 0x0b, 0x80,
    ];

    /// An H.264 picture whose SPS came in the unit before it decodes, as it reaches FFmpeg
    /// behind its whole chain; FFmpeg refuses a packet of parameter sets alone.
    #[test]
    fn h264_sets_split_across_units_reach_ffmpeg_with_the_picture() -> googletest::Result<()> {
        decodes_with_sets_split(Codec::H264, &H264_SEQUENCE, &H264_PICTURE)
    }

    /// An H.265 picture whose VPS and SPS came in the unit before it decodes, as it reaches
    /// FFmpeg behind its whole chain.
    #[test]
    fn h265_sets_split_across_units_reach_ffmpeg_with_the_picture() -> googletest::Result<()> {
        decodes_with_sets_split(Codec::H265, &H265_SEQUENCE, &H265_PICTURE)
    }

    /// Sends the units `sequence` and `picture` to a new decoder the way `Decoder::decode`
    /// does, and checks that the one packet sent decodes to a 16x16 picture, where the
    /// picture's unit alone decodes to none.
    fn decodes_with_sets_split(
        codec: Codec,
        sequence: &[u8],
        picture: &[u8],
    ) -> googletest::Result<()> {
        assert_that!(
            software_decode(codec, &[picture.to_vec()]).ok().flatten(),
            none()
        );

        let mut feed = Feed::new(codec);
        feed.decoder_opened();
        let mut sent = Vec::new();
        for unit in [sequence, picture] {
            if let Some(slice) = feed.take_in(unit)? {
                sent.push(feed.packet(slice, unit)?.into_owned());
            }
        }
        assert_that!(sent, len(eq(1)));
        assert_that!(software_decode(codec, &sent)?, some(eq((16, 16))));
        Ok(())
    }

    /// Decodes `packets` with FFmpeg's software decoder for `codec` and returns the size of
    /// the last picture it completed.
    fn software_decode(
        codec: Codec,
        packets: &[Vec<u8>],
    ) -> Result<Option<(c_int, c_int)>, DecodeError> {
        let codec_id = match codec {
            Codec::H264 => ffi::AVCodecID::AV_CODEC_ID_H264,
            Codec::H265 => ffi::AVCodecID::AV_CODEC_ID_HEVC,
        };
        // SAFETY: `avcodec_find_decoder` returns a static descriptor or null.
        let decoder = unsafe { ffi::avcodec_find_decoder(codec_id) };
        if decoder.is_null() {
            return Err(DecodeError::Unsupported { codec });
        }
        let context = CodecContext::alloc(decoder)?;
        // SAFETY: the context is freshly allocated, and no options are passed.
        check("avcodec_open2", unsafe {
            (*context.as_ptr()).flags |= ffi::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
            ffi::avcodec_open2(context.as_ptr(), decoder, ptr::null_mut())
        })?;
        let mut packet = Packet::alloc()?;
        let frame = Frame::alloc()?;
        let mut size = None;
        // A null packet drains the decoder after the last one.
        for data in packets.iter().map(Some).chain([None]) {
            // SAFETY: the context, packet and frame are valid and owned here.
            unsafe {
                let sent = match data {
                    Some(data) => {
                        packet.fill(data)?;
                        let sent = ffi::avcodec_send_packet(context.as_ptr(), packet.as_ptr());
                        ffi::av_packet_unref(packet.as_ptr());
                        sent
                    }
                    None => ffi::avcodec_send_packet(context.as_ptr(), ptr::null()),
                };
                check("avcodec_send_packet", sent)?;
                while ffi::avcodec_receive_frame(context.as_ptr(), frame.as_ptr()) >= 0 {
                    size = Some(((*frame.as_ptr()).width, (*frame.as_ptr()).height));
                    ffi::av_frame_unref(frame.as_ptr());
                }
            }
        }
        Ok(size)
    }
}
