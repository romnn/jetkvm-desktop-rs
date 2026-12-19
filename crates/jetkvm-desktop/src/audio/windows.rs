//! Audio output on Windows, through WASAPI.
//!
//! The default endpoint is traced to its hardware by its Plug and Play container: the USB devices in
//! the same container are the physical device it plays on.
//! The stream is opened on that endpoint itself, so a later change of the default cannot
//! move it into a JetKVM.

use std::os::windows::ffi::OsStrExt as _;

use color_eyre::eyre::{self, OptionExt as _};
use cpal::InterfaceType;
use cpal::traits::{DeviceTrait as _, HostTrait as _};
use nusb::DeviceInfo;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_ContainerId, DEVPROP_TYPE_GUID, DEVPROPTYPE,
};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::STGM_READ;
use windows::Win32::System::Com::StructuredStorage::PropVariantToGUID;
use windows::core::{GUID, PCWSTR};

pub use super::output::Stream;
use super::playout::Feed;
use super::safety::{Endpoint, Hardware, SafeEndpoint};
use super::usb::Attached;

/// Where a USB device sits: the Plug and Play container that groups the functions of one physical
/// device.
pub type UsbPlace = GUID;

/// An audio endpoint, pinned to itself rather than to the default.
pub type EndpointKey = cpal::Device;

/// Reads the container of `device`.
pub fn usb_place(device: &DeviceInfo) -> Option<UsbPlace> {
    let instance: Vec<u16> = device
        .instance_id()
        .encode_wide()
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
    if located != CR_SUCCESS {
        return None;
    }
    let mut kind = DEVPROPTYPE::default();
    let mut container = GUID::zeroed();
    let mut size = u32::try_from(size_of::<GUID>()).ok()?;
    // SAFETY: the buffer is a GUID of `size` bytes, which the call writes at most.
    let read = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_ContainerId,
            &raw mut kind,
            Some((&raw mut container).cast::<u8>()),
            &raw mut size,
            0,
        )
    };
    (read == CR_SUCCESS && kind == DEVPROP_TYPE_GUID).then_some(container)
}

/// Returns the default endpoint, traced to its hardware among the attached `usb` devices.
pub fn default_output(usb: &[&Attached]) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
    let host = cpal::default_host();
    let Some(default) = host.default_output_device() else {
        return Ok(None);
    };
    // The default device follows the system's default; the enumerated one with its ID
    // stays on this endpoint.
    let id = default.id()?;
    let device = host
        .device_by_id(&id)
        .ok_or_eyre("the default output went away")?;
    let config = device.default_output_config()?;
    let description = device.description()?;
    let hardware = trace(container(&device), description.interface_type(), usb);
    Ok(Some(Endpoint {
        key: device,
        name: description.name().to_owned(),
        rate: config.sample_rate(),
        hardware,
    }))
}

/// Plays `feed` on `endpoint`.
pub fn open(endpoint: &SafeEndpoint<EndpointKey>, feed: Feed) -> eyre::Result<Stream> {
    let Endpoint { key, rate, .. } = endpoint.endpoint();
    super::output::play(key, *rate, feed)
}

/// Reads the container of the endpoint `device`.
fn container(device: &cpal::Device) -> Option<GUID> {
    let cpal::platform::DeviceInner::Wasapi(wasapi) = device.as_inner();
    let endpoint = wasapi.immdevice()?;
    let key = PROPERTYKEY {
        fmtid: DEVPKEY_Device_ContainerId.fmtid,
        pid: DEVPKEY_Device_ContainerId.pid,
    };
    // SAFETY: cpal initialized COM on this thread when it enumerated the endpoint, and the
    // property store and its value live through the calls that read them.
    unsafe {
        let store = endpoint.OpenPropertyStore(STGM_READ).ok()?;
        let value = store.GetValue(&raw const key).ok()?;
        PropVariantToGUID(&raw const value).ok()
    }
}

/// Traces an endpoint in `container`, on the bus `interface` names, to its hardware.
fn trace(container: Option<GUID>, interface: InterfaceType, usb: &[&Attached]) -> Hardware {
    let devices: Vec<_> = usb
        .iter()
        .filter(|device| device.place.is_some() && device.place == container)
        .map(|device| device.descriptor.clone())
        .collect();
    if !devices.is_empty() {
        return Hardware::Usb(devices);
    }
    match interface {
        InterfaceType::Usb => {
            Hardware::Unresolved("its USB device is not among the attached ones".into())
        }
        InterfaceType::BuiltIn
        | InterfaceType::Pci
        | InterfaceType::Hdmi
        | InterfaceType::DisplayPort
        | InterfaceType::Bluetooth => Hardware::OtherBus,
        other => Hardware::Unresolved(format!("it is an output of kind {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::safety::{Descriptor, UsbIds};
    use googletest::prelude::*;

    fn attached(container: u128, vendor: u16) -> Attached {
        Attached {
            descriptor: Descriptor {
                ids: UsbIds {
                    vendor,
                    product: 0x0104,
                },
                manufacturer: None,
            },
            place: Some(GUID::from_u128(container)),
        }
    }

    /// An endpoint is traced to the USB devices of its container, a USB endpoint without
    /// one stays unresolved, and a built-in one is on another bus.
    #[test]
    fn endpoints_are_traced_by_their_container() {
        let jetkvm = attached(0x1111, 0x1d6b);
        let webcam = attached(0x2222, 0x046d);
        let usb = [&jetkvm, &webcam];
        assert_that!(
            trace(Some(GUID::from_u128(0x1111)), InterfaceType::Usb, &usb),
            eq(&Hardware::Usb(vec![jetkvm.descriptor.clone()]))
        );
        assert_that!(
            trace(Some(GUID::from_u128(0x3333)), InterfaceType::Usb, &usb),
            matches_pattern!(Hardware::Unresolved(anything()))
        );
        assert_that!(
            trace(Some(GUID::from_u128(0x3333)), InterfaceType::BuiltIn, &usb),
            eq(&Hardware::OtherBus)
        );
        assert_that!(
            trace(None, InterfaceType::Virtual, &usb),
            matches_pattern!(Hardware::Unresolved(anything()))
        );
    }
}
