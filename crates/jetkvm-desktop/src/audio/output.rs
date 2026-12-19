//! The output stream on macOS and Windows, which cpal plays on one pinned device.

use std::time::Duration;

use color_eyre::eyre;
use cpal::traits::{DeviceTrait as _, StreamTrait as _};
use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize};

use super::playout::Feed;

/// The period the output is asked for, 10 ms, within what it supports.
const PERIOD: Duration = Duration::from_millis(10);

/// How long the system may take to start the stream.
const START_TIMEOUT: Duration = Duration::from_secs(2);

/// A stream, which plays until dropped.
pub struct Stream {
    #[expect(dead_code, reason = "dropping the stream stops it")]
    stream: cpal::Stream,
}

/// Plays `feed` on `device` at `rate` frames per second, in its own channel count and
/// sample format.
pub fn play(device: &cpal::Device, rate: u32, feed: Feed) -> eyre::Result<Stream> {
    let supported = device.default_output_config()?;
    let period = u32::try_from(u128::from(rate) * PERIOD.as_millis() / 1000).unwrap_or(u32::MAX);
    let buffer_size = match supported.buffer_size() {
        SupportedBufferSize::Range { min, max } => BufferSize::Fixed(period.clamp(*min, *max)),
        SupportedBufferSize::Unknown => BufferSize::Default,
    };
    let config = StreamConfig {
        channels: supported.channels(),
        sample_rate: rate,
        buffer_size,
    };
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(device, config, feed),
        SampleFormat::I16 => build::<i16>(device, config, feed),
        SampleFormat::I32 => build::<i32>(device, config, feed),
        SampleFormat::U16 => build::<u16>(device, config, feed),
        other => eyre::bail!("the output's sample format {other} is not supported"),
    }?;
    stream.play()?;
    Ok(Stream { stream })
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    mut feed: Feed,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    device.build_output_stream(
        config,
        move |output: &mut [T], _| feed.fill(output, channels, T::from_sample),
        // A failed stream stops asking for audio, which the player notices and reopens it.
        |err| tracing::warn!(%err, "the audio output failed"),
        Some(START_TIMEOUT),
    )
}
