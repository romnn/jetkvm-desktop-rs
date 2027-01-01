//! Encoded input and decoded output of the decoder.

use std::marker::PhantomData;
use std::ptr::NonNull;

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

impl Siting {
    /// How far a place in the picture lies from where it would be with [`Self::Midway`], in chroma samples.
    pub(crate) fn offset(self) -> f32 {
        // Chroma on the first luma sample sits half a luma sample, a quarter of a chroma
        // sample, before chroma midway between the two, which in chroma coordinates moves every
        // luma position a quarter sample on; chroma on the second sits as far after.
        match self {
            Self::First => 0.25,
            Self::Midway => 0.0,
            Self::Second => -0.25,
        }
    }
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
/// The storage is private to the platform's decoder: GPU images the decoder copied into with
/// Vulkan video, Metal textures wrapping a CoreVideo pixel buffer on macOS, or NV12 / planar
/// planes in host memory.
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

    /// Returns the planes of the same layout, each made from this one's by `plane`, or the
    /// first error `plane` returns.
    #[cfg_attr(
        not(any(target_os = "linux", windows)),
        expect(
            dead_code,
            reason = "only FFmpeg's host pictures check their planes one by one"
        )
    )]
    pub(crate) fn try_map<U, E>(
        self,
        mut plane: impl FnMut(T) -> Result<U, E>,
    ) -> Result<Planes<U>, E> {
        Ok(match self {
            Self::Nv12([luma, chroma]) => Planes::Nv12([plane(luma)?, plane(chroma)?]),
            Self::Planar([luma, blue, red]) => {
                Planes::Planar([plane(luma)?, plane(blue)?, plane(red)?])
            }
        })
    }
}

/// One plane of samples: rows of `row_bytes` bytes each, every row `stride` bytes after the
/// one before.
///
/// A plane borrows the samples of its rows and nothing between them.
/// Decoders leave the bytes from the end of one row's samples to the start of the next
/// unwritten, as FFmpeg's hardware transfers do, so no slice ever covers them.
#[derive(Clone, Copy)]
pub(crate) struct Plane<'a> {
    first: NonNull<u8>,
    stride: usize,
    row_bytes: u32,
    rows: u32,
    samples: PhantomData<&'a [u8]>,
}

#[expect(
    unsafe_code,
    reason = "a plane borrows the rows of a decoder's strided buffer without the padding \
              between them, which no safe slice can express"
)]
impl<'a> Plane<'a> {
    /// Returns the plane whose rows of `row_bytes` bytes lie back to back in `bytes`; a
    /// partial row at the end is left out.
    #[cfg(test)]
    pub(crate) fn packed(bytes: &'a [u8], row_bytes: u32) -> Self {
        let rows = bytes.len().checked_div(row_bytes as usize).unwrap_or(0);
        Self {
            first: NonNull::from(bytes).cast(),
            stride: row_bytes as usize,
            row_bytes,
            // Fewer rows than `bytes` holds stay within it.
            rows: u32::try_from(rows).unwrap_or(u32::MAX),
            samples: PhantomData,
        }
    }

    /// Returns the plane of `rows` rows of `row_bytes` bytes, the first at `first` and each
    /// `stride` bytes after the one before.
    ///
    /// # Safety
    ///
    /// For as long as `'a` lasts:
    ///
    /// - The span from `first` to the end of the last row, `(rows - 1) * stride + row_bytes`
    ///   bytes, must lie within one live allocation, and its length must not exceed
    ///   `isize::MAX`, so every row is reachable from `first`.
    /// - The `row_bytes` bytes at `first + row * stride`, for every `row` below `rows`, must
    ///   be initialized and must not be written.
    #[cfg_attr(
        not(any(test, target_os = "linux", target_os = "macos", windows)),
        expect(
            dead_code,
            reason = "only FFmpeg's and CoreVideo's buffers hold strided planes"
        )
    )]
    pub(crate) unsafe fn strided(
        first: NonNull<u8>,
        stride: usize,
        row_bytes: u32,
        rows: u32,
    ) -> Self {
        Self {
            first,
            stride,
            row_bytes,
            rows,
            samples: PhantomData,
        }
    }

    /// Bytes of samples in each row.
    pub(crate) fn row_bytes(&self) -> u32 {
        self.row_bytes
    }

    pub(crate) fn row_count(&self) -> u32 {
        self.rows
    }

    /// Returns the samples of every row as one slice, when the rows lie back to back.
    pub(crate) fn contiguous(&self) -> Option<&'a [u8]> {
        let row_bytes = self.row_bytes as usize;
        (self.stride == row_bytes).then(|| {
            // SAFETY: the rows lie back to back in one allocation, so their samples form
            // one run of initialized bytes that nothing writes during `'a`.
            unsafe {
                std::slice::from_raw_parts(self.first.as_ptr(), row_bytes * self.rows as usize)
            }
        })
    }

    /// Returns the samples of each row, from the top.
    pub(crate) fn rows(&self) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let Self {
            first,
            stride,
            row_bytes,
            rows,
            ..
        } = *self;
        (0..rows as usize).map(move |row| {
            // SAFETY: row `row` starts `row * stride` bytes after `first` within the rows'
            // allocation, and its `row_bytes` bytes are initialized and not written during
            // `'a`.
            unsafe {
                std::slice::from_raw_parts(first.as_ptr().add(row * stride), row_bytes as usize)
            }
        })
    }
}

/// The textures the renderer samples of an NV12 picture: luma as `R8Unorm` and chroma as
/// `Rg8Unorm`.
pub(crate) struct PlaneTextures {
    pub(crate) luma: wgpu::Texture,
    pub(crate) chroma: wgpu::Texture,
}

#[cfg(test)]
mod tests {
    use std::mem::MaybeUninit;
    use std::ptr::NonNull;

    use googletest::prelude::*;

    use super::Plane;

    /// A plane whose stride exceeds its rows yields each row's samples and never the
    /// padding between rows, which here is never written, so Miri fails any read of it.
    #[test]
    #[expect(
        unsafe_code,
        reason = "the test builds a plane over a buffer whose padding is uninitialized"
    )]
    fn strided_plane_reads_only_the_samples() {
        const STRIDE: usize = 8;
        const ROW_BYTES: u32 = 3;
        const ROWS: u32 = 3;
        let mut buffer = [MaybeUninit::<u8>::uninit(); STRIDE * 2 + 3];
        for row in 0..3 {
            for column in 0..3 {
                buffer[row * STRIDE + column].write(u8::try_from(row * 10 + column).unwrap());
            }
        }
        let first = NonNull::from(&buffer).cast::<u8>();
        // SAFETY: the buffer outlives the plane, every row's samples were written above,
        // and nothing writes the buffer while the plane lives.
        let plane = unsafe { Plane::strided(first, STRIDE, ROW_BYTES, ROWS) };

        // The rows are not back to back, so only row by row reaches the samples.
        assert_that!(plane.contiguous(), none());
        assert_that!(
            plane.rows().collect::<Vec<_>>(),
            elements_are![eq(&[0, 1, 2]), eq(&[10, 11, 12]), eq(&[20, 21, 22])]
        );
    }

    /// Rows back to back are one slice, without a partial row at the end.
    #[test]
    fn packed_plane_is_contiguous() {
        let bytes = [1, 2, 3, 4, 5, 6, 7];
        let plane = Plane::packed(&bytes, 3);
        assert_that!(plane.row_count(), eq(2));
        assert_that!(plane.contiguous(), some(eq(&[1, 2, 3, 4, 5, 6])));
        assert_that!(plane.rows().count(), eq(2));
    }
}
