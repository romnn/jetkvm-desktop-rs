//! Decoding on Linux through FFmpeg: in hardware with one backend per Cargo feature, and in
//! software, which every build has.
//!
//! The decoder walks the backends in the order it prefers them:
//!
//! - `vulkan`: Vulkan video on the device `wgpu` renders with, each picture copied on the
//!   GPU into images the renderer samples.
//! - `nvdec`: NVDEC through CUDA, each picture read back to host memory.
//! - `vaapi`: VAAPI, each picture read back to host memory.
//! - `software`: FFmpeg's own decoders on the CPU, each picture in host memory.
//!
//! The hardware backends are skipped when the context allows no hardware.
//! A backend stays chosen while it works for the stream's configuration.
//! When it fails to open, FFmpeg refuses to configure hardware frames on it, or handing a
//! picture out of it fails, the next backend takes over until the configuration changes.
//! Once every backend has failed, the stream's pictures are skipped without asking for
//! keyframes.
//!
//! The decoder owns recovery: after lost access units or a failed decode it skips pictures
//! until the next random-access picture, and a decoder only ever opens at one.
//! Every picture goes to FFmpeg with the chain of parameter sets it uses whenever FFmpeg
//! was not sent that chain last.

mod ffmpeg;
mod host;
mod software;

cfg_select! {
    feature = "vulkan" => {
        mod vulkan;
    }
    _ => {
        mod vulkan_disabled;
        use vulkan_disabled as vulkan;
    }
}

#[cfg(feature = "nvdec")]
mod nvdec;
#[cfg(any(feature = "nvdec", feature = "vaapi"))]
mod readback;
#[cfg(feature = "vaapi")]
mod vaapi;

use std::ffi::c_int;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ffmpeg_sys_next as ffi;

use self::ffmpeg::{BufferRef, CodecContext, Frame, Packet, check, ffmpeg_error};
use crate::decode::Acceleration;
use crate::decode::annex_b::FirstSlice;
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
    /// A GPU call failed while handing a picture to the renderer.
    #[error("{step} failed: {message}")]
    Gpu {
        /// The GPU call.
        step: &'static str,
        /// The driver's description of the error.
        message: String,
    },
    /// The hardware returned a pixel format the renderer does not draw.
    #[error("unsupported decoded pixel format {0}")]
    PixelFormat(i32),
    /// A picture uses a parameter set the stream has not carried.
    #[error("a picture refers to a parameter set the stream has not carried")]
    MissingParameterSets,
    /// A NAL unit header ends early, or names an ID outside its range.
    #[error("malformed NAL unit header")]
    MalformedStream,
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

/// Returns the backends that can run here, in the order the decoder prefers them: the
/// enabled hardware backends, unless `video` allows no hardware, then software.
fn backends(video: &VideoContext) -> Vec<Box<dyn Backend>> {
    let mut backends: Vec<Box<dyn Backend>> = Vec::new();
    if video.acceleration() == Acceleration::Hardware {
        backends.extend(vulkan::backend(video));
        #[cfg(feature = "nvdec")]
        backends.push(Box::new(nvdec::backend()));
        #[cfg(feature = "vaapi")]
        backends.push(Box::new(vaapi::backend()));
    }
    backends.push(Box::new(software::Software));
    backends
}

pub(crate) struct Decoder {
    /// The enabled backends that can run here, in the order they are preferred.
    backends: Vec<Box<dyn Backend>>,
    /// The stream's parameter sets, for its codec.
    feed: Option<Feed>,
    /// The sequence parameter set of the last picture sent, which with the codec decides
    /// whether a backend takes the stream.
    sequence: Option<Vec<u8>>,
    /// The index of the first backend that has not failed for the codec and sequence,
    /// which `open` runs on; past the last once every backend has failed.
    backend: usize,
    open: Option<OpenDecoder>,
    /// Whether pictures are skipped until the next random-access picture.
    recovering: bool,
    /// Gains one for each picture FFmpeg completes.
    pictures: Arc<AtomicU64>,
}

impl Decoder {
    pub(crate) fn with_context(video: &VideoContext, pictures: Arc<AtomicU64>) -> Self {
        Self {
            backends: backends(video),
            feed: None,
            sequence: None,
            backend: 0,
            open: None,
            // Decoding starts at a random-access picture.
            recovering: true,
            pictures,
        }
    }

    pub(crate) fn needs_keyframe(&self) -> bool {
        self.recovering && self.backend < self.backends.len()
    }

    pub(crate) fn backend(&self) -> Option<&'static str> {
        self.open.as_ref()?;
        self.backends
            .get(self.backend)
            .map(|backend| backend.name())
    }

    pub(crate) fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // The pictures after a loss may depend on lost ones, whatever this unit carries, so
        // decoding resumes at the next random-access picture.
        self.recovering |= unit.after_loss;
        let decoded = self.decode_unit(unit);
        if decoded.is_err() {
            // Decoding resumes at the next random-access picture.
            self.recovering = true;
        }
        decoded
    }

    pub(crate) fn skip(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        // The pictures after this one may depend on it, so decoding resumes at the next
        // random-access picture.
        self.recovering = true;
        self.take_in(unit.codec, unit.data)?;
        Ok(())
    }

    /// Takes in the parameter sets of `data`, an access unit of `codec`, and returns the
    /// first slice of its picture, if it has one.
    fn take_in(&mut self, codec: Codec, data: &[u8]) -> Result<Option<FirstSlice>, DecodeError> {
        // A new codec needs a new decoder, and its sequence gives every backend another
        // chance.
        if self.feed.as_ref().is_some_and(|feed| feed.codec() != codec) {
            self.feed = None;
            self.open = None;
            self.recovering = true;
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

        // A new sequence gives every backend another chance: on the first one FFmpeg
        // follows it itself, and any other makes way for a decoder on the first.
        // It counts from its first picture on, so that a decoder whose backends all failed
        // asks for a keyframe of the new sequence at once.
        let chain = feed.chain(slice);
        if let Ok(chain) = chain
            && self.sequence.as_deref() != Some(chain.sequence())
        {
            if self.backend != 0 {
                self.open = None;
            }
            self.backend = 0;
            self.sequence = Some(chain.sequence().to_vec());
        }
        // FFmpeg is sent only pictures, and while recovering only those decoding can start
        // at.
        if self.recovering && !slice.random_access {
            return Ok(());
        }
        chain?;
        // A decoder opens only at a picture decoding can start at, and only while a
        // backend is left that has not failed for this configuration.
        if self.open.is_none() && (!slice.random_access || self.backend >= self.backends.len()) {
            self.recovering = true;
            return Ok(());
        }

        let mut open = if let Some(open) = self.open.take() {
            open
        } else {
            let open = open_next(&self.backends, &mut self.backend, codec)?;
            feed.decoder_opened();
            open
        };
        // A picture that starts decoding arrived whole, as the session hands over only
        // complete units, so failing on it is the backend's failure, not the stream's.
        let restarting = self.recovering;
        match open.send(&feed.packet(slice, data)?, tag, &self.pictures) {
            Ok(()) => {
                if slice.random_access {
                    self.recovering = false;
                }
                self.open = Some(open);
                Ok(())
            }
            Err(err) => {
                // The decoder is reopened at the next random-access picture, on the next
                // backend when this one refused the stream or failed to start on it.
                if open.refused() || restarting {
                    let backend = self
                        .backends
                        .get(self.backend)
                        .map(|backend| backend.name());
                    tracing::warn!(%err, ?backend, ?codec, "the backend failed on this stream");
                    self.backend += 1;
                }
                Err(err)
            }
        }
    }

    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let (Some(open), Some(backend)) = (self.open.as_mut(), self.backends.get_mut(self.backend))
        else {
            return Ok(None);
        };
        let picture = open.take_picture(backend.as_mut());
        if let Err(err) = &picture {
            // Handing pictures out of this backend fails, so the next one takes over at the
            // next random-access picture.
            tracing::warn!(%err, backend = backend.name(), "the backend failed");
            self.open = None;
            self.backend += 1;
            self.recovering = true;
        }
        picture
    }
}

/// Opens a decoder on the first of `backends` that opens, from index `backend` on, which
/// it leaves at the backend that opened.
fn open_next(
    backends: &[Box<dyn Backend>],
    backend: &mut usize,
    codec: Codec,
) -> Result<OpenDecoder, DecodeError> {
    while let Some(candidate) = backends.get(*backend) {
        match OpenDecoder::open(codec, candidate.as_ref()) {
            Ok(open) => {
                tracing::info!(backend = candidate.name(), ?codec, "decoder open");
                return Ok(open);
            }
            Err(err) => {
                tracing::info!(%err, backend = candidate.name(), "backend unavailable");
                *backend += 1;
            }
        }
    }
    Err(DecodeError::Unsupported { codec })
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
                let wanted =
                    hardware_format(decoder, device_type).ok_or_else(|| DecodeError::Ffmpeg {
                        step: "avcodec_get_hw_config",
                        message: "the decoder has no configuration for this device".into(),
                    })?;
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
        };
        // SAFETY: the context is freshly allocated and exclusively owned.
        // A device reference moves into it, and freeing the context releases it.
        // `opaque` points at the boxed negotiation, which outlives the context.
        unsafe {
            let raw = &mut *context.codec_context.as_ptr();
            // Output each picture as soon as it is decoded, without reordering delay; this
            // also keeps FFmpeg from threading over frames, which would delay each picture.
            raw.flags |= ffi::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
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
    fn send(&mut self, data: &[u8], tag: u64, pictures: &AtomicU64) -> Result<(), DecodeError> {
        self.packet.fill(data)?;
        // FFmpeg hands the timestamp of the packet that carried a picture out with the
        // picture.
        // SAFETY: `self.packet` is exclusively owned and valid.
        unsafe { (*self.packet.as_ptr()).pts = tag.cast_signed() };
        let result = self.send_and_drain(pictures);
        // SAFETY: `self.packet` is exclusively owned and valid.
        unsafe { ffi::av_packet_unref(self.packet.as_ptr()) };
        result
    }

    /// Sends the packet and drains every completed picture, retrying the send once when
    /// FFmpeg asks for its output to be drained first.
    fn send_and_drain(&mut self, pictures: &AtomicU64) -> Result<(), DecodeError> {
        // SAFETY: the codec context and packet are valid and exclusively owned here.
        let sent =
            unsafe { ffi::avcodec_send_packet(self.codec_context.as_ptr(), self.packet.as_ptr()) };
        if sent == ffi::AVERROR(libc::EAGAIN) {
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
            if received == ffi::AVERROR(libc::EAGAIN) || received == ffi::AVERROR_EOF {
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
    let method = ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as c_int;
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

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
        assert_that!(decoder.open.is_none(), eq(true));
        assert_that!(decoder.recovering, eq(true));
        Ok(())
    }

    /// A loss reported on a unit that carries only parameter sets still makes the decoder
    /// wait for a random-access picture, so the next dependent picture is not decoded
    /// against the references the loss broke.
    #[test]
    fn loss_on_a_unit_without_a_picture_starts_recovery() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::default(), Arc::default());
        decoder.recovering = false;
        decoder.decode(AccessUnit {
            codec: Codec::H264,
            data: &H264_SEQUENCE,
            after_loss: true,
            tag: 0,
        })?;
        assert_that!(decoder.recovering, eq(true));
        Ok(())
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

    /// A backend that fails on the keyframe it restarts at, which arrived whole, gives way
    /// to the next backend, as a refusal does.
    #[test]
    fn failure_on_the_restarting_keyframe_moves_to_the_next_backend() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::software(), Arc::default());
        decoder.backends = vec![Box::new(software::Software), Box::new(software::Software)];
        decoder.decode(unit(Codec::H265, &H265_SEQUENCE, 0))?;
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 1))?;
        // FFmpeg conceals broken slices unless told to fail on them, which here stands in
        // for a backend that fails.
        let open = decoder.open.as_ref().or_fail()?;
        // SAFETY: the context is open and owned by the decoder, and nothing else uses it.
        unsafe {
            (*open.codec_context.as_ptr()).err_recognition |= ffi::AV_EF_EXPLODE;
        }
        let broken = AccessUnit {
            after_loss: true,
            ..unit(Codec::H265, &H265_BROKEN_PICTURE, 2)
        };
        assert_that!(decoder.decode(broken), err(anything()));
        assert_that!(decoder.backend, eq(1));
        assert_that!(decoder.needs_keyframe(), eq(true));
        decoder.decode(unit(Codec::H265, &H265_PICTURE, 3))?;
        assert_that!(decoder.backend, eq(1));
        assert_that!(
            decoder.take_picture()?.and_then(|frame| frame.tag()),
            some(eq(3))
        );
        Ok(())
    }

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
