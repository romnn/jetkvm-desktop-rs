//! Hardware decoding, one implementation per platform.
//!
//! See [ADR 3](../../../../adr/0003-hardware-decoding-per-platform.md).

use crate::frame::{AccessUnit, DecodedFrame};

cfg_select! {
    target_os = "linux" => {
        #[expect(unsafe_code, reason = "FFmpeg is a C library reached through raw FFI")]
        pub(crate) mod linux;
        pub(crate) use linux as platform;
    }
    target_os = "macos" => {
        #[expect(
            unsafe_code,
            reason = "VideoToolbox, CoreMedia and CoreVideo are C frameworks reached through \
                      raw FFI"
        )]
        pub(crate) mod macos;
        pub(crate) use macos as platform;
    }
    windows => {
        #[expect(
            unsafe_code,
            reason = "Media Foundation and Direct3D 11 are COM interfaces reached through raw FFI"
        )]
        pub(crate) mod windows;
        pub(crate) use windows as platform;
    }
    _ => {
        pub(crate) mod unsupported;
        pub(crate) use unsupported as platform;
    }
}

pub use platform::{DecodeError, VideoContext, request_device};

/// A `wgpu` device, queue, and platform video context created together so the decoder and
/// renderer can share the GPU without copying frames through host memory.
pub struct GraphicsDevice {
    /// The `wgpu` device for rendering.
    pub device: wgpu::Device,
    /// The `wgpu` queue for rendering.
    pub queue: wgpu::Queue,
    /// Shared GPU context passed to [`Decoder::with_context`].
    pub video: VideoContext,
}

/// A hardware video decoder.
///
/// It decodes every access unit in order, because later units reference earlier ones, but
/// hands out only the newest picture, and only when asked: transferring a picture out of
/// the decoder costs work, so pictures that would be replaced before they are shown are
/// skipped.
/// After an error, feed it only from the next keyframe on.
pub struct Decoder {
    inner: platform::Decoder,
}

impl Decoder {
    /// Creates a decoder without a shared GPU context; hardware is opened on the first
    /// access unit.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: platform::Decoder::new(),
        }
    }

    /// Creates a decoder bound to `context` so decoded pictures stay in GPU memory when the
    /// platform supports it.
    #[must_use]
    pub fn with_context(context: VideoContext) -> Self {
        Self {
            inner: platform::Decoder::with_context(context),
        }
    }

    /// Decodes one access unit, keeping the newest picture it completes.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when no hardware decoder is available for the codec or the
    /// stream cannot be decoded; the caller should then request a keyframe.
    pub fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        self.inner.decode(unit)
    }

    /// Takes the newest decoded picture, or `None` when no picture completed since the
    /// last call.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when the picture cannot be copied out of the decoder.
    pub fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        self.inner.take_picture()
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}
