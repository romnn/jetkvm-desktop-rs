//! Audio output and the microphone on Windows, through WASAPI.
//!
//! The endpoint stays pinned to the device whose instance ID we checked.

use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{
    BufferSize, ErrorKind, FromSample, InputStreamTimestamp, Sample as _, SampleFormat,
    SizedSample, StreamConfig, SupportedBufferSize, SupportedStreamConfig,
};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_PropertyW,
    CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW, CM_Get_Device_IDW, CM_Get_Parent,
    CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS, MAX_DEVICE_ID_LEN,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_ContainerId, DEVPROP_TYPE_GUID, DEVPROPTYPE,
};
use windows::core::{GUID, PCWSTR, w};

use super::instance;
use super::microphone::{Input, Sink};
use super::playout::Feed;
use super::safety::{Endpoint, Hardware, SafeEndpoint, UsbIds};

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

    /// Returns the default endpoint, with the sound hardware of this computer it plays on.
    pub fn default_output(&self) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
        let default = self.host.default_output_device();
        default
            .map(|default| self.endpoint(&default, cpal::Device::default_output_config))
            .transpose()
    }

    /// Returns the default microphone, with the sound hardware of this computer it belongs to.
    pub fn default_microphone(&self) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
        let default = self.host.default_input_device();
        default
            .map(|default| self.endpoint(&default, cpal::Device::default_input_config))
            .transpose()
    }

    /// Identifies the endpoint that is the `default` now, whose `config` this reads.
    fn endpoint(
        &self,
        default: &cpal::Device,
        config: fn(&cpal::Device) -> Result<SupportedStreamConfig, cpal::Error>,
    ) -> eyre::Result<Endpoint<EndpointKey>> {
        // The default device follows the system's default; the enumerated one with its ID
        // stays on this endpoint.
        let id = default.id()?;
        let device = self
            .host
            .device_by_id(&id)
            .ok_or_eyre("the default device went away")?;
        let rate = config(&device)?.sample_rate();
        let name = device.description()?.name().to_owned();
        let hardware = hardware(id.id())
            .unwrap_or_else(|| Hardware::Unidentified("its device could not be found".into()));
        Ok(Endpoint {
            key: device,
            name,
            rate,
            hardware,
        })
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
    pub fn record(
        self,
        microphone: &SafeEndpoint<EndpointKey>,
        sink: Sink,
    ) -> eyre::Result<Recording> {
        let Endpoint {
            key: device, rate, ..
        } = microphone.endpoint();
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

/// The endpoint's parent is the audio device or, for USB offload, its controller.
fn hardware(endpoint: &str) -> Option<Hardware> {
    let node = locate(&format!(r"SWD\MMDEVAPI\{endpoint}"))?;
    let mut parent = 0;
    // SAFETY: the parent node is valid for the write.
    if unsafe { CM_Get_Parent(&raw mut parent, node, 0) } != CR_SUCCESS {
        return None;
    }
    let mut buffer = [0_u16; MAX_DEVICE_ID_LEN as usize + 1];
    // SAFETY: the call writes at most the buffer's length, NUL-terminated.
    if unsafe { CM_Get_Device_IDW(parent, &mut buffer, 0) } != CR_SUCCESS {
        return None;
    }
    let length = buffer.iter().position(|&unit| unit == 0)?;
    let parent = String::from_utf16(buffer.get(..length)?).ok()?;
    Some(instance::classify(&parent, || usb_device(node)))
}

fn locate(instance: &str) -> Option<u32> {
    let wide: Vec<u16> = instance.encode_utf16().chain(std::iter::once(0)).collect();
    let mut node = 0;
    // SAFETY: the wide string is NUL-terminated and lives through the call that writes the node.
    let located = unsafe {
        CM_Locate_DevNodeW(
            &raw mut node,
            PCWSTR(wide.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    (located == CR_SUCCESS).then_some(node)
}

/// Windows groups the functions of one physical device in a container.
fn container(node: u32) -> Option<u128> {
    let key = DEVPKEY_Device_ContainerId;
    let mut id = GUID::zeroed();
    let mut kind = DEVPROPTYPE::default();
    let size = u32::try_from(size_of::<GUID>()).ok()?;
    let mut bytes = size;
    // SAFETY: the buffer holds exactly the advertised number of bytes and every GUID bit pattern is valid.
    let result = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            &raw const key,
            &raw mut kind,
            Some((&raw mut id).cast()),
            &raw mut bytes,
            0,
        )
    };
    (result == CR_SUCCESS && kind == DEVPROP_TYPE_GUID && bytes == size).then(|| id.to_u128())
}

/// Look up the endpoint's own container even when Intel's controller is its parent.
fn usb_device(endpoint: u32) -> Option<UsbIds> {
    let owner = container(endpoint)?;
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let mut length = 0;
    // SAFETY: the filter is a terminated string and the length is writable.
    if unsafe { CM_Get_Device_ID_List_SizeW(&raw mut length, w!("USB"), flags) } != CR_SUCCESS {
        return None;
    }
    let mut list = vec![0_u16; usize::try_from(length).ok()?];
    // SAFETY: the binding passes the slice's length and the same terminated filter.
    if unsafe { CM_Get_Device_ID_ListW(w!("USB"), &mut list, flags) } != CR_SUCCESS {
        return None;
    }
    let devices = list
        .split(|&unit| unit == 0)
        .take_while(|id| !id.is_empty())
        .map(|id| {
            let instance = String::from_utf16(id).ok()?;
            Some((container(locate(&instance)?)?, instance))
        });
    instance::usb_in_container(owner, devices)
}
