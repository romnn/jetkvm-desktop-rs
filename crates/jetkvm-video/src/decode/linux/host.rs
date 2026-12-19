//! Pictures in host memory, as FFmpeg's software decoders write them or a readback backend
//! copies them out of the hardware: NV12, or planar 4:2:0, which the renderer uploads as
//! they are.

use std::ffi::c_int;
use std::ptr;

use ffmpeg_sys_next as ffi;

use super::DecodeError;
use super::ffmpeg::Frame;
use crate::frame::{ColorSpace, FrameSize, HostPlanes, Layout, Plane};

/// A 4:2:0 picture in host memory, with planes checked to lie within their buffers.
pub(crate) struct HostPicture {
    frame: Frame,
    size: FrameSize,
    layout: Layout,
    /// The checked extent of each plane of the layout, in its order.
    spans: [Span; 3],
}

/// Where a plane's samples are in the frame's `data[index]`.
#[derive(Clone, Copy, Default)]
struct Span {
    index: usize,
    bytes_per_row: u32,
    rows: u32,
    /// The bytes from the plane's first sample to the end of its last row's samples.
    length: usize,
}

/// The samples one plane of a layout holds.
#[derive(Clone, Copy)]
struct Extent {
    index: usize,
    /// Bytes of samples per row.
    row_bytes: u32,
    rows: u32,
}

impl HostPicture {
    /// Checks that `frame` holds an 8-bit 4:2:0 picture in a layout the renderer draws, with
    /// every plane inside the buffer FFmpeg allocated for it.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::PixelFormat`] for any other format, such as the 10-bit
    /// `yuv420p10le` of a Main10 stream, and for planes that do not fit their buffers.
    pub(super) fn new(frame: Frame) -> Result<Self, DecodeError> {
        let raw = frame.get();
        let unsupported = DecodeError::PixelFormat(raw.format);
        let (Ok(width), Ok(height)) = (u32::try_from(raw.width), u32::try_from(raw.height)) else {
            return Err(unsupported);
        };
        if width == 0 || height == 0 {
            return Err(unsupported);
        }
        let size = FrameSize { width, height };
        let chroma = size.chroma();
        let luma = Extent {
            index: 0,
            row_bytes: width,
            rows: height,
        };
        let nv12;
        let planar;
        let (layout, extents): (Layout, &[Extent]) = match raw.format {
            format if format == ffi::AVPixelFormat::AV_PIX_FMT_NV12 as c_int => {
                nv12 = [
                    luma,
                    Extent {
                        index: 1,
                        row_bytes: chroma.width * 2,
                        rows: chroma.height,
                    },
                ];
                (Layout::Nv12, &nv12)
            }
            format
                if format == ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as c_int
                    || format == ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P as c_int =>
            {
                let plane = |index| Extent {
                    index,
                    row_bytes: chroma.width,
                    rows: chroma.height,
                };
                planar = [luma, plane(1), plane(2)];
                (Layout::Planar, &planar)
            }
            _ => return Err(unsupported),
        };
        let mut spans = [Span::default(); 3];
        for (span, extent) in spans.iter_mut().zip(extents) {
            *span = span_of(&frame, extent).ok_or(DecodeError::PixelFormat(raw.format))?;
        }
        Ok(Self {
            frame,
            size,
            layout,
            spans,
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
        let [first, second, third] = self.spans.map(|span| self.plane(span));
        match self.layout {
            Layout::Nv12 => HostPlanes::Nv12([first, second]),
            Layout::Planar => HostPlanes::Planar([first, second, third]),
        }
    }

    fn plane(&self, span: Span) -> Plane<'_> {
        let Span {
            index,
            bytes_per_row,
            rows,
            length,
        } = span;
        let data = self
            .frame
            .get()
            .data
            .get(index)
            .copied()
            .unwrap_or(ptr::null_mut());
        let bytes = if data.is_null() || length == 0 {
            &[][..]
        } else {
            // SAFETY: `new` checked that the `length` bytes from `data` lie within the
            // buffer FFmpeg holds for this plane, and `self.frame` keeps that buffer alive
            // for as long as the borrow lasts.
            unsafe { std::slice::from_raw_parts(data, length) }
        };
        Plane {
            bytes,
            bytes_per_row,
            rows,
        }
    }
}

/// Returns where the samples `extent` describes are, when every row of them lies within the
/// buffer that holds the plane; the last row need not have a full stride after it.
fn span_of(frame: &Frame, extent: &Extent) -> Option<Span> {
    let Extent {
        index,
        row_bytes,
        rows,
    } = *extent;
    let raw = frame.get();
    let data = *raw.data.get(index)?;
    let bytes_per_row = u32::try_from(*raw.linesize.get(index)?).ok()?;
    if data.is_null() || bytes_per_row < row_bytes || rows == 0 {
        return None;
    }
    let length = (bytes_per_row as usize)
        .checked_mul(rows as usize - 1)?
        .checked_add(row_bytes as usize)?;
    let plane = c_int::try_from(index).ok()?;
    // SAFETY: the frame is valid; FFmpeg returns the buffer holding `data[index]`, or null.
    let buffer = unsafe { ffi::av_frame_get_plane_buffer(frame.as_ptr(), plane).as_ref() }?;
    let start = buffer.data as usize;
    let end = start.checked_add(buffer.size)?;
    let first = data as usize;
    (first >= start && first.checked_add(length)? <= end).then_some(Span {
        index,
        bytes_per_row,
        rows,
        length,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Returns a `width` x `height` planar 4:2:0 frame whose planes are `stride` bytes apart
    /// and whose buffers end `slack` bytes after each plane's last sample, a negative slack
    /// cutting into it.
    fn planar_frame(width: u32, height: u32, stride: u32, slack: isize) -> Frame {
        let frame = Frame::alloc().expect("a frame");
        let chroma = FrameSize { width, height }.chroma();
        let planes = [
            (width, height, stride),
            (chroma.width, chroma.height, stride / 2),
            (chroma.width, chroma.height, stride / 2),
        ];
        // SAFETY: the frame is freshly allocated and owned here; each plane points at the
        // start of a buffer the frame holds a reference to.
        unsafe {
            let raw = &mut *frame.as_ptr();
            raw.format = ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
            raw.width = c_int::try_from(width).expect("a width");
            raw.height = c_int::try_from(height).expect("a height");
            for (index, (row_bytes, rows, stride)) in planes.into_iter().enumerate() {
                let length = (rows as usize - 1) * stride as usize + row_bytes as usize;
                let buffer = ffi::av_buffer_allocz(length.saturating_add_signed(slack));
                raw.buf[index] = buffer;
                raw.data[index] = (*buffer).data;
                raw.linesize[index] = c_int::try_from(stride).expect("a stride");
            }
        }
        frame
    }

    /// A plane may end right after its last row's samples, without a full stride after them.
    #[test]
    fn last_row_needs_no_full_stride() -> googletest::Result<()> {
        let picture = HostPicture::new(planar_frame(6, 4, 16, 0))?;
        let HostPlanes::Planar([luma, blue, red]) = picture.planes() else {
            return fail!("not planar");
        };
        assert_that!(luma.bytes, len(eq(3 * 16 + 6)));
        assert_that!(luma.bytes_per_row, eq(16));
        assert_that!(blue.bytes, len(eq(8 + 3)));
        assert_that!(red.rows, eq(2));
        Ok(())
    }

    /// A plane whose buffer ends before its last sample is refused rather than read past.
    #[test]
    fn plane_past_its_buffer_is_refused() {
        let picture = HostPicture::new(planar_frame(6, 4, 16, -1));
        assert_that!(
            matches!(picture, Err(DecodeError::PixelFormat(_))),
            eq(true)
        );
    }
}
