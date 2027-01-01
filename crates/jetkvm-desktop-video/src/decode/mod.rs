//! Video decoding, one implementation per platform: in hardware where it can, in software
//! otherwise.
//!
//! See [ADR 3](../../../../adr/0003-hardware-decoding-per-platform.md).

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::frame::{AccessUnit, DecodedFrame};

cfg_select! {
    any(target_os = "linux", windows) => {
        #[expect(
            unsafe_code,
            reason = "FFmpeg and Vulkan are C libraries reached through raw FFI"
        )]
        pub(crate) mod ffmpeg;
        pub(crate) use ffmpeg as platform;
    }
    target_os = "macos" => {
        #[expect(
            unsafe_code,
            reason = "VideoToolbox, CoreMedia, CoreVideo and wgpu's Metal HAL are reached \
                      through unsafe FFI"
        )]
        pub(crate) mod macos;
        pub(crate) use macos as platform;
    }
    _ => {
        pub(crate) mod unsupported;
        pub(crate) use unsupported as platform;
    }
}

// Every decoder except the `vulkan` backend and macOS's Metal import hands every picture
// over in host memory.
#[cfg(not(any(
    all(any(target_os = "linux", windows), feature = "vulkan"),
    target_os = "macos"
)))]
mod host_only;
// Every hardware decoder reads the NAL units of Annex B access units and keeps the stream's
// parameter sets by ID.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod annex_b;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod store;
// The decoders that try several backends in turn.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod fallback;
// The decoders that are sent whole Annex B pictures, with the parameter sets they lack, and whoever hands
// on the pictures undecoded.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod stream;

pub use platform::{DecodeError, VideoContext, request_device};
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub use stream::Pictures;

/// Whether decoding may use the GPU's video decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Acceleration {
    /// In hardware where the platform can, and in software otherwise.
    #[default]
    Hardware,
    /// Only in software, which also leaves the GPU's video decoder unopened: the way around
    /// a broken hardware decoder or driver.
    Off,
}

/// A `wgpu` device, queue, and platform video context created together so the decoder and
/// renderer can share the GPU without copying frames through host memory.
#[derive(Clone)]
pub struct GraphicsDevice {
    /// The `wgpu` device for rendering.
    pub device: wgpu::Device,
    /// The `wgpu` queue for rendering.
    pub queue: wgpu::Queue,
    /// Shared GPU context passed to [`Decoder::with_context`].
    pub video: VideoContext,
}

/// Opens an ordinary `wgpu` device, for platforms and GPUs that share nothing with the decoder.
async fn plain_device(
    adapter: &wgpu::Adapter,
) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
    adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("jetkvm"),
            // An old GPU with OpenGL has less than the default.
            required_limits: wgpu::Limits::default().or_worse_values_from(&adapter.limits()),
            ..wgpu::DeviceDescriptor::default()
        })
        .await
}

/// A video decoder.
///
/// It decodes every access unit in order, because later units reference earlier ones, but
/// hands out only the newest picture, and only when asked: transferring a picture out of
/// the decoder costs work, so pictures that would be replaced before they are shown are
/// skipped.
///
/// It owns its recovery: after lost access units or a failed decode it skips pictures
/// until the next random-access picture, while still taking in parameter sets, and
/// [`Decoder::needs_keyframe`] says when the stream should send one.
pub struct Decoder {
    inner: platform::Decoder,
}

impl Decoder {
    /// Creates a decoder bound to `context` so decoded pictures stay in GPU memory when the
    /// platform supports it; hardware is opened on the first random-access picture.
    ///
    /// `pictures` gains one, with relaxed ordering, for each picture the decoder completes,
    /// those that a newer one replaces before [`Decoder::take_picture`] included.
    #[must_use]
    pub fn with_context(context: &VideoContext, pictures: Arc<AtomicU64>) -> Self {
        Self {
            inner: platform::Decoder::with_context(context, pictures),
        }
    }

    /// Decodes one access unit, keeping the newest picture it completes.
    ///
    /// A unit that depends on a picture the decoder does not have is skipped without an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when the unit could not be decoded, including when it gave
    /// no picture; the decoder then waits for a random-access picture, or reports, once, a
    /// stream no backend decodes.
    pub fn decode(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        self.inner.decode(unit)
    }

    /// Takes in the parameter sets of an access unit whose picture is not decoded, such as
    /// one that waited too long.
    ///
    /// A picture it holds counts as lost, as does a loss it follows, so the decoder then
    /// waits for a random-access picture; a picture already decoded stays to be taken.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when the unit's parameter sets are malformed.
    pub fn skip(&mut self, unit: AccessUnit<'_>) -> Result<(), DecodeError> {
        self.inner.skip(unit)
    }

    /// Returns whether the decoder waits for a random-access picture that a keyframe
    /// request could bring sooner.
    #[must_use]
    pub fn needs_keyframe(&self) -> bool {
        self.inner.needs_keyframe()
    }

    /// Names the backend decoding the stream, or returns `None` while none is
    /// open, such as before the first random-access picture.
    #[must_use]
    pub fn backend(&self) -> Option<&'static str> {
        self.inner.backend()
    }

    /// Takes the newest decoded picture, or `None` when no picture completed since the
    /// last call.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when the picture cannot be handed out of the decoder; the
    /// decoder then waits for a random-access picture.
    pub fn take_picture(&mut self) -> Result<Option<DecodedFrame>, DecodeError> {
        self.inner.take_picture()
    }
}
