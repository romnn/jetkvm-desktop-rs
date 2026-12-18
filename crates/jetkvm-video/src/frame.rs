//! Encoded input and decoded output of the decoder.

use crate::decode::platform;

/// A video codec the decoder takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    /// H.264 (AVC).
    H264,
    /// H.265 (HEVC).
    H265,
}

/// One encoded access unit in Annex-B format: NAL units behind start codes.
#[derive(Debug, Clone, Copy)]
pub struct AccessUnit<'a> {
    /// The codec of the payload.
    pub codec: Codec,
    /// The NAL units.
    pub data: &'a [u8],
}

/// The size of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSize {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// How the decoded samples map to colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorSpace {
    /// The YUV to RGB matrix.
    pub matrix: ColorMatrix,
    /// Whether samples use the full 0 to 255 range rather than 16 to 235.
    pub full_range: bool,
}

/// A YUV to RGB conversion matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMatrix {
    /// ITU-R BT.601, used by standard-definition video.
    Bt601,
    /// ITU-R BT.709, used by high-definition video and screen capture.
    Bt709,
}

/// A decoded picture, owning whatever memory backs it.
///
/// The storage is private to the platform's decoder: GPU-resident Vulkan textures or host
/// memory on Linux, host memory on Windows, and a locked CoreVideo pixel buffer on macOS.
/// Dropping the frame releases or recycles that storage, so the renderer keeps a frame
/// alive until its GPU work no longer needs it.
pub struct DecodedFrame {
    pub(crate) storage: platform::Storage,
}

impl DecodedFrame {
    /// Returns the visible size of the picture.
    #[must_use]
    pub fn size(&self) -> FrameSize {
        self.storage.size()
    }

    /// Returns how the samples map to colours.
    #[must_use]
    pub fn color_space(&self) -> ColorSpace {
        self.storage.color_space()
    }
}

impl std::fmt::Debug for DecodedFrame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DecodedFrame")
            .field("size", &self.size())
            .finish_non_exhaustive()
    }
}

/// The two planes of an NV12 picture.
pub(crate) struct Nv12<'a> {
    /// Luma, one byte per pixel.
    pub(crate) luma: Plane<'a>,
    /// Interleaved blue and red chroma, two bytes per two-by-two block of pixels.
    pub(crate) chroma: Plane<'a>,
}

/// One plane of samples, with the length of a row in memory.
pub(crate) struct Plane<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) bytes_per_row: u32,
    pub(crate) rows: u32,
}

/// GPU-resident luma (`R8Unorm`) and chroma (`Rg8Unorm`) textures ready for sampling.
pub(crate) struct GpuTextures<'a> {
    /// Stable identifier for caching the renderer's bind group across reuses of a pooled slot.
    pub(crate) id: u64,
    pub(crate) luma: &'a wgpu::Texture,
    pub(crate) chroma: &'a wgpu::Texture,
}

/// How a [`DecodedFrame`] presents its pixels to [`crate::VideoRenderer`].
#[cfg_attr(
    not(target_os = "linux"),
    expect(
        dead_code,
        reason = "constructed by platform decoders; non-Linux decoders are added separately"
    )
)]
pub(crate) enum FrameContent<'a> {
    /// Host NV12 planes that must be uploaded with `queue.write_texture`.
    HostNv12(Nv12<'a>),
    /// GPU textures already in shader-read layout, sampled with zero host copy.
    GpuTextures(GpuTextures<'a>),
}
