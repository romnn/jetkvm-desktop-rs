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
    /// Whether access units were lost before this one, so pictures it depends on may be
    /// missing.
    pub after_loss: bool,
    /// A number of the caller's choosing that the picture decoded from this unit carries,
    /// as [`DecodedFrame::tag`].
    pub tag: u64,
}

/// The size of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSize {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl FrameSize {
    /// Returns the size of the chroma plane of an NV12 picture of this size.
    pub(crate) fn chroma(self) -> Self {
        Self {
            width: self.width.div_ceil(2),
            height: self.height.div_ceil(2),
        }
    }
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
/// The storage is private to the platform's decoder: images on the GPU that the decoder
/// copied the picture into, or NV12 planes in host memory, which on macOS is a locked
/// CoreVideo pixel buffer the GPU shares.
/// Dropping the frame releases that storage, so the renderer keeps a frame alive until its
/// GPU work no longer needs it.
pub struct DecodedFrame {
    pub(crate) picture: Picture,
    /// The tag of the access unit the picture was decoded from, when the hardware kept it.
    pub(crate) tag: Option<u64>,
}

/// Where a [`DecodedFrame`]'s pixels are.
pub(crate) enum Picture {
    /// NV12 planes in host memory, which the renderer uploads.
    #[allow(
        dead_code,
        reason = "only some platforms and backends produce host pictures; elsewhere the \
                  picture type is uninhabited"
    )]
    Host(platform::HostPicture),
    /// NV12 planes in images on the GPU, which the renderer samples where they are.
    #[allow(
        dead_code,
        reason = "only some platforms and backends produce GPU pictures; elsewhere the \
                  picture type is uninhabited"
    )]
    Gpu(platform::GpuPicture),
}

impl DecodedFrame {
    /// Returns the [`AccessUnit::tag`] of the unit the picture was decoded from, or `None`
    /// when the hardware did not keep it.
    #[must_use]
    pub fn tag(&self) -> Option<u64> {
        self.tag
    }

    /// Returns the visible size of the picture.
    #[must_use]
    pub fn size(&self) -> FrameSize {
        match &self.picture {
            Picture::Host(picture) => picture.size(),
            Picture::Gpu(picture) => picture.size(),
        }
    }

    /// Returns how the samples map to colours.
    #[must_use]
    pub fn color_space(&self) -> ColorSpace {
        match &self.picture {
            Picture::Host(picture) => picture.color_space(),
            Picture::Gpu(picture) => picture.color_space(),
        }
    }
}

impl std::fmt::Debug for DecodedFrame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DecodedFrame")
            .field("size", &self.size())
            .field("tag", &self.tag)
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

/// The textures the renderer samples: luma as `R8Unorm` and chroma as `Rg8Unorm`.
pub(crate) struct PlaneTextures {
    pub(crate) luma: wgpu::Texture,
    pub(crate) chroma: wgpu::Texture,
}
