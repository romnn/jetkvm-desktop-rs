//! Video decoding and GPU drawing for JetKVM streams.
//!
//! [`Decoder`] turns encoded access units into [`DecodedFrame`]s with the platform's
//! hardware decoder, or in software where none works, and [`VideoRenderer`] draws them with
//! wgpu.
//! The crate depends on neither a window toolkit nor the JetKVM protocol.

mod blur;
pub mod decode;
mod filter;
pub mod frame;
pub mod render;

pub use blur::Blurred;
pub use decode::{
    Acceleration, DecodeError, Decoder, GraphicsDevice, VideoContext, request_device,
};
pub use frame::{AccessUnit, Codec, DecodedFrame, FrameSize, Layout};
pub use render::{Scaling, TooLarge, VideoRenderer, Viewport};
