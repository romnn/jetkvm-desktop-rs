//! The USB devices attached to this machine, kept current as devices come and go.

use std::collections::HashMap;

use futures_util::{FutureExt as _, StreamExt as _};
use nusb::hotplug::{HotplugEvent, HotplugWatch};
use nusb::{DeviceId, DeviceInfo, MaybeFuture as _};

use super::safety::{Descriptor, UsbIds};
use super::system;

/// An attached USB device, with where the platform's audio outputs place it.
#[derive(Debug, Clone)]
pub struct Attached {
    pub descriptor: Descriptor,
    /// Where it is attached, `None` when the platform could not tell.
    pub place: Option<system::UsbPlace>,
}

/// The attached USB devices, or why they are not known.
pub struct Usb {
    watch: Option<HotplugWatch>,
    devices: Result<HashMap<DeviceId, Attached>, String>,
}

impl Usb {
    /// Lists the attached devices, watching for changes first so none is missed between
    /// the two.
    pub fn open() -> Self {
        let watch = nusb::watch_devices();
        let listed = nusb::list_devices().wait();
        let devices = match (&watch, listed) {
            (Ok(_), Ok(devices)) => Ok(devices
                .map(|device| (device.id(), attached(&device)))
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
        let mut new = Vec::new();
        let (Some(watch), Ok(devices)) = (&mut self.watch, &mut self.devices) else {
            return new;
        };
        while let Some(Some(event)) = watch.next().now_or_never() {
            match event {
                HotplugEvent::Connected(info) => {
                    let device = attached(&info);
                    new.push(device.descriptor.clone());
                    devices.insert(info.id(), device);
                }
                HotplugEvent::Disconnected(id) => {
                    devices.remove(&id);
                }
            }
        }
        new
    }

    /// The attached devices, or why they could not be listed.
    pub fn devices(&self) -> Result<Vec<&Attached>, &str> {
        match &self.devices {
            Ok(devices) => Ok(devices.values().collect()),
            Err(reason) => Err(reason),
        }
    }
}

fn attached(device: &DeviceInfo) -> Attached {
    Attached {
        descriptor: Descriptor {
            ids: UsbIds {
                vendor: device.vendor_id(),
                product: device.product_id(),
            },
            manufacturer: device.manufacturer_string().map(Into::into),
        },
        place: system::usb_place(device),
    }
}
