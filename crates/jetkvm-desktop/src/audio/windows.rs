//! Audio output on Windows, through WASAPI.
//!
//! The default endpoint qualifies only when the device it belongs to is a High Definition
//! Audio or Intel Smart Sound function, which sits on the computer's own audio controller:
//! its instance ID starts with `HDAUDIO\` or `INTELAUDIO\`.
//! The stream is opened on that endpoint itself, so a later change of the default cannot
//! move it.

use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_IDW, CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
    MAX_DEVICE_ID_LEN,
};
use windows::core::PCWSTR;

use super::playout::Feed;
use super::safety::{Endpoint, Hardware, SafeEndpoint};

/// The instance ID prefixes of devices on the computer's own audio controller.
const LOCAL_NOT_USB: [&str; 2] = [r"HDAUDIO\", r"INTELAUDIO\"];

/// The period the output is asked for, 10 ms, within what it supports.
const PERIOD: Duration = Duration::from_millis(10);

/// How long the system may take to start the stream.
const START_TIMEOUT: Duration = Duration::from_secs(2);

/// A stream, which plays until dropped.
pub struct Stream {
    #[expect(dead_code, reason = "dropping the stream stops it")]
    stream: cpal::Stream,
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

    /// Returns the default endpoint, with whether it is sound hardware of this computer off
    /// USB.
    pub fn default_output(&self) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
        let Some(default) = self.host.default_output_device() else {
            return Ok(None);
        };
        // The default device follows the system's default; the enumerated one with its ID
        // stays on this endpoint.
        let id = default.id()?;
        let device = self
            .host
            .device_by_id(&id)
            .ok_or_eyre("the default output went away")?;
        let config = device.default_output_config()?;
        let name = device.description()?.name().to_owned();
        let hardware = match parent_instance(id.id()) {
            Some(parent) => classify(&parent),
            None => Hardware::Other("its device could not be found".into()),
        };
        Ok(Some(Endpoint {
            key: device,
            name,
            rate: config.sample_rate(),
            hardware,
        }))
    }

    /// Plays `feed` on `endpoint`.
    #[expect(
        clippy::unused_self,
        reason = "every platform shares this signature, and on Linux the connection opens it"
    )]
    pub fn open(&self, endpoint: &SafeEndpoint<EndpointKey>, feed: Feed) -> eyre::Result<Stream> {
        let Endpoint {
            key: device, rate, ..
        } = endpoint.endpoint();
        let supported = device.default_output_config()?;
        let period =
            u32::try_from(u128::from(*rate) * PERIOD.as_millis() / 1000).unwrap_or(u32::MAX);
        let buffer_size = match supported.buffer_size() {
            SupportedBufferSize::Range { min, max } => BufferSize::Fixed(period.clamp(*min, *max)),
            SupportedBufferSize::Unknown => BufferSize::Default,
        };
        let config = StreamConfig {
            channels: supported.channels(),
            sample_rate: *rate,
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

/// Decides whether an endpoint of the device with instance ID `parent` is sound hardware of
/// this computer off USB.
fn classify(parent: &str) -> Hardware {
    let upper = parent.to_ascii_uppercase();
    if LOCAL_NOT_USB.iter().any(|prefix| upper.starts_with(prefix)) {
        Hardware::LocalNotUsb
    } else {
        Hardware::Other(format!(
            "it belongs to {parent}, not to the computer's audio controller"
        ))
    }
}

/// Returns the instance ID of the device the endpoint `endpoint` belongs to: the parent of
/// its software device, `SWD\MMDEVAPI\` and the endpoint's ID.
fn parent_instance(endpoint: &str) -> Option<String> {
    let instance: Vec<u16> = format!(r"SWD\MMDEVAPI\{endpoint}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut node = 0;
    // SAFETY: `instance` is a NUL-terminated wide string that outlives the call, and `node`
    // is valid for the write.
    let located = unsafe {
        CM_Locate_DevNodeW(
            &raw mut node,
            PCWSTR(instance.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    let mut parent = 0;
    // SAFETY: `parent` is valid for the write.
    if located != CR_SUCCESS || unsafe { CM_Get_Parent(&raw mut parent, node, 0) } != CR_SUCCESS {
        return None;
    }
    let mut buffer = [0_u16; MAX_DEVICE_ID_LEN as usize + 1];
    // SAFETY: the call writes at most the buffer's length, NUL-terminated.
    if unsafe { CM_Get_Device_IDW(parent, &mut buffer, 0) } != CR_SUCCESS {
        return None;
    }
    let length = buffer.iter().position(|&unit| unit == 0)?;
    String::from_utf16(buffer.get(..length)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Endpoints of High Definition Audio and Intel Smart Sound functions qualify; USB,
    /// Bluetooth and software ones do not.
    #[test]
    fn only_the_audio_controllers_functions_qualify() {
        assert_that!(
            classify(r"HDAUDIO\FUNC_01&VEN_10EC&DEV_0256&SUBSYS_1028097D&REV_1000\4&1f4d&0&0001"),
            eq(&Hardware::LocalNotUsb)
        );
        assert_that!(
            classify(r"IntelAudio\FUNC_01&VEN_8086"),
            eq(&Hardware::LocalNotUsb)
        );
        for parent in [
            r"USB\VID_1D6B&PID_0104&MI_03\7&2a1b&0&0003",
            r"BTHHFENUM\{0000111e-0000-1000-8000-00805f9b34fb}",
            r"ROOT\MEDIA\0000",
        ] {
            assert_that!(
                classify(parent),
                matches_pattern!(Hardware::Other(anything()))
            );
        }
    }
}
