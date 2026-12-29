//! Identifies Windows audio hardware from Plug and Play device instances.

use super::safety::{Descriptor, Hardware, UsbIds, usb_id};

/// A device instance ID has an enumerator, a device ID and an instance-specific suffix.
fn parts(instance: &str) -> Option<(&str, &str)> {
    let (bus, rest) = instance.split_once('\\')?;
    let (device, suffix) = rest.split_once('\\')?;
    (!suffix.is_empty()).then_some((bus, device))
}

/// Intel's USB link names the controller, so only the endpoint's own USB device can identify it.
pub(super) fn classify(parent: &str, usb_device: impl FnOnce() -> Option<UsbIds>) -> Hardware {
    let upper = parent.to_ascii_uppercase();
    let Some((bus, device)) = parts(&upper) else {
        return Hardware::Unidentified("its device has an incomplete instance ID".into());
    };
    let mut fields = device.split('&');
    let first = fields.next().unwrap_or_default();
    let second = fields.next();
    let third = fields.next();
    let ids = match bus {
        "HDAUDIO" | "INTELAUDIO" if first.starts_with("FUNC_") => return Hardware::LocalNotUsb,
        // SoundWire connects the laptop's codecs to Intel Smart Sound.
        "INTELAUDIO"
            if first.starts_with("CTLR_DEV_")
                && second == Some("LINKTYPE_05")
                && third == Some("DEVTYPE_05") =>
        {
            return Hardware::LocalNotUsb;
        }
        // The Aqstic adapter on Snapdragon X.
        "AUCD" if first == "VEN_QCOM" && second == Some("DEV_0C29") => {
            return Hardware::LocalNotUsb;
        }
        // Intel Smart Sound built-in digital microphone arrays.
        "INTELAUDIO"
            if first.starts_with("CTLR_DEV_")
                && second == Some("LINKTYPE_02")
                && third == Some("DEVTYPE_00") =>
        {
            return Hardware::BuiltInMicrophone;
        }
        // Physical Bluetooth speakers and headsets, including Intel Smart Sound Bluetooth offload.
        "BTHENUM" | "BTHHFENUM" | "BTHLEDEVICE" => return Hardware::Bluetooth,
        "INTELAUDIO"
            if first.starts_with("CTLR_DEV_")
                && second == Some("LINKTYPE_03")
                && third
                    .and_then(|field| field.strip_prefix("DEVTYPE_"))
                    .is_some_and(|kind| !kind.is_empty()) =>
        {
            return Hardware::Bluetooth;
        }
        "INTELAUDIO" if second == Some("LINKTYPE_06") => usb_device(),
        "USB" => usb_ids(device),
        _ => {
            return Hardware::Other(format!(
                "it belongs to an unrecognized audio device ({parent})"
            ));
        }
    };
    match ids {
        Some(ids) => Hardware::LocalUsb(Descriptor {
            ids,
            manufacturer: None,
        }),
        None => Hardware::Unidentified(format!(
            "Windows could not identify the USB device behind {parent}"
        )),
    }
}

/// All functions in the endpoint's container must agree on the USB identity.
pub(super) fn usb_in_container(
    owner: u128,
    devices: impl Iterator<Item = Option<(u128, String)>>,
) -> Option<UsbIds> {
    // Zero is invalid and the system container groups unrelated built-in devices.
    if owner == 0 || owner == u128::from(u64::MAX) {
        return None;
    }
    let mut found = None;
    for device in devices {
        let (container, instance) = device?;
        if container == owner {
            let upper = instance.to_ascii_uppercase();
            let ("USB", device) = parts(&upper)? else {
                return None;
            };
            let ids = usb_ids(device)?;
            if found.is_some_and(|previous| previous != ids) {
                return None;
            }
            found = Some(ids);
        }
    }
    found
}

/// USB device IDs begin with the vendor and product, even on a composite device's interfaces.
fn usb_ids(device: &str) -> Option<UsbIds> {
    let mut parts = device.split('&');
    let id = |part: Option<&str>, prefix: &str| usb_id(part?.strip_prefix(prefix)?);
    Some(UsbIds {
        vendor: id(parts.next(), "VID_")?,
        product: id(parts.next(), "PID_")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[test]
    fn audio_controller_and_usb_endpoints_are_this_computers_hardware() {
        let classify = |parent| classify(parent, || None);
        for codec in [
            r"HDAUDIO\FUNC_01&VEN_10EC&DEV_0256&SUBSYS_1028097D&REV_1000\4&1f4d&0&0001",
            r"INTELAUDIO\FUNC_01&VEN_10EC&DEV_0257&SUBSYS_17AA22F1&REV_1000\5&2b5a&0&0001",
            r"intelaudio\ctlr_dev_51c8&linktype_05&devtype_05&ven_8086&dev_ae35\1",
            r"AUCD\VEN_QCOM&DEV_0C29&SUBSYS_00000000\1",
        ] {
            assert_that!(classify(codec), eq(&Hardware::LocalNotUsb));
        }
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

        // Physical Bluetooth speakers and headsets
        for parent in [
            r"BTHENUM\{0000110b-0000-1000-8000-00805f9b34fb}_VID&0001005d_PID&223b\8&1a2b&0&1234",
            r"BTHHFENUM\{0000111e-0000-1000-8000-00805f9b34fb}\1",
            r"BTHLEDEVICE\{0000184e-0000-1000-8000-00805f9b34fb}\1",
            r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_03&DEVTYPE_00&VEN_8086&DEV_AE30\1",
            r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_03&DEVTYPE_02&VEN_8086&DEV_AE30\1",
        ] {
            assert_that!(classify(parent), eq(&Hardware::Bluetooth), "{parent}");
        }

        // Built-in Intel Smart Sound digital microphone arrays
        assert_that!(
            classify(
                r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_02&DEVTYPE_00&VEN_8086&DEV_AE20\5&2b5a&0&0000"
            ),
            eq(&Hardware::BuiltInMicrophone)
        );

        // Virtual or unrecognized devices
        for parent in [
            r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_02&DEVTYPE_01&VEN_8086&DEV_AE20\1",
            r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_03&DEVTYPE_\1",
            r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_050&DEVTYPE_05\1",
            r"AUCD\VEN_QCOM&DEV_0C290\1",
            r"ACPI\QCOM0C29\1",
            r"ROOT\MEDIA\0000",
        ] {
            assert_that!(
                classify(parent),
                matches_pattern!(Hardware::Other(anything()))
            );
        }

        for parent in [
            r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_06&DEVTYPE_06&VEN_8086&DEV_AE50\5&2b5a&0&0600",
            r"USB\ROOT_HUB30\4&1b8d&0&0",
            r"USB\VID_1D6B&PID_+104\1",
            r"USB\VID_1D6B&PID_0104",
        ] {
            assert_that!(
                classify(parent),
                matches_pattern!(Hardware::Unidentified(anything()))
            );
        }
    }

    #[test]
    fn smart_sound_needs_the_headsets_own_usb_identity() {
        let controller = r"INTELAUDIO\CTLR_DEV_51C8&LINKTYPE_06&DEVTYPE_06&VEN_8086&DEV_AE50\0600";
        let headset = r"USB\VID_2717&PID_5086\1";
        let interface = r"USB\VID_2717&PID_5086&MI_00\2";
        let jetkvm = r"USB\VID_1D6B&PID_0104\3";
        let device = |owner, id: &str| Some((owner, id.to_owned()));
        let attached = [device(1, jetkvm), device(2, headset), device(2, interface)];
        let hardware = |owner| {
            classify(controller, || {
                usb_in_container(owner, attached.clone().into_iter())
            })
        };
        assert_that!(hardware(2), eq(&classify(headset, || None)));
        assert_that!(hardware(1), eq(&classify(jetkvm, || None)));
        assert_that!(hardware(3), matches_pattern!(Hardware::Unidentified(_)));

        // No other device can vouch for a missing or ambiguous identity.
        for other in [None, device(2, jetkvm), device(2, r"USB\UNKNOWN\4")] {
            assert_that!(
                usb_in_container(2, [device(2, headset), other].into_iter()),
                none()
            );
        }
        for shared in [0, u128::from(u64::MAX)] {
            assert_that!(
                usb_in_container(shared, [device(shared, headset)].into_iter()),
                none()
            );
        }
    }
}
