//! The host-memory picture type when neither the `nvdec` nor the `vaapi` backend is
//! enabled, so no such picture exists.

use crate::frame::{ColorSpace, FrameSize, Nv12};

/// A host-memory picture, which no enabled backend produces.
pub(crate) enum HostPicture {}

impl HostPicture {
    pub(crate) fn size(&self) -> FrameSize {
        match *self {}
    }

    pub(crate) fn color_space(&self) -> ColorSpace {
        match *self {}
    }

    pub(crate) fn nv12(&self) -> Nv12<'_> {
        match *self {}
    }
}
