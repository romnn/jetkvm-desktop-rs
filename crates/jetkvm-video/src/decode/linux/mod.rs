//! Hardware decoding on Linux through FFmpeg: Vulkan Video sharing one `VkDevice` with
//! `wgpu` for zero-copy VRAM output, falling back to NVDEC through CUDA or VAAPI with
//! host readback.
//!
//! Every access unit is decoded on the hardware, and only the picture that will be shown
//! is copied out of the decoder's DPB pool.

pub(crate) mod vulkan;

use std::ffi::c_int;
use std::ptr::{self, NonNull};
use std::sync::Arc;

use ffmpeg_sys_next as ffi;

use crate::frame::{
    AccessUnit, Codec, ColorSpace, DecodedFrame, FrameContent, FrameSize, Nv12, Plane,
};

pub use vulkan::{VideoContext, request_device};

/// The fallback host-readback hardware device types to try when Vulkan Video is absent.
const FALLBACK_DEVICE_TYPES: [ffi::AVHWDeviceType; 2] = [
    ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
    ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
];

/// A decoding failure.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// No hardware device could decode this codec.
    #[error(
        "no hardware decoder for {codec:?} (tried Vulkan Video, NVDEC through CUDA, and VAAPI)"
    )]
    NoHardware {
        /// The codec.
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
    /// The hardware returned a pixel format the renderer does not draw.
    #[error("unsupported decoded pixel format {0}")]
    PixelFormat(i32),
}

pub(crate) struct Decoder {
    video_context: VideoContext,
    context: Option<OpenDecoder>,
}

impl Decoder {
    /// Returns a decoder that opens the hardware on the first access unit.
    pub(crate) fn new() -> Self {
        Self {
            video_context: VideoContext::default(),
            context: None,
        }
    }

    /// Returns a decoder bound to a shared GPU context for zero-copy Vulkan decoding.
    pub(crate) fn with_context(video_context: VideoContext) -> Self {
        Self {
            video_context,
            context: None,
        }
    }

    pub(crate) fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        if unit.data.is_empty() {
            return Ok(());
        }
        let mut context = match self.context.take() {
            Some(context) if context.codec == unit.codec => context,
            _ => OpenDecoder::open(unit.codec, &self.video_context)?,
        };
        // A failed context is reopened from scratch on the next unit, which the caller
        // feeds from a keyframe on.
        context.decode(unit.data)?;
        self.context = Some(context);
        Ok(())
    }

    pub(crate) fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        let Some(context) = self.context.as_mut() else {
            return Ok(None);
        };
        let picture = context.take_picture();
        if picture.is_err() {
            self.context = None;
        }
        picture
    }
}

/// How an [`OpenDecoder`] transfers completed pictures out of FFmpeg's DPB pool.
enum OutputPath {
    /// Zero-copy GPU-to-GPU VRAM transfer on the shared Vulkan device.
    Vulkan(vulkan::VulkanCopier),
    /// Host readback through `av_hwframe_transfer_data`.
    HostReadback,
}

/// An open FFmpeg decoder bound to one hardware device.
struct OpenDecoder {
    codec: Codec,
    codec_context: CodecContext,
    packet: Packet,
    /// Where the decoder writes each picture it completes.
    received: Frame,
    /// The newest completed picture, still on the hardware, or an empty frame.
    newest: Frame,
    output: OutputPath,
}

impl OpenDecoder {
    fn open(codec: Codec, video_context: &VideoContext) -> Result<Self, DecodeError> {
        let codec_id = match codec {
            Codec::H264 => ffi::AVCodecID::AV_CODEC_ID_H264,
            Codec::H265 => ffi::AVCodecID::AV_CODEC_ID_HEVC,
        };
        // SAFETY: `avcodec_find_decoder` returns a static descriptor or null.
        let decoder = unsafe { ffi::avcodec_find_decoder(codec_id) };
        if decoder.is_null() {
            return Err(DecodeError::NoHardware { codec });
        }

        // Prefer zero-copy Vulkan Video on the shared `wgpu` device whenever available.
        if let Some(shared) = video_context
            .shared
            .as_ref()
            .filter(|vk| vk.supports(codec))
        {
            match Self::open_vulkan(codec, decoder, shared) {
                Ok(context) => {
                    tracing::info!(?codec, "hardware decoder open (zero-copy Vulkan Video)");
                    return Ok(context);
                }
                Err(err) => {
                    tracing::warn!(%err, ?codec, "vulkan video decoder unavailable; falling back");
                }
            }
        }

        for device_type in FALLBACK_DEVICE_TYPES {
            match Self::open_on(codec, decoder, device_type) {
                Ok(context) => {
                    tracing::info!(?codec, ?device_type, "hardware decoder open");
                    return Ok(context);
                }
                Err(err) => tracing::debug!(%err, ?device_type, "hardware device unavailable"),
            }
        }
        Err(DecodeError::NoHardware { codec })
    }

    fn open_vulkan(
        codec: Codec,
        decoder: *const ffi::AVCodec,
        shared: &Arc<vulkan::SharedVulkan>,
    ) -> Result<Self, DecodeError> {
        let hardware_format =
            hardware_format(decoder, ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN).ok_or_else(
                || DecodeError::Ffmpeg {
                    step: "avcodec_get_hw_config",
                    message: "the decoder has no vulkan hardware configuration".into(),
                },
            )?;

        let copier = vulkan::VulkanCopier::new(Arc::clone(shared))?;
        let context = Self {
            codec,
            codec_context: CodecContext::alloc(decoder)?,
            packet: Packet::alloc()?,
            received: Frame::alloc()?,
            newest: Frame::alloc()?,
            output: OutputPath::Vulkan(copier),
        };
        let device = vulkan::create_ffmpeg_device_ctx(shared)?;

        // SAFETY: the context is freshly allocated and exclusively owned. `device` moves
        // into `hw_device_ctx`, and freeing the context releases it.
        unsafe {
            let raw = &mut *context.codec_context.as_ptr();
            raw.hw_device_ctx = device;
            raw.opaque = hardware_format as isize as *mut std::ffi::c_void;
            raw.get_format = Some(select_hardware_format);
            raw.flags |= ffi::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
            raw.thread_count = 1;
            raw.extra_hw_frames = 4;
        }
        // SAFETY: the context and decoder are valid, and no options are passed.
        check("avcodec_open2", unsafe {
            ffi::avcodec_open2(context.codec_context.as_ptr(), decoder, ptr::null_mut())
        })?;
        Ok(context)
    }

    fn open_on(
        codec: Codec,
        decoder: *const ffi::AVCodec,
        device_type: ffi::AVHWDeviceType,
    ) -> Result<Self, DecodeError> {
        let hardware_format =
            hardware_format(decoder, device_type).ok_or_else(|| DecodeError::Ffmpeg {
                step: "avcodec_get_hw_config",
                message: "the decoder has no configuration for this device".into(),
            })?;

        let context = Self {
            codec,
            codec_context: CodecContext::alloc(decoder)?,
            packet: Packet::alloc()?,
            received: Frame::alloc()?,
            newest: Frame::alloc()?,
            output: OutputPath::HostReadback,
        };
        let mut device = ptr::null_mut();
        // SAFETY: `device` receives a new reference on success; the other arguments may be null.
        check("av_hwdevice_ctx_create", unsafe {
            ffi::av_hwdevice_ctx_create(
                &raw mut device,
                device_type,
                ptr::null(),
                ptr::null_mut(),
                0,
            )
        })?;

        // SAFETY: the context is freshly allocated and exclusively owned. The device
        // reference moves into it, and freeing the context frees it. `opaque` carries the
        // hardware pixel format to `select_hardware_format`.
        unsafe {
            let raw = &mut *context.codec_context.as_ptr();
            raw.hw_device_ctx = device;
            raw.opaque = hardware_format as isize as *mut std::ffi::c_void;
            raw.get_format = Some(select_hardware_format);
            // Output each picture as soon as it is decoded, without reordering delay.
            raw.flags |= ffi::AV_CODEC_FLAG_LOW_DELAY.cast_signed();
            raw.thread_count = 1;
        }
        // SAFETY: the context and decoder are valid, and no options are passed.
        check("avcodec_open2", unsafe {
            ffi::avcodec_open2(context.codec_context.as_ptr(), decoder, ptr::null_mut())
        })?;
        Ok(context)
    }

    fn decode(&mut self, data: &[u8]) -> Result<(), DecodeError> {
        if data.is_empty() {
            return Ok(());
        }
        let size = c_int::try_from(data.len()).map_err(|_| DecodeError::Ffmpeg {
            step: "avcodec_send_packet",
            message: "access unit too large".into(),
        })?;
        // Allocate a properly padded AVBufferRef packet (`AV_INPUT_BUFFER_PADDING_SIZE`
        // zeroed trailing bytes) as required by FFmpeg's bitstream parsers.
        // SAFETY: `self.packet` is exclusively owned and valid; `av_new_packet` allocates
        // `size + AV_INPUT_BUFFER_PADDING_SIZE` bytes with zeroed padding, and `data` has
        // exactly `size` readable bytes.
        let packet_ready = unsafe {
            let packet = self.packet.as_ptr();
            ffi::av_packet_unref(packet);
            let code = ffi::av_new_packet(packet, size);
            if code == 0 {
                ptr::copy_nonoverlapping(data.as_ptr(), (*packet).data, data.len());
            }
            code
        };
        check("av_new_packet", packet_ready)?;

        let result = self.send_and_drain();
        // SAFETY: `self.packet` is exclusively owned and valid.
        unsafe { ffi::av_packet_unref(self.packet.as_ptr()) };
        result
    }

    /// Sends `self.packet` and drains all completed pictures, retrying once if FFmpeg
    /// asks to drain output before accepting the packet (`AVERROR(EAGAIN)`).
    fn send_and_drain(&mut self) -> Result<(), DecodeError> {
        // SAFETY: the codec context and packet are valid and exclusively owned here.
        let sent =
            unsafe { ffi::avcodec_send_packet(self.codec_context.as_ptr(), self.packet.as_ptr()) };
        if sent == ffi::AVERROR(libc::EAGAIN) {
            self.drain_frames()?;
            // SAFETY: after draining output, retry sending the same packet once.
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
            // SAFETY: both frames are valid. Unreferencing the older picture returns its
            // hardware surface to the decoder's pool, and moving leaves `received` empty.
            unsafe {
                ffi::av_frame_unref(self.newest.as_ptr());
                ffi::av_frame_move_ref(self.newest.as_ptr(), self.received.as_ptr());
            }
        }
    }

    /// Transfers the newest picture out of FFmpeg's DPB pool and releases its hardware surface.
    fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        if self.newest.is_empty() {
            return Ok(None);
        }
        let storage = match &mut self.output {
            OutputPath::Vulkan(copier) => {
                let result = copier.copy_frame(self.newest.get());
                // SAFETY: the VRAM copy fence has completed (or errored); return the DPB
                // surface to FFmpeg's pool immediately.
                unsafe { ffi::av_frame_unref(self.newest.as_ptr()) };
                Storage(StorageInner::Vulkan(Box::new(result?)))
            }
            OutputPath::HostReadback => {
                let host = Frame::alloc()?;
                // SAFETY: both frames are valid; the host frame is empty, so FFmpeg allocates it in
                // the hardware frame's software format.
                let transferred = check("av_hwframe_transfer_data", unsafe {
                    ffi::av_hwframe_transfer_data(host.as_ptr(), self.newest.as_ptr(), 0)
                })
                // SAFETY: as above; this copies the colour metadata.
                .and_then(|()| {
                    check("av_frame_copy_props", unsafe {
                        ffi::av_frame_copy_props(host.as_ptr(), self.newest.as_ptr())
                    })
                });
                // SAFETY: the frame is valid; this returns its surface to the pool.
                unsafe { ffi::av_frame_unref(self.newest.as_ptr()) };
                transferred?;
                Storage::new_host(host)?
            }
        };
        Ok(Some(DecodedFrame { storage }))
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

/// Picks the hardware pixel format stored in `opaque` from FFmpeg's offer.
unsafe extern "C" fn select_hardware_format(
    context: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    if context.is_null() || formats.is_null() {
        return ffi::AVPixelFormat::AV_PIX_FMT_NONE;
    }
    // SAFETY: FFmpeg passes a non-null context it was set on and a list ending in
    // `AV_PIX_FMT_NONE`; `opaque` holds the format `open_on` stored.
    unsafe {
        let wanted = (*context).opaque as isize;
        let mut format = formats;
        while *format != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *format as isize == wanted {
                return *format;
            }
            format = format.add(1);
        }
    }
    tracing::warn!("the hardware pixel format was not offered");
    ffi::AVPixelFormat::AV_PIX_FMT_NONE
}

/// An owned FFmpeg frame.
struct Frame(NonNull<ffi::AVFrame>);

// SAFETY: the frame is owned exclusively and FFmpeg frames are not tied to a thread.
unsafe impl Send for Frame {}

impl Frame {
    fn alloc() -> Result<Self, DecodeError> {
        // SAFETY: `av_frame_alloc` returns a new frame or null.
        NonNull::new(unsafe { ffi::av_frame_alloc() })
            .map(Self)
            .ok_or_else(|| alloc_error("av_frame_alloc"))
    }

    fn as_ptr(&self) -> *mut ffi::AVFrame {
        self.0.as_ptr()
    }

    fn get(&self) -> &ffi::AVFrame {
        // SAFETY: the frame is valid for as long as `self` lives.
        unsafe { self.0.as_ref() }
    }

    /// Whether the frame holds no picture.
    fn is_empty(&self) -> bool {
        self.get().buf.first().is_none_or(|buffer| buffer.is_null())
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
struct Packet(NonNull<ffi::AVPacket>);

// SAFETY: the packet is owned exclusively and carries no thread affinity.
unsafe impl Send for Packet {}

impl Packet {
    fn alloc() -> Result<Self, DecodeError> {
        // SAFETY: `av_packet_alloc` returns a new packet or null.
        NonNull::new(unsafe { ffi::av_packet_alloc() })
            .map(Self)
            .ok_or_else(|| alloc_error("av_packet_alloc"))
    }

    fn as_ptr(&self) -> *mut ffi::AVPacket {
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
struct CodecContext(NonNull<ffi::AVCodecContext>);

// SAFETY: the context is used by one thread at a time; FFmpeg decoders are not tied to the
// thread that opened them.
unsafe impl Send for CodecContext {}

impl CodecContext {
    fn alloc(decoder: *const ffi::AVCodec) -> Result<Self, DecodeError> {
        // SAFETY: `decoder` is a valid descriptor from `avcodec_find_decoder`.
        NonNull::new(unsafe { ffi::avcodec_alloc_context3(decoder) })
            .map(Self)
            .ok_or_else(|| alloc_error("avcodec_alloc_context3"))
    }

    fn as_ptr(&self) -> *mut ffi::AVCodecContext {
        self.0.as_ptr()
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

/// A decoded NV12 picture, either in GPU VRAM (Vulkan Video) or in host memory (CUDA/VAAPI).
pub(crate) struct Storage(StorageInner);

enum StorageInner {
    /// Zero-copy GPU textures residing in VRAM on the shared Vulkan device.
    Vulkan(Box<vulkan::GpuFrame>),
    /// Host memory planes read back from CUDA or VAAPI.
    Host { frame: Frame, size: FrameSize },
}

impl Storage {
    fn new_host(frame: Frame) -> Result<Self, DecodeError> {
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
        Ok(Self(StorageInner::Host {
            frame,
            size: FrameSize { width, height },
        }))
    }

    pub(crate) fn size(&self) -> FrameSize {
        match &self.0 {
            StorageInner::Vulkan(frame) => frame.size(),
            StorageInner::Host { size, .. } => *size,
        }
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        match &self.0 {
            StorageInner::Vulkan(frame) => frame.color_space(),
            StorageInner::Host { frame, .. } => vulkan::color_space_from(frame.get()),
        }
    }

    pub(crate) fn content(&self) -> Option<FrameContent<'_>> {
        match &self.0 {
            StorageInner::Vulkan(frame) => frame.textures().map(FrameContent::GpuTextures),
            StorageInner::Host { frame, size } => Some(FrameContent::HostNv12(Nv12 {
                luma: host_plane(frame, 0, size.height),
                chroma: host_plane(frame, 1, size.height.div_ceil(2)),
            })),
        }
    }
}

fn host_plane(frame: &Frame, index: usize, rows: u32) -> Plane<'_> {
    let raw = frame.get();
    let data = raw.data.get(index).copied().unwrap_or(ptr::null_mut());
    let stride = raw.linesize.get(index).copied().unwrap_or(0);
    let bytes_per_row = u32::try_from(stride).unwrap_or(0);
    let length = bytes_per_row as usize * rows as usize;
    let bytes = if data.is_null() || length == 0 {
        &[][..]
    } else {
        // SAFETY: FFmpeg allocated `rows` rows of `linesize` bytes for this plane, and
        // `frame` keeps them alive for as long as the borrow lasts.
        unsafe { std::slice::from_raw_parts(data, length) }
    };
    Plane {
        bytes,
        bytes_per_row,
        rows,
    }
}

pub(super) fn check(step: &'static str, code: c_int) -> Result<(), DecodeError> {
    if code < 0 {
        Err(ffmpeg_error(step, code))
    } else {
        Ok(())
    }
}

fn ffmpeg_error(step: &'static str, code: c_int) -> DecodeError {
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

fn alloc_error(step: &'static str) -> DecodeError {
    DecodeError::Ffmpeg {
        step,
        message: "out of memory".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Empty access units are ignored instead of flushing the decoder into EOF.
    #[test]
    fn empty_access_unit_is_ignored() -> googletest::Result<()> {
        let mut decoder = Decoder::new();
        decoder.decode(AccessUnit {
            codec: Codec::H265,
            data: &[],
        })?;
        assert_that!(decoder.take_picture()?, none());
        Ok(())
    }
}
