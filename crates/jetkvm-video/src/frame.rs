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
    ///
    /// Tags grow from each unit to the next, so the decoder can tell a late picture from
    /// one decoded after it restarted.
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
    /// Where the chroma samples sit among the luma samples.
    pub chroma_siting: ChromaSiting,
}

/// Where the chroma samples of a 4:2:0 picture sit among the luma samples, along each axis.
///
/// The default is H.264's and H.265's: horizontally with the first of each two luma
/// samples, and vertically midway between the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromaSiting {
    /// Where the chroma samples sit horizontally.
    pub horizontal: Siting,
    /// Where the chroma samples sit vertically.
    pub vertical: Siting,
}

impl Default for ChromaSiting {
    fn default() -> Self {
        Self {
            horizontal: Siting::First,
            vertical: Siting::Midway,
        }
    }
}

/// Where a chroma sample sits along one axis, relative to the two luma samples it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Siting {
    /// On the first luma sample: left or top.
    First,
    /// Midway between the two luma samples.
    Midway,
    /// On the second luma sample: bottom, as some streams sit their chroma vertically.
    Second,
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
    /// Returns how the picture's planes are laid out; pictures on the GPU are NV12.
    #[must_use]
    pub fn layout(&self) -> Layout {
        match &self.picture {
            Picture::Host(picture) => picture.planes().layout(),
            Picture::Gpu(_) => Layout::Nv12,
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

/// The planes of a 4:2:0 picture, or what stands for each of them, in the order of its
/// layout.
pub(crate) enum Planes<T> {
    /// Luma, one byte per pixel, then blue and red chroma interleaved, two bytes per
    /// two-by-two block of pixels.
    Nv12([T; 2]),
    /// Luma, then blue chroma, then red chroma, each one byte per pixel of its plane.
    Planar([T; 3]),
}

/// The planes of a picture in host memory, as the decoder laid them out.
pub(crate) type HostPlanes<'a> = Planes<Plane<'a>>;

/// How the planes of a picture are laid out, which picks the textures it is uploaded into
/// and the shader that reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// NV12: luma, and chroma interleaved.
    Nv12,
    /// Planar 4:2:0, such as FFmpeg's `yuv420p`: luma, blue chroma and red chroma.
    Planar,
}

impl<T> Planes<T> {
    pub(crate) fn layout(&self) -> Layout {
        match self {
            Self::Nv12(_) => Layout::Nv12,
            Self::Planar(_) => Layout::Planar,
        }
    }

    /// Returns the planes in the order of the layout.
    pub(crate) fn as_slice(&self) -> &[T] {
        match self {
            Self::Nv12(planes) => planes,
            Self::Planar(planes) => planes,
        }
    }

    /// Returns the planes, borrowed.
    pub(crate) fn as_ref(&self) -> Planes<&T> {
        match self {
            Self::Nv12(planes) => Planes::Nv12(planes.each_ref()),
            Self::Planar(planes) => Planes::Planar(planes.each_ref()),
        }
    }

    /// Returns the planes of the same layout, each made from this one's by `plane`.
    pub(crate) fn map<U>(self, plane: impl FnMut(T) -> U) -> Planes<U> {
        match self {
            Self::Nv12(planes) => Planes::Nv12(planes.map(plane)),
            Self::Planar(planes) => Planes::Planar(planes.map(plane)),
        }
    }
}

/// One plane of samples, with the length of a row in memory.
///
/// `bytes` holds `rows` rows, each `bytes_per_row` apart, the last of which may end right
/// after its samples.
pub(crate) struct Plane<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) bytes_per_row: u32,
    pub(crate) rows: u32,
}

/// The textures the renderer samples of an NV12 picture: luma as `R8Unorm` and chroma as
/// `Rg8Unorm`.
pub(crate) struct PlaneTextures {
    pub(crate) luma: wgpu::Texture,
    pub(crate) chroma: wgpu::Texture,
}
