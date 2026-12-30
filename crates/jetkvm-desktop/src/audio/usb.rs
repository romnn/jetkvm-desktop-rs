//! Finds whether a JetKVM is attached to this computer by USB, and watches for changes.

use std::collections::HashMap;

use futures_util::{FutureExt as _, StreamExt as _};
use jetkvm_desktop_client::audio::UsbIdentity;
use nusb::hotplug::{HotplugEvent, HotplugWatch};
use nusb::{DeviceId, DeviceInfo, MaybeFuture as _};

/// The USB IDs every JetKVM presents by default: the Linux Foundation's multifunction
/// composite gadget.
const DEFAULT_VENDOR: u16 = 0x1d6b;
const DEFAULT_PRODUCT: u16 = 0x0104;

/// The manufacturer string every JetKVM presents by default.
const DEFAULT_MANUFACTURER: &str = "JetKVM";

/// What a USB device attached to this computer says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Device {
    vendor: u16,
    product: u16,
    manufacturer: Option<String>,
}

impl Device {
    fn from_info(info: &DeviceInfo) -> Self {
        Self {
            vendor: info.vendor_id(),
            product: info.product_id(),
            manufacturer: info.manufacturer_string().map(Into::into),
        }
    }

    fn is_jetkvm(&self, configured: Option<UsbIdentity>) -> bool {
        let default = self.vendor == DEFAULT_VENDOR && self.product == DEFAULT_PRODUCT;
        let named = self.manufacturer.as_deref() == Some(DEFAULT_MANUFACTURER);
        let custom = configured
            .is_some_and(|ids| self.vendor == ids.vendor_id && self.product == ids.product_id);
        default || named || custom
    }
}

/// The USB devices attached to this computer, kept current as devices come and go.
///
/// Whatever cannot be listed counts as absent.
pub struct Usb {
    watch: Option<HotplugWatch>,
    devices: HashMap<DeviceId, Device>,
}

impl Usb {
    /// Lists the attached devices, watching for changes first so none is missed between
    /// the two.
    pub fn open() -> Self {
        let watch = nusb::watch_devices()
            .inspect_err(|err| tracing::debug!(%err, "watching USB devices failed"))
            .ok();
        let devices = nusb::list_devices()
            .wait()
            .inspect_err(|err| tracing::debug!(%err, "listing USB devices failed"))
            .map(|devices| {
                devices
                    .map(|device| (device.id(), Device::from_info(&device)))
                    .collect()
            })
            .unwrap_or_default();
        Self { watch, devices }
    }

    /// Takes in the devices attached and detached since the last call.
    pub fn poll(&mut self) {
        let Some(watch) = &mut self.watch else {
            return;
        };
        while let Some(Some(event)) = watch.next().now_or_never() {
            match event {
                HotplugEvent::Connected(info) => {
                    self.devices.insert(info.id(), Device::from_info(&info));
                }
                HotplugEvent::Disconnected(id) => {
                    self.devices.remove(&id);
                }
            }
        }
    }

    /// Whether a JetKVM with this `configured` identity or the default one is attached here.
    pub fn has_jetkvm(&self, configured: Option<UsbIdentity>) -> bool {
        self.devices
            .values()
            .any(|device| device.is_jetkvm(configured))
    }
}

/// Returns whether a JetKVM with this `configured` identity or the default one is attached here now.
///
/// If USB devices cannot be listed, this returns `false`.
pub fn has_jetkvm(configured: Option<UsbIdentity>) -> bool {
    nusb::list_devices()
        .wait()
        .inspect_err(|err| tracing::debug!(%err, "listing USB devices failed"))
        .is_ok_and(|mut devices| {
            devices.any(|device| Device::from_info(&device).is_jetkvm(configured))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn device(vendor: u16, product: u16, manufacturer: Option<&str>) -> Device {
        Device {
            vendor,
            product,
            manufacturer: manufacturer.map(Into::into),
        }
    }

    /// A device with the configured identity, the default one, or the default manufacturer
    /// counts as a JetKVM; other devices do not.
    #[test]
    fn recognizes_jetkvm_usb_devices() {
        let custom = Some(UsbIdentity {
            vendor_id: 0x046d,
            product_id: 0xc31c,
        });
        for jetkvm in [
            device(0x046d, 0xc31c, None),
            device(DEFAULT_VENDOR, DEFAULT_PRODUCT, None),
            device(0x1234, 0x5678, Some(DEFAULT_MANUFACTURER)),
        ] {
            assert_that!(jetkvm.is_jetkvm(custom), eq(true), "{jetkvm:?}");
        }
        assert_that!(device(0x046d, 0xc31c, None).is_jetkvm(None), eq(false));
        assert_that!(
            device(0x0499, 0x1509, Some("Yamaha")).is_jetkvm(custom),
            eq(false)
        );
    }
}
