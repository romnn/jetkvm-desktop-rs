//! Audio output on Windows, through WASAPI.
//!
//! The default endpoint qualifies only when the device it belongs to is a codec on the
//! computer's High Definition Audio link, onboard or the GPU's HDMI and DisplayPort, whose
//! instance ID starts with `HDAUDIO\`, or a USB device, whose instance ID starts with `USB\`
//! and names its vendor and product IDs.
//! Intel Smart Sound devices, `INTELAUDIO\`, do not, as they include USB audio that cannot be
//! told apart.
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
use super::safety::{Descriptor, Endpoint, Hardware, SafeEndpoint, UsbIds, usb_id};

/// The instance ID prefix of devices on the computer's own audio controller.
const LOCAL_NOT_USB: &str = r"HDAUDIO\";

/// The instance ID prefix of USB devices and their interfaces.
const USB: &str = r"USB\";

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

    /// Returns the default endpoint, with the sound hardware of this computer it plays on.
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

/// Decides what sound hardware of this computer an endpoint of the device with instance ID
/// `parent` plays on.
fn classify(parent: &str) -> Hardware {
    let upper = parent.to_ascii_uppercase();
    if upper.starts_with(LOCAL_NOT_USB) {
        return Hardware::LocalNotUsb;
    }
    if let Some(device) = upper.strip_prefix(USB) {
        // Windows keeps no manufacturer string of a USB device.
        return usb_ids(device).map_or_else(
            || Hardware::Other(format!("its USB device {parent} names no IDs")),
            |ids| {
                Hardware::LocalUsb(Descriptor {
                    ids,
                    manufacturer: None,
                })
            },
        );
    }
    Hardware::Other(format!(
        "it belongs to {parent}, neither the computer's audio controller nor USB"
    ))
}

/// Reads the vendor and product IDs that lead the device part of a USB instance ID after its
/// `USB\`, such as `VID_1D6B&PID_0104&MI_03\7&2A1B&0&0003`.
fn usb_ids(device: &str) -> Option<UsbIds> {
    let (device, _) = device.split_once('\\')?;
    let mut parts = device.split('&');
    let id = |part: Option<&str>, prefix: &str| usb_id(part?.strip_prefix(prefix)?);
    Some(UsbIds {
        vendor: id(parts.next(), "VID_")?,
        product: id(parts.next(), "PID_")?,
    })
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

    /// Endpoints of High Definition Audio codecs are hardware off USB, and those of USB
    /// devices are those devices; Intel Smart Sound, Bluetooth and software ones, and USB ones
    /// without IDs, are neither.
    #[test]
    fn audio_controller_and_usb_endpoints_are_this_computers_hardware() {
        assert_that!(
            classify(r"HDAUDIO\FUNC_01&VEN_10EC&DEV_0256&SUBSYS_1028097D&REV_1000\4&1f4d&0&0001"),
            eq(&Hardware::LocalNotUsb)
        );
        let usb = |vendor, product| {
            Hardware::LocalUsb(Descriptor {
                ids: UsbIds { vendor, product },
                manufacturer: None,
            })
        };

        // An interface of a composite device, and a device with a single function
        assert_that!(
            classify(r"USB\VID_1D6B&PID_0104&MI_03\7&2a1b&0&0003"),
            eq(&usb(0x1d6b, 0x0104))
        );
        assert_that!(
            classify(r"usb\vid_2717&pid_5086\20190808"),
            eq(&usb(0x2717, 0x5086))
        );

        for parent in [
            r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_06&DEVTYPE_06&VEN_8086&DEV_AE50\5&2b5a&0&0600",
            r"BTHHFENUM\{0000111e-0000-1000-8000-00805f9b34fb}",
            r"ROOT\MEDIA\0000",
            r"USB\ROOT_HUB30\4&1b8d&0&0",
            r"USB\VID_1D6B&PID_+104\1",
            r"USB\VID_1D6B&PID_0104",
        ] {
            assert_that!(
                classify(parent),
                matches_pattern!(Hardware::Other(anything()))
            );
        }
    }
}
