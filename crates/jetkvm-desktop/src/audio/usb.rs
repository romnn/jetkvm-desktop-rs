//! The USB devices attached to this machine, kept current as devices come and go.

use std::collections::HashMap;

use futures_util::{FutureExt as _, StreamExt as _};
use nusb::hotplug::{HotplugEvent, HotplugWatch};
use nusb::{DeviceId, DeviceInfo, MaybeFuture as _};

use super::safety::{Descriptor, UsbIds};

/// The attached USB devices, or why they are not known.
pub struct Usb {
    watch: Option<HotplugWatch>,
    devices: Result<HashMap<DeviceId, Descriptor>, String>,
}

impl Usb {
    /// Lists the attached devices, watching for changes first so none is missed between
    /// the two.
    pub fn open() -> Self {
        let watch = nusb::watch_devices();
        let listed = nusb::list_devices().wait();
        let devices = match (&watch, listed) {
            (Ok(_), Ok(devices)) => Ok(devices
                .map(|device| (device.id(), descriptor(&device)))
                .collect()),
            (Err(err), _) => Err(format!("watching USB devices failed: {err}")),
            (_, Err(err)) => Err(format!("listing USB devices failed: {err}")),
        };
        Self {
            watch: watch.ok(),
            devices,
        }
    }

    /// Takes in the devices attached and detached since the last call, and returns the ones
    /// attached.
    pub fn poll(&mut self) -> Vec<Descriptor> {
        let mut attached = Vec::new();
        let (Some(watch), Ok(devices)) = (&mut self.watch, &mut self.devices) else {
            return attached;
        };
        while let Some(Some(event)) = watch.next().now_or_never() {
            match event {
                HotplugEvent::Connected(info) => {
                    let device = descriptor(&info);
                    attached.push(device.clone());
                    devices.insert(info.id(), device);
                }
                HotplugEvent::Disconnected(id) => {
                    devices.remove(&id);
                }
            }
        }
        attached
    }

    /// The attached devices, or why they could not be listed.
    pub fn devices(&self) -> Result<impl Iterator<Item = &Descriptor>, &str> {
        match &self.devices {
            Ok(devices) => Ok(devices.values()),
            Err(reason) => Err(reason),
        }
    }
}

fn descriptor(device: &DeviceInfo) -> Descriptor {
    Descriptor {
        ids: UsbIds {
            vendor: device.vendor_id(),
            product: device.product_id(),
        },
        manufacturer: device.manufacturer_string().map(Into::into),
    }
}
