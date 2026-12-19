//! Hardware video decoding and GPU drawing for JetKVM streams.
//!
//! [`Decoder`] turns encoded access units into [`DecodedFrame`]s with the platform's
//! hardware decoder, and [`VideoRenderer`] draws them with wgpu.
//! The crate depends on neither a window toolkit nor the JetKVM protocol.

pub mod decode;
pub mod frame;
pub mod render;

pub use decode::{DecodeError, Decoder, GraphicsDevice, VideoContext, request_device};
pub use frame::{AccessUnit, Codec, DecodedFrame, FrameSize};
pub use render::{VideoRenderer, Viewport};
