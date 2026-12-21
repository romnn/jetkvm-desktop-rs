//! The visible part of a decoded 4:2:0 picture, which every backend reads from FFmpeg's frame
//! the same way.

use jetkvm_desktop_ffmpeg_sys as ffi;

use super::DecodeError;
use crate::frame::FrameSize;

/// The visible part of a decoded 4:2:0 picture, in luma samples from the top-left corner of
/// the planes FFmpeg decoded it into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Visible {
    left: u32,
    top: u32,
    size: FrameSize,
}

/// A rectangle of one plane, in samples of that plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Region {
    pub(super) left: u32,
    pub(super) top: u32,
    pub(super) size: FrameSize,
}

impl Visible {
    /// Reads the visible part of `frame` from its coded size and its cropping.
    ///
    /// The decoder leaves all cropping on the frame (`apply_cropping` off), as FFmpeg would
    /// apply it differently per backend (`av_frame_apply_cropping` in `libavutil/frame.c`).
    /// A hardware frame read back to host memory keeps it, as `av_frame_copy_props` copies
    /// it, so every backend's frame is cropped here alone.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::PictureLayout`] when the visible part is empty, or starts at
    /// an odd row or column, where 4:2:0 chroma cannot start.
    /// H.264 and H.265 crop 4:2:0 pictures in steps of two luma samples, so only a malformed
    /// frame does.
    pub(super) fn of(frame: &ffi::AVFrame) -> Result<Self, DecodeError> {
        let read = || {
            let width = u32::try_from(frame.width).ok()?;
            let height = u32::try_from(frame.height).ok()?;
            let crop = |samples: usize| u32::try_from(samples).ok();
            let left = crop(frame.crop_left)?;
            let top = crop(frame.crop_top)?;
            let size = FrameSize {
                width: width
                    .checked_sub(left)?
                    .checked_sub(crop(frame.crop_right)?)?,
                height: height
                    .checked_sub(top)?
                    .checked_sub(crop(frame.crop_bottom)?)?,
            };
            let usable = size.width > 0
                && size.height > 0
                && left.is_multiple_of(2)
                && top.is_multiple_of(2);
            usable.then_some(Self { left, top, size })
        };
        read().ok_or(DecodeError::PictureLayout)
    }

    pub(super) fn size(self) -> FrameSize {
        self.size
    }

    /// The visible luma samples.
    pub(super) fn luma(self) -> Region {
        let Self { left, top, size } = self;
        Region { left, top, size }
    }

    /// The visible chroma samples, one per two-by-two block of luma samples.
    pub(super) fn chroma(self) -> Region {
        let Self { left, top, size } = self;
        Region {
            left: left / 2,
            top: top / 2,
            size: size.chroma(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A frame of a coded size with the left and top cropping on it.
    fn cropped(left: usize, top: usize) -> ffi::AVFrame {
        // SAFETY: an `AVFrame` is plain data, for which all zeroes is a valid value.
        let mut frame: ffi::AVFrame = unsafe { std::mem::zeroed() };
        frame.width = 1928;
        frame.height = 1090;
        frame.crop_left = left;
        frame.crop_top = top;
        frame
    }

    /// An odd origin, which 4:2:0 chroma cannot start at, and cropping beyond the frame
    /// are refused.
    #[test]
    fn odd_or_empty_crop_is_refused() {
        for (left, top) in [(1, 0), (0, 3), (1928, 0)] {
            assert_that!(
                matches!(
                    Visible::of(&cropped(left, top)),
                    Err(DecodeError::PictureLayout)
                ),
                eq(true),
                "left {left}, top {top}"
            );
        }
    }
}
