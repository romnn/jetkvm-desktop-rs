//! Audio output and the microphone on Windows, through WASAPI.
//!
//! Each stream stays pinned to the device that was the default when it opened.

use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{
    BufferSize, ErrorKind, FromSample, InputStreamTimestamp, Sample as _, SampleFormat,
    SizedSample, StreamConfig, SupportedBufferSize, SupportedStreamConfig,
};

use super::Endpoint;
use super::microphone::{Input, Sink};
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

/// A recording, which holds its microphone until dropped.
pub type Recording = cpal::Stream;

impl Input for Recording {
    fn start(&self) -> eyre::Result<()> {
        Ok(self.play()?)
    }
}

/// Lets the user decide whether the app may use a microphone, where the system asks for that.
#[expect(
    clippy::unused_async,
    reason = "every platform shares this signature, and macOS asks the user"
)]
pub async fn permission() -> eyre::Result<()> {
    Ok(())
}

/// An audio endpoint, pinned to itself rather than to the default.
pub type EndpointKey = cpal::Device;

/// WASAPI, through cpal.
pub struct System {
    host: cpal::Host,
}

impl System {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "every platform shares this signature, and on Linux connecting can fail"
    )]
    pub fn connect() -> eyre::Result<Self> {
        Ok(Self {
            host: cpal::default_host(),
        })
    }

    /// Returns the default output endpoint.
    pub fn default_output(&self) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
        let default = self.host.default_output_device();
        default
            .map(|default| self.endpoint(&default, cpal::Device::default_output_config))
            .transpose()
    }

    /// Returns the default microphone endpoint.
    pub fn default_microphone(&self) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
        let default = self.host.default_input_device();
        default
            .map(|default| self.endpoint(&default, cpal::Device::default_input_config))
            .transpose()
    }

    /// Returns every microphone endpoint that can be opened.
    pub fn microphones(&self) -> eyre::Result<Vec<Endpoint<EndpointKey>>> {
        let devices = self.host.input_devices()?;
        let endpoint = |device| self.endpoint(&device, cpal::Device::default_input_config);
        Ok(devices.filter_map(|device| endpoint(device).ok()).collect())
    }

    /// Finds the endpoint that `device` is now, also the system's default, whose `config` this reads.
    fn endpoint(
        &self,
        device: &cpal::Device,
        config: fn(&cpal::Device) -> Result<SupportedStreamConfig, cpal::Error>,
    ) -> eyre::Result<Endpoint<EndpointKey>> {
        // The default device follows the system's default; the enumerated one with its ID
        // stays on this endpoint.
        let id = device.id()?;
        let device = self
            .host
            .device_by_id(&id)
            .ok_or_eyre("the device went away")?;
        let rate = config(&device)?.sample_rate();
        let name = device.description()?.name().to_owned();
        Ok(Endpoint {
            key: device,
            name,
            rate,
        })
    }

    /// Plays `feed` on `endpoint`.
    #[expect(
        clippy::unused_self,
        reason = "every platform shares this signature, and on Linux the connection opens it"
    )]
    pub fn open(&self, endpoint: &Endpoint<EndpointKey>, feed: Feed) -> eyre::Result<Stream> {
        let Endpoint {
            key: device, rate, ..
        } = endpoint;
        let supported = device.default_output_config()?;
        let config = config(&supported, *rate);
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

    /// Prepares to record the first channel of `microphone` into `sink`.
    #[expect(
        clippy::unused_self,
        reason = "every platform shares this signature, and on Linux the connection opens it"
    )]
    pub fn record(self, microphone: &Endpoint<EndpointKey>, sink: Sink) -> eyre::Result<Recording> {
        let Endpoint {
            key: device, rate, ..
        } = microphone;
        let supported = device.default_input_config()?;
        let config = config(&supported, *rate);
        Ok(match supported.sample_format() {
            SampleFormat::F32 => build_recording::<f32>(device, config, sink),
            SampleFormat::I16 => build_recording::<i16>(device, config, sink),
            SampleFormat::I32 => build_recording::<i32>(device, config, sink),
            SampleFormat::I24 => build_recording::<cpal::I24>(device, config, sink),
            other => eyre::bail!("the microphone's sample format {other} is not supported"),
        }?)
    }
}

/// The configuration that the system `supported` at this `rate`, with a short period.
fn config(supported: &SupportedStreamConfig, rate: u32) -> StreamConfig {
    let period = u32::try_from(u128::from(rate) * PERIOD.as_millis() / 1000).unwrap_or(u32::MAX);
    let buffer_size = match supported.buffer_size() {
        SupportedBufferSize::Range { min, max } => BufferSize::Fixed(period.clamp(*min, *max)),
        SupportedBufferSize::Unknown => BufferSize::Default,
    };
    StreamConfig {
        channels: supported.channels(),
        sample_rate: rate,
        buffer_size,
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    mut feed: Feed,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    let shared = feed.shared();
    device.build_output_stream(
        config,
        move |output: &mut [T], _| feed.fill(output, channels, T::from_sample),
        // The player reports the failure and reopens the output.
        move |_| shared.fail(),
        Some(START_TIMEOUT),
    )
}

fn build_recording<T: SizedSample>(
    device: &cpal::Device,
    config: StreamConfig,
    mut sink: Sink,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels).max(1);
    let rate = config.sample_rate;
    let signs = Arc::clone(&sink.signs);
    device.build_input_stream(
        config,
        move |input: &[T], info| {
            let InputStreamTimestamp { callback, capture } = info.timestamp();
            let first = input.iter().step_by(channels);
            let first = first.map(|&sample| f32::from_sample(sample));
            sink.write(rate, Some(callback.duration_since(capture)), first);
        },
        move |err| match err.kind() {
            // The recording goes on after these.
            ErrorKind::Xrun | ErrorKind::RealtimeDenied => {
                tracing::debug!(%err, "the microphone stumbled");
            }
            _ => signs.fail(err),
        },
        Some(START_TIMEOUT),
    )
}
