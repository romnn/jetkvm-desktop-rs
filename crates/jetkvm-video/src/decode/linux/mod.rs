//! Hardware decoding on Linux through FFmpeg, with one backend per Cargo feature.
//!
//! The decoder walks the enabled backends in the order it prefers them:
//!
//! - `vulkan`: Vulkan video on the device `wgpu` renders with, each picture copied on the
//!   GPU into the textures the renderer samples.
//! - `nvdec`: NVDEC through CUDA, each picture read back to host memory.
//! - `vaapi`: VAAPI, each picture read back to host memory.
//!
//! A backend stays chosen while FFmpeg accepts it for the stream's configuration.
//! When FFmpeg refuses to configure hardware frames on it, the next backend takes over
//! until the configuration changes.
//!
//! The decoder owns recovery: after lost access units or a failed decode it skips pictures
//! until the next random-access picture, while FFmpeg keeps taking in parameter sets.

#[cfg(not(any(feature = "vulkan", feature = "nvdec", feature = "vaapi")))]
compile_error!("jetkvm-video needs a Linux decode backend: enable `vulkan`, `nvdec` or `vaapi`");

mod ffmpeg;

cfg_select! {
    feature = "vulkan" => {
        mod vulkan;
    }
    _ => {
        mod vulkan_disabled;
        use vulkan_disabled as vulkan;
    }
}

cfg_select! {
    any(feature = "nvdec", feature = "vaapi") => {
        mod readback;
    }
    _ => {
        mod readback_disabled;
        use readback_disabled as readback;
    }
}

#[cfg(feature = "nvdec")]
mod nvdec;
#[cfg(feature = "vaapi")]
mod vaapi;

use std::ffi::c_int;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use ffmpeg_sys_next as ffi;

use self::ffmpeg::{BufferRef, CodecContext, Frame, Packet, check, ffmpeg_error};
use crate::decode::stream::UnitInfo;
use crate::frame::{AccessUnit, Codec, DecodedFrame, Picture};

pub(crate) use self::readback::HostPicture;
pub(crate) use self::vulkan::{GpuCopier, GpuPicture};
pub use self::vulkan::{VideoContext, request_device};

/// Pictures the decoder's pool must hold beyond its own references: the one waiting for
/// the render thread, and those whose GPU copies are still running.
const EXTRA_FRAMES: c_int = 4;

/// A decoding failure.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// No enabled backend decodes the stream's configuration.
    #[error("no enabled hardware backend decodes this {codec:?} stream")]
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
}

/// One way to run FFmpeg's decoder on the hardware and hand its pictures to the renderer.
trait Backend: Send {
    /// Names the backend in logs.
    fn name(&self) -> &'static str;

    /// Returns the kind of FFmpeg hardware device the backend decodes on.
    fn device_type(&self) -> ffi::AVHWDeviceType;

    /// Creates the FFmpeg hardware device a decoder runs on.
    fn device(&self) -> Result<BufferRef, DecodeError>;

    /// Returns how the backend creates the hardware frames FFmpeg decodes a stream into,
    /// or `None` to leave them to FFmpeg.
    fn frames_setup(&self) -> Option<FramesSetup> {
        None
    }

    /// Turns a decoded frame into a picture for the renderer.
    fn picture(&self, frame: Frame) -> Result<Picture, DecodeError>;
}

/// Creates the hardware frames for the stream FFmpeg is configuring `context` for, and
/// gives them to `context`.
///
/// # Safety
///
/// `context` must be a codec context inside its `get_format` callback, with the backend's
/// hardware device.
type FramesSetup = unsafe fn(*mut ffi::AVCodecContext) -> Result<(), DecodeError>;

/// Returns the enabled backends that can run here, in the order the decoder prefers them.
fn backends(video: &VideoContext) -> Vec<Box<dyn Backend>> {
    let mut backends: Vec<Box<dyn Backend>> = Vec::new();
    backends.extend(vulkan::backend(video));
    #[cfg(feature = "nvdec")]
    backends.push(Box::new(nvdec::backend()));
    #[cfg(feature = "vaapi")]
    backends.push(Box::new(vaapi::backend()));
    backends
}

pub(crate) struct Decoder {
    /// The enabled backends that can run here, in the order they are preferred.
    backends: Vec<Box<dyn Backend>>,
    /// The codec and sequence parameter sets of the stream, which decide whether a backend
    /// takes it.
    configuration: Option<Configuration>,
    /// The index of the first backend FFmpeg has not refused for the configuration, which
    /// `open` runs on.
    backend: usize,
    /// The parameter sets most recently seen, replayed into a newly opened decoder.
    parameter_sets: Vec<u8>,
    open: Option<OpenDecoder>,
    /// Whether pictures are skipped until the next random-access picture.
    recovering: bool,
}

#[derive(PartialEq, Eq)]
struct Configuration {
    codec: Codec,
    sequence: Vec<u8>,
}

impl Decoder {
    pub(crate) fn with_context(video: &VideoContext) -> Self {
        Self {
            backends: backends(video),
            configuration: None,
            backend: 0,
            parameter_sets: Vec::new(),
            open: None,
            // Decoding starts at a random-access picture.
            recovering: true,
        }
    }

    pub(crate) fn needs_keyframe(&self) -> bool {
        self.recovering && self.backend < self.backends.len()
    }

    pub(crate) fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        let AccessUnit {
            codec,
            data,
            after_loss,
        } = unit;
        if data.is_empty() {
            return Ok(());
        }
        let UnitInfo {
            parameter_sets,
            sequence,
            random_access,
        } = UnitInfo::scan(codec, data);

        // A new codec or sequence gives every backend another chance.
        let codec_changed = self
            .configuration
            .as_ref()
            .is_none_or(|configuration| configuration.codec != codec);
        if codec_changed || !sequence.is_empty() {
            let configuration = Configuration { codec, sequence };
            if self.configuration.as_ref() != Some(&configuration) {
                // On the first backend FFmpeg follows a new sequence itself; any other
                // backend makes way for it, and a new codec needs a new decoder.
                if codec_changed || self.backend != 0 {
                    self.open = None;
                    self.recovering = true;
                }
                if codec_changed {
                    self.parameter_sets.clear();
                }
                self.backend = 0;
                self.configuration = Some(configuration);
            }
        }
        if !parameter_sets.is_empty() {
            self.parameter_sets.clone_from(&parameter_sets);
        }

        // Pictures that depend on missing ones are skipped, but FFmpeg still takes in the
        // parameter sets they carry.
        self.recovering |= after_loss;
        if self.recovering && !random_access {
            if let Some(open) = self.open.as_mut()
                && !parameter_sets.is_empty()
                && let Err(err) = open.send(&parameter_sets)
            {
                tracing::debug!(%err, "parameter sets not taken while recovering");
                self.open = None;
            }
            return Ok(());
        }

        let mut open = match self.open.take() {
            Some(open) => open,
            None => self.open_next(codec)?,
        };
        match open.send(data) {
            Ok(()) => {
                if random_access {
                    self.recovering = false;
                }
                self.open = Some(open);
                Ok(())
            }
            Err(err) => {
                // The decoder is reopened at the next random-access picture.
                self.recovering = true;
                if open.refused() {
                    let backend = self
                        .backends
                        .get(self.backend)
                        .map(|backend| backend.name());
                    tracing::warn!(
                        ?backend,
                        ?codec,
                        "FFmpeg refused this stream on the backend"
                    );
                    self.backend += 1;
                }
                Err(err)
            }
        }
    }

    /// Opens a decoder on the first backend that opens, from the current one on.
    fn open_next(&mut self, codec: Codec) -> Result<OpenDecoder, DecodeError> {
        while let Some(backend) = self.backends.get(self.backend) {
            match OpenDecoder::open(codec, backend.as_ref()) {
                Ok(mut open) => {
                    tracing::info!(backend = backend.name(), ?codec, "hardware decoder open");
                    if !self.parameter_sets.is_empty() {
                        open.send(&self.parameter_sets)?;
                    }
                    return Ok(open);
                }
                Err(err) => {
                    tracing::info!(%err, backend = backend.name(), "hardware backend unavailable");
                    self.backend += 1;
                }
            }
        }
        Err(DecodeError::Unsupported { codec })
    }

    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let (Some(open), Some(backend)) = (self.open.as_mut(), self.backends.get(self.backend))
        else {
            return Ok(None);
        };
        let picture = open.take_picture(backend.as_ref());
        if picture.is_err() {
            self.open = None;
            self.recovering = true;
        }
        Ok(picture?.map(|picture| DecodedFrame { picture }))
    }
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

/// An open FFmpeg decoder bound to one backend's hardware device.
struct OpenDecoder {
    codec_context: CodecContext,
    /// Read by `select_hardware_format` through the context's `opaque`; boxed so its
    /// address stays fixed, and declared after the context so it outlives it.
    negotiation: Box<Negotiation>,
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
        if decoder.is_null() {
            return Err(DecodeError::Unsupported { codec });
        }
        let wanted =
            hardware_format(decoder, backend.device_type()).ok_or_else(|| DecodeError::Ffmpeg {
                step: "avcodec_get_hw_config",
                message: "the decoder has no configuration for this device".into(),
            })?;
        let device = backend.device()?;
        let context = Self {
            codec_context: CodecContext::alloc(decoder)?,
            negotiation: Box::new(Negotiation {
                wanted,
                frames: backend.frames_setup(),
                refused: AtomicBool::new(false),
            }),
            packet: Packet::alloc()?,
            received: Frame::alloc()?,
            newest: Frame::alloc()?,
        };
        // SAFETY: the context is freshly allocated and exclusively owned.
        // The device reference moves into it, and freeing the context releases it.
        // `opaque` points at the boxed negotiation, which outlives the context.
        unsafe {
            let raw = &mut *context.codec_context.as_ptr();
            raw.hw_device_ctx = device.into_raw();
            raw.opaque = ptr::from_ref::<Negotiation>(&context.negotiation)
                .cast_mut()
                .cast();
            raw.get_format = Some(select_hardware_format);
            // Output each picture as soon as it is decoded, without reordering delay.
            raw.flags |= ffi::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
            raw.thread_count = 1;
            raw.extra_hw_frames = EXTRA_FRAMES;
        }
        // SAFETY: the context and decoder are valid, and no options are passed.
        check("avcodec_open2", unsafe {
            ffi::avcodec_open2(context.codec_context.as_ptr(), decoder, ptr::null_mut())
        })?;
        Ok(context)
    }

    /// Whether FFmpeg refused the backend for the stream's configuration.
    fn refused(&self) -> bool {
        self.negotiation.refused.load(Ordering::Relaxed)
    }

    /// Decodes `data`, keeping the newest picture it completes.
    fn send(&mut self, data: &[u8]) -> Result<(), DecodeError> {
        self.packet.fill(data)?;
        let result = self.send_and_drain();
        // SAFETY: `self.packet` is exclusively owned and valid.
        unsafe { ffi::av_packet_unref(self.packet.as_ptr()) };
        result
    }

    /// Sends the packet and drains every completed picture, retrying the send once when
    /// FFmpeg asks for its output to be drained first.
    fn send_and_drain(&mut self) -> Result<(), DecodeError> {
        // SAFETY: the codec context and packet are valid and exclusively owned here.
        let sent =
            unsafe { ffi::avcodec_send_packet(self.codec_context.as_ptr(), self.packet.as_ptr()) };
        if sent == ffi::AVERROR(libc::EAGAIN) {
            self.drain_frames()?;
            // SAFETY: as above.
            let retry = unsafe {
                ffi::avcodec_send_packet(self.codec_context.as_ptr(), self.packet.as_ptr())
            };
            check("avcodec_send_packet", retry)?;
        } else {
            check("avcodec_send_packet", sent)?;
        }
        self.drain_frames()
    }

    /// Drains every picture the decoder has completed; only the newest is kept.
    fn drain_frames(&mut self) -> Result<(), DecodeError> {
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
        }
    }

    /// Hands the newest picture to the renderer through `backend`.
    fn take_picture(&mut self, backend: &dyn Backend) -> Result<Option<Picture>, DecodeError> {
        if self.newest.is_empty() {
            return Ok(None);
        }
        backend.picture(self.newest.take()?).map(Some)
    }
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

/// Picks the backend's hardware format from FFmpeg's offer, sets up its frames, and
/// records whether the backend takes the stream.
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
                let frames = match negotiation.frames {
                    // SAFETY: this is the context's `get_format` callback, and its hardware
                    // device is the backend's.
                    Some(setup) => setup(context).inspect_err(
                        |err| tracing::warn!(%err, "setting up hardware frames failed"),
                    ),
                    None => Ok(()),
                };
                negotiation
                    .refused
                    .store(frames.is_err(), Ordering::Relaxed);
                return if frames.is_ok() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Empty access units are ignored instead of flushing the decoder into EOF.
    #[test]
    fn empty_access_unit_is_ignored() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::default());
        decoder.decode(AccessUnit {
            codec: Codec::H265,
            data: &[],
            after_loss: false,
        })?;
        assert_that!(decoder.take_picture()?, none());
        Ok(())
    }

    /// Pictures before the first random-access picture are skipped without opening any
    /// hardware, and the decoder asks for a keyframe meanwhile.
    #[test]
    fn dependent_pictures_wait_for_random_access() -> googletest::Result<()> {
        let mut decoder = Decoder::with_context(&VideoContext::default());
        // A TRAIL_R slice depends on pictures the decoder never saw.
        decoder.decode(AccessUnit {
            codec: Codec::H265,
            data: &[0, 0, 1, 0x02, 0x01, 0xdd],
            after_loss: false,
        })?;
        assert_that!(decoder.open.is_none(), eq(true));
        assert_that!(decoder.recovering, eq(true));
        Ok(())
    }
}
