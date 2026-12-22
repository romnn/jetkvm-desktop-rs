//! Pictures in host memory, as FFmpeg's software decoders write them or a readback backend
//! copies them out of the hardware: NV12, or planar 4:2:0, whose visible rows the renderer
//! uploads.

use std::ffi::c_int;
use std::mem::MaybeUninit;
use std::ptr::NonNull;

use jetkvm_desktop_ffmpeg_sys as ffi;

use super::DecodeError;
use super::owned::Frame;
use super::visible::{Region, Visible};
use crate::frame::{ColorSpace, FrameSize, HostPlanes, Layout, Plane, Planes};

/// A 4:2:0 picture in host memory, with the visible samples of its planes checked to lie
/// within their buffers.
pub(crate) struct HostPicture {
    frame: Frame,
    size: FrameSize,
    /// Where the visible samples of each plane are, in the buffers `frame` holds.
    samples: Planes<Samples>,
}

// SAFETY: the planes point into buffers that `frame` holds, which FFmpeg counts references
// to atomically, and the picture only reads them, from whichever thread holds it.
unsafe impl Send for HostPicture {}

/// Where the visible samples of a plane are.
#[derive(Clone, Copy)]
struct Samples {
    first: NonNull<u8>,
    stride: usize,
    row_bytes: u32,
    rows: u32,
}

/// The visible samples of plane `index`, which holds `bytes_per_sample` bytes per sample of
/// `region`.
#[derive(Clone, Copy)]
struct Extent {
    index: usize,
    region: Region,
    bytes_per_sample: u32,
}

impl HostPicture {
    /// Checks that `frame` holds an 8-bit 4:2:0 picture in a layout the renderer draws, with
    /// the visible samples of every plane inside the buffer FFmpeg allocated for it.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::PixelFormat`] for any other format, such as the 10-bit
    /// `yuv420p10le` of a Main10 stream, and [`DecodeError::PictureLayout`] for a visible
    /// part [`Visible::of`] refuses or planes that do not hold it.
    pub(super) fn new(frame: Frame) -> Result<Self, DecodeError> {
        let raw = frame.get();
        let layout = match raw.format {
            format if format == ffi::AVPixelFormat::AV_PIX_FMT_NV12 as c_int => Layout::Nv12,
            format
                if format == ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as c_int
                    || format == ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P as c_int =>
            {
                Layout::Planar
            }
            format => return Err(DecodeError::PixelFormat(format)),
        };
        let visible = Visible::of(raw)?;
        let extent = |index, region, bytes_per_sample| Extent {
            index,
            region,
            bytes_per_sample,
        };
        let (luma, chroma) = (visible.luma(), visible.chroma());
        let extents = match layout {
            // NV12 interleaves blue and red chroma, two bytes per chroma sample.
            Layout::Nv12 => Planes::Nv12([extent(0, luma, 1), extent(1, chroma, 2)]),
            Layout::Planar => Planes::Planar([
                extent(0, luma, 1),
                extent(1, chroma, 1),
                extent(2, chroma, 1),
            ]),
        };
        let samples = extents
            .try_map(|extent| samples_of(&frame, extent).ok_or(DecodeError::PictureLayout))?;
        Ok(Self {
            frame,
            size: visible.size(),
            samples,
        })
    }

    pub(crate) fn size(&self) -> FrameSize {
        self.size
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        let mut color_space = self.frame.color_space();
        // FFmpeg's `yuvj` formats are full range whatever range the frame names.
        color_space.full_range |=
            self.frame.get().format == ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P as c_int;
        color_space
    }

    pub(crate) fn planes(&self) -> HostPlanes<'_> {
        self.samples.as_ref().map(|samples| {
            let Samples {
                first,
                stride,
                row_bytes,
                rows,
            } = *samples;
            // SAFETY: `new` checked that every row of `row_bytes` bytes from `first`,
            // `stride` bytes apart, lies within the buffer FFmpeg holds for this plane, where
            // the decoder or the transfer wrote the visible samples, and `self.frame` keeps
            // that buffer alive and unchanged for as long as the borrow of `self` lasts.
            unsafe { Plane::strided(first, stride, row_bytes, rows) }
        })
    }
}

/// Returns where the samples `extent` describes are in the buffer `frame` holds for the plane.
fn samples_of(frame: &Frame, extent: Extent) -> Option<Samples> {
    let raw = frame.get();
    let data = *raw.data.get(extent.index)?;
    let stride = usize::try_from(*raw.linesize.get(extent.index)?).ok()?;
    let plane = c_int::try_from(extent.index).ok()?;
    // SAFETY: the frame is valid; FFmpeg returns the buffer holding `data[index]`, or null.
    let buffer = unsafe { ffi::av_frame_get_plane_buffer(frame.as_ptr(), plane).as_ref() }?;
    let start = NonNull::new(buffer.data)?.cast::<MaybeUninit<u8>>();
    // SAFETY: FFmpeg allocated `size` bytes at `data` for the buffer, which `frame` keeps alive
    // and nothing writes once the picture is decoded.
    let buffer = unsafe { std::slice::from_raw_parts(start.as_ptr(), buffer.size) };
    samples_in(buffer, data, stride, extent)
}

/// Returns where the samples `extent` describes are in a plane whose rows start at `data`,
/// `stride` bytes apart, when every row of them lies within `buffer`; the last row need not have
/// a full stride after it.
fn samples_in(
    buffer: &[MaybeUninit<u8>],
    data: *const u8,
    stride: usize,
    extent: Extent,
) -> Option<Samples> {
    let Extent {
        region:
            Region {
                left,
                top,
                size: FrameSize { width, height },
            },
        bytes_per_sample,
        ..
    } = extent;
    let left_bytes = usize::try_from(left.checked_mul(bytes_per_sample)?).ok()?;
    let row_bytes = width.checked_mul(bytes_per_sample)?;
    let within_row = left_bytes.checked_add(row_bytes as usize)? <= stride;
    if !within_row || height == 0 {
        return None;
    }
    let offset = stride.checked_mul(top as usize)?.checked_add(left_bytes)?;
    let length = stride
        .checked_mul(height as usize - 1)?
        .checked_add(row_bytes as usize)?;
    let first = data
        .addr()
        .checked_sub(buffer.as_ptr().addr())?
        .checked_add(offset)?;
    let samples = buffer.get(first..first.checked_add(length)?)?;
    Some(Samples {
        first: NonNull::from(samples).cast(),
        stride,
        row_bytes,
        rows: height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// One plane of a test frame: `rows` rows of `row_bytes` bytes, `stride` bytes apart.
    struct TestPlane {
        row_bytes: u32,
        rows: u32,
        stride: u32,
    }

    /// Returns a `width` x `height` frame of `format` with `planes`, whose buffers end
    /// `slack` bytes after each plane's last sample, a negative slack cutting into it.
    ///
    /// Each byte holds its offset in its buffer, so a test sees which bytes a plane reads.
    fn frame(
        format: ffi::AVPixelFormat,
        width: u32,
        height: u32,
        planes: &[TestPlane],
        slack: isize,
    ) -> Frame {
        let frame = Frame::alloc().expect("a frame");
        // SAFETY: the frame is freshly allocated and owned here; each plane points at the
        // start of a buffer the frame holds a reference to, and is written within it.
        unsafe {
            let raw = &mut *frame.as_ptr();
            raw.format = format as c_int;
            raw.width = c_int::try_from(width).expect("a width");
            raw.height = c_int::try_from(height).expect("a height");
            for (index, plane) in planes.iter().enumerate() {
                let length =
                    (plane.rows as usize - 1) * plane.stride as usize + plane.row_bytes as usize;
                let length = length.saturating_add_signed(slack);
                let buffer = ffi::av_buffer_alloc(length);
                for offset in 0..length {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "the offset wraps on purpose, as a marker of where a byte is"
                    )]
                    (*buffer).data.add(offset).write(offset as u8);
                }
                raw.buf[index] = buffer;
                raw.data[index] = (*buffer).data;
                raw.linesize[index] = c_int::try_from(plane.stride).expect("a stride");
            }
        }
        frame
    }

    /// Returns a `width` x `height` planar 4:2:0 frame whose planes are `stride` bytes
    /// apart, its chroma planes half that.
    fn planar_frame(width: u32, height: u32, stride: u32, slack: isize) -> Frame {
        let chroma = FrameSize { width, height }.chroma();
        let plane = |row_bytes, rows, stride| TestPlane {
            row_bytes,
            rows,
            stride,
        };
        frame(
            ffi::AVPixelFormat::AV_PIX_FMT_YUV420P,
            width,
            height,
            &[
                plane(width, height, stride),
                plane(chroma.width, chroma.height, stride / 2),
                plane(chroma.width, chroma.height, stride / 2),
            ],
            slack,
        )
    }

    /// The visible samples of a cropped plane are read where they are, and nothing around them:
    /// the buffer is written nowhere else, so Miri fails any other read, and a plane its buffer
    /// does not hold to the last sample is refused.
    #[test]
    fn visible_samples_are_found_in_the_buffer() {
        const STRIDE: usize = 8;
        let extent = Extent {
            index: 0,
            region: Region {
                left: 2,
                top: 1,
                size: FrameSize {
                    width: 3,
                    height: 2,
                },
            },
            bytes_per_sample: 1,
        };
        // The plane starts 4 bytes into the buffer, and its last visible sample ends it.
        let mut buffer = [MaybeUninit::<u8>::uninit(); 4 + 2 * STRIDE + 5];
        for (row, sample) in (1..3).flat_map(|row| (0..3).map(move |sample| (row, sample))) {
            let value = u8::try_from(row * 10 + sample).expect("a small number");
            buffer[4 + row * STRIDE + 2 + sample].write(value);
        }
        let data = buffer[4..].as_ptr().cast::<u8>();

        let Samples {
            first,
            stride,
            row_bytes,
            rows,
        } = samples_in(&buffer, data, STRIDE, extent).expect("the buffer holds the plane");
        // SAFETY: the buffer outlives the plane, its visible samples were written above, and
        // nothing writes it while the plane lives.
        let plane = unsafe { Plane::strided(first, stride, row_bytes, rows) };
        assert_that!(
            plane.rows().collect::<Vec<_>>(),
            elements_are![eq(&[10, 11, 12]), eq(&[20, 21, 22])]
        );

        let short = &buffer[..buffer.len() - 1];
        assert_that!(samples_in(short, data, STRIDE, extent).is_none(), eq(true));
    }

    /// A plane whose stride exceeds its rows is exposed row by row, each row its samples
    /// alone, and may end right after its last row's samples.
    #[test]
    #[cfg_attr(miri, ignore = "FFmpeg allocates the frame")]
    fn strided_plane_exposes_only_its_samples() -> googletest::Result<()> {
        let picture = HostPicture::new(planar_frame(6, 4, 16, 0))?;
        let HostPlanes::Planar([luma, blue, red]) = picture.planes() else {
            return fail!("not planar");
        };

        // No slice spans the padding between rows: luma's rows are 6 of every 16 bytes.
        assert_that!(luma.contiguous(), none());
        assert_that!(
            luma.rows().map(<[u8]>::len).collect::<Vec<_>>(),
            each(eq(&6))
        );
        assert_that!(luma.rows().nth(3), some(eq(&[48, 49, 50, 51, 52, 53])));
        assert_that!(blue.row_bytes(), eq(3));
        assert_that!(red.row_count(), eq(2));
        Ok(())
    }

    /// A plane whose buffer ends before its last sample is refused rather than read past.
    #[test]
    #[cfg_attr(miri, ignore = "FFmpeg allocates the frame")]
    fn plane_past_its_buffer_is_refused() {
        let picture = HostPicture::new(planar_frame(6, 4, 16, -1));
        assert_that!(matches!(picture, Err(DecodeError::PictureLayout)), eq(true));
    }

    /// A frame keeps its cropping, so its visible rows start that far in, in luma and at
    /// half that in the interleaved chroma, and end before the right and bottom crop.
    #[test]
    #[cfg_attr(miri, ignore = "FFmpeg allocates the frame")]
    fn crop_moves_the_origin() -> googletest::Result<()> {
        // A 10 x 8 coded picture with two columns and rows to crop on every side.
        let frame = frame(
            ffi::AVPixelFormat::AV_PIX_FMT_NV12,
            10,
            8,
            &[
                TestPlane {
                    row_bytes: 10,
                    rows: 8,
                    stride: 16,
                },
                TestPlane {
                    row_bytes: 10,
                    rows: 4,
                    stride: 16,
                },
            ],
            0,
        );
        // SAFETY: the frame is owned here and nothing else reads it.
        unsafe {
            let raw = &mut *frame.as_ptr();
            raw.crop_left = 2;
            raw.crop_top = 2;
            raw.crop_right = 2;
            raw.crop_bottom = 2;
        }
        let picture = HostPicture::new(frame)?;
        assert_that!(
            picture.size(),
            eq(FrameSize {
                width: 6,
                height: 4
            })
        );
        let HostPlanes::Nv12([luma, chroma]) = picture.planes() else {
            return fail!("not NV12");
        };

        // Luma starts at row 2, column 2, and chroma at row 1, sample 1, its third byte.
        assert_that!(
            luma.rows().collect::<Vec<_>>(),
            elements_are![
                eq(&[34, 35, 36, 37, 38, 39]),
                eq(&[50, 51, 52, 53, 54, 55]),
                eq(&[66, 67, 68, 69, 70, 71]),
                eq(&[82, 83, 84, 85, 86, 87]),
            ]
        );
        assert_that!(
            chroma.rows().collect::<Vec<_>>(),
            elements_are![eq(&[18, 19, 20, 21, 22, 23]), eq(&[34, 35, 36, 37, 38, 39]),]
        );
        Ok(())
    }
}
