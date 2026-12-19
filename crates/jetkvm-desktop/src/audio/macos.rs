//! Audio output on macOS, through Core Audio.
//!
//! The default output is traced to its hardware by its transport type, and a USB output to
//! the attached device its UID names by location or serial number, as Apple's USB audio
//! driver builds it.
//! The stream is opened on that device by its UID, so a later change of the default cannot
//! move it into a JetKVM.

use std::ffi::c_void;
use std::ptr::{NonNull, null};

use color_eyre::eyre::{self, OptionExt as _};
use cpal::traits::{DeviceTrait as _, HostTrait as _};
use cpal::{DeviceId, HostId};
use nusb::DeviceInfo;
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyTransportType,
    kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE,
    kAudioDeviceTransportTypeBuiltIn, kAudioDeviceTransportTypeDisplayPort,
    kAudioDeviceTransportTypeHDMI, kAudioDeviceTransportTypePCI, kAudioDeviceTransportTypeUSB,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
};
use objc2_core_foundation::{CFRetained, CFString};

pub use super::output::Stream;
use super::playout::Feed;
use super::safety::{Endpoint, Hardware, SafeEndpoint};
use super::usb::Attached;

/// Where a USB device sits, as Core Audio names USB outputs by it.
#[derive(Debug, Clone)]
pub struct UsbPlace {
    location_id: u32,
    serial_number: Option<String>,
}

/// An output device, pinned to itself rather than to the default.
pub type EndpointKey = cpal::Device;

/// Reads where `device` sits.
#[expect(
    clippy::unnecessary_wraps,
    reason = "every platform shares this signature, and on the others reading it can fail"
)]
pub fn usb_place(device: &DeviceInfo) -> Option<UsbPlace> {
    Some(UsbPlace {
        location_id: device.location_id(),
        serial_number: device
            .serial_number()
            .filter(|serial| !serial.is_empty())
            .map(Into::into),
    })
}

/// The transports of hardware no JetKVM attaches to.
const OTHER_BUSES: [u32; 6] = [
    kAudioDeviceTransportTypeBuiltIn,
    kAudioDeviceTransportTypePCI,
    kAudioDeviceTransportTypeHDMI,
    kAudioDeviceTransportTypeDisplayPort,
    kAudioDeviceTransportTypeBluetooth,
    kAudioDeviceTransportTypeBluetoothLE,
];

/// Returns the default output, traced to its hardware among the attached `usb` devices.
pub fn default_output(usb: &[&Attached]) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
    let system = AudioObjectID::try_from(kAudioObjectSystemObject)?;
    let Some(default) = u32_property(system, kAudioHardwarePropertyDefaultOutputDevice)
        .filter(|&device| device != 0)
    else {
        return Ok(None);
    };
    let uid = string_property(default, kAudioDevicePropertyDeviceUID)
        .ok_or_eyre("the default output has no UID")?;
    let transport = u32_property(default, kAudioDevicePropertyTransportType).unwrap_or(0);
    // The enumerated device stays on this one, unlike the default device, which cpal moves
    // to whatever becomes the default.
    let device = cpal::default_host()
        .device_by_id(&DeviceId::new(HostId::CoreAudio, &uid))
        .ok_or_eyre("the default output went away")?;
    let config = device.default_output_config()?;
    let name = device
        .description()
        .map_or_else(|_| uid.clone(), |description| description.name().to_owned());
    Ok(Some(Endpoint {
        key: device,
        name,
        rate: config.sample_rate(),
        hardware: trace(transport, &uid, usb),
    }))
}

/// Plays `feed` on `endpoint`.
pub fn open(endpoint: &SafeEndpoint<EndpointKey>, feed: Feed) -> eyre::Result<Stream> {
    let Endpoint { key, rate, .. } = endpoint.endpoint();
    super::output::play(key, *rate, feed)
}

/// Traces an output of `transport` type with `uid` to its hardware.
fn trace(transport: u32, uid: &str, usb: &[&Attached]) -> Hardware {
    if OTHER_BUSES.contains(&transport) {
        return Hardware::OtherBus;
    }
    if transport != kAudioDeviceTransportTypeUSB {
        return Hardware::Unresolved(format!(
            "it is a virtual, aggregate, network or other output of transport {:?}",
            String::from_utf8_lossy(&transport.to_be_bytes())
        ));
    }
    let devices: Vec<_> = usb
        .iter()
        .filter(|device| device.place.as_ref().is_some_and(|place| names(uid, place)))
        .map(|device| device.descriptor.clone())
        .collect();
    match devices.len() {
        0 => Hardware::Unresolved("no attached USB device matches its UID".into()),
        1 => Hardware::Usb(devices),
        _ => Hardware::Unresolved("several attached USB devices match its UID".into()),
    }
}

/// Whether a USB output's `uid` names the device at `place`: Apple's USB audio driver puts
/// the device's serial number in it, or its location ID in hexadecimal when it has none.
fn names(uid: &str, place: &UsbPlace) -> bool {
    uid.split(':').any(|part| {
        place.serial_number.as_deref() == Some(part)
            || u32::from_str_radix(part, 16).ok() == Some(place.location_id)
    })
}

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// Reads a property of `object` whose value is a `u32`.
fn u32_property(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<u32> {
    let address = address(selector);
    let mut value = 0_u32;
    let mut size = u32::try_from(size_of::<u32>()).ok()?;
    // SAFETY: the address, size and value pointers are valid for the call, and Core Audio
    // writes at most `size` bytes, which it checks against the property's type.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    (status == 0).then_some(value)
}

/// Reads a property of `object` whose value is a string.
fn string_property(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<String> {
    let address = address(selector);
    let mut value: *const CFString = null();
    let mut size = u32::try_from(size_of::<*const CFString>()).ok()?;
    // SAFETY: as in `u32_property`, for a property whose value is a `CFStringRef`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    let value = NonNull::new(value.cast_mut()).filter(|_| status == 0)?;
    // SAFETY: Core Audio returns the string retained, under the create rule, so it is
    // released once here.
    let string = unsafe { CFRetained::from_raw(value) };
    Some(string.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::safety::{Descriptor, UsbIds};
    use googletest::prelude::*;

    fn attached(location_id: u32, serial_number: Option<&str>, vendor: u16) -> Attached {
        Attached {
            descriptor: Descriptor {
                ids: UsbIds {
                    vendor,
                    product: 0x0104,
                },
                manufacturer: None,
            },
            place: Some(UsbPlace {
                location_id,
                serial_number: serial_number.map(Into::into),
            }),
        }
    }

    /// A USB output is traced to the device its UID names by location or serial number,
    /// and stays unresolved when none or several do.
    #[test]
    fn usb_outputs_are_traced_by_their_uid() {
        let jetkvm = attached(0x1420_0000, None, 0x1d6b);
        let interface = attached(0x1430_0000, Some("UR22-0042"), 0x0499);
        let usb = [&jetkvm, &interface];
        assert_that!(
            trace(
                kAudioDeviceTransportTypeUSB,
                "AppleUSBAudioEngine:JetKVM:USB Emulation Device:14200000:2,1",
                &usb
            ),
            eq(&Hardware::Usb(vec![jetkvm.descriptor.clone()]))
        );
        assert_that!(
            trace(
                kAudioDeviceTransportTypeUSB,
                "AppleUSBAudioEngine:Yamaha:Steinberg UR22:UR22-0042:1",
                &usb
            ),
            eq(&Hardware::Usb(vec![interface.descriptor.clone()]))
        );
        assert_that!(
            trace(
                kAudioDeviceTransportTypeUSB,
                "AppleUSBAudioEngine:Other:Device:1:1",
                &usb
            ),
            matches_pattern!(Hardware::Unresolved(contains_substring("no attached")))
        );
    }

    /// Built-in outputs are on another bus, and aggregate devices are unresolved.
    #[test]
    fn other_transports_are_another_bus_or_unresolved() {
        assert_that!(
            trace(
                kAudioDeviceTransportTypeBuiltIn,
                "BuiltInSpeakerDevice",
                &[]
            ),
            eq(&Hardware::OtherBus)
        );
        assert_that!(
            trace(
                objc2_core_audio::kAudioDeviceTransportTypeAggregate,
                "Aggregate",
                &[]
            ),
            matches_pattern!(Hardware::Unresolved(anything()))
        );
    }
}
