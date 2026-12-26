//! Keeps audio from looping back through a JetKVM, by two rules either of which stops it.
//!
//! The device takes its audio only from its USB sound card, so the one loop is the client
//! playing into a JetKVM's USB sound card, which sends the audio back to the client, louder
//! each time.
//! Finding the JetKVM among the attached devices cannot rule that out on its own: a device
//! whose probe failed is missing from the list, hotplug events come late, and a virtual or
//! remote output can reach the sound card with nothing attached here.
//! So:
//!
//! - [`select`] plays only on an output the platform positively identified as this
//!   computer's own sound hardware, judged by the device the output belongs to rather than
//!   by a list of the attached devices.
//!   PCI and High Definition Audio hardware can never be a JetKVM's sound card.
//!   A USB device plays unless its own identity may be the connected JetKVM's.
//!   Anything else gets no audio, without an override; Bluetooth, virtual, remote and Intel
//!   Smart Sound outputs among it.
//! - [`Identities::check`], a best-effort backstop, gives no audio for the session while the
//!   connected JetKVM may be attached to this computer, or while that cannot be told.
//!
//! Both hold for a JetKVM only.
//! A computer the client is connected to directly captures what it plays itself, and hears
//! nothing of what plays here.
//!
//! A stream opens only on a [`SafeEndpoint`], which only [`select`] makes.

use jetkvm_desktop_client::audio::UsbIdentity;

use super::Identity;

/// The USB IDs every JetKVM presents by default: the Linux Foundation's multifunction
/// composite gadget, which other Linux gadgets may share.
const DEFAULT_IDS: UsbIds = UsbIds {
    vendor: 0x1d6b,
    product: 0x0104,
};

/// The manufacturer string every JetKVM presents by default.
const DEFAULT_MANUFACTURER: &str = "JetKVM";

/// Why there is no audio while the connected JetKVM may be attached here.
pub const ATTACHED: &str = "a JetKVM may be attached to this computer by USB";

/// A USB vendor and product ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsbIds {
    pub vendor: u16,
    pub product: u16,
}

/// Parses a USB vendor or product ID written as four hex digits, as every platform writes
/// them, without the sign that [`u16::from_str_radix`] alone would take.
pub fn usb_id(digits: &str) -> Option<u16> {
    let hex = digits.len() == 4 && digits.bytes().all(|digit| digit.is_ascii_hexdigit());
    hex.then(|| u16::from_str_radix(digits, 16).ok()).flatten()
}

/// What a USB device attached to this machine says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor {
    pub ids: UsbIds,
    /// The manufacturer string, missing when the system does not keep it, as Windows does
    /// not.
    pub manufacturer: Option<String>,
}

/// The identities the connected JetKVM may present over USB: the one its settings
/// configure, and the default one, which a failed reconfiguration leaves live.
#[derive(Debug, Clone, Copy)]
pub struct Identities {
    /// `None` when there is no JetKVM.
    configured: Option<UsbIds>,
}

impl Identities {
    /// Decides whether the session may have audio, from the connected device's configured
    /// identity and the `devices` attached here, or why they could not be listed; returns the
    /// identities to watch for, or why not.
    pub fn check<'a>(
        identity: Identity,
        devices: Result<impl IntoIterator<Item = &'a Descriptor>, &str>,
    ) -> Result<Self, String> {
        let UsbIdentity {
            vendor_id,
            product_id,
        } = match identity {
            Identity::Usb(identity) => identity,
            Identity::NoJetkvm => return Ok(Self { configured: None }),
            Identity::Unknown => return Err("the device's USB identity could not be read".into()),
        };
        let identities = Self {
            configured: Some(UsbIds {
                vendor: vendor_id,
                product: product_id,
            }),
        };
        let mut devices = devices
            .map_err(|reason| format!("this computer's USB devices could not be listed: {reason}"))?
            .into_iter();
        if devices.any(|device| identities.matches(device)) {
            return Err(ATTACHED.into());
        }
        Ok(identities)
    }

    /// Whether `device` may be the connected JetKVM.
    pub fn matches(self, device: &Descriptor) -> bool {
        self.configured.is_some_and(|configured| {
            device.ids == configured
                || device.ids == DEFAULT_IDS
                || device.manufacturer.as_deref() == Some(DEFAULT_MANUFACTURER)
        })
    }
}

/// What the platform found the output to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hardware {
    /// This computer's own PCI or High Definition Audio hardware, which is never on USB:
    /// built in, a PCI card, or HDMI and DisplayPort from the GPU.
    LocalNotUsb,
    /// A sound device attached to this computer by USB, as the USB device the output belongs
    /// to describes itself.
    LocalUsb(Descriptor),
    /// Anything else, or anything not identified, for this reason.
    Other(String),
}

/// An audio output, with what playing on it needs.
#[derive(Debug)]
pub struct Endpoint<K> {
    /// What the platform opens the output by, pinned to it.
    pub key: K,
    /// Its name, for the settings.
    pub name: String,
    /// The frames per second it plays.
    pub rate: u32,
    pub hardware: Hardware,
}

/// An output [`select`] found safe to play on.
#[derive(Debug)]
pub struct SafeEndpoint<K>(Endpoint<K>);

impl<K> SafeEndpoint<K> {
    pub fn endpoint(&self) -> &Endpoint<K> {
        &self.0
    }
}

/// Decides whether to play on the system's default output, which must not be a device with
/// one of the connected JetKVM's `identities`; returns why not otherwise.
pub fn select<K>(
    default: Option<Endpoint<K>>,
    identities: Identities,
) -> Result<SafeEndpoint<K>, String> {
    let Some(endpoint) = default else {
        return Err("there is no default output".into());
    };
    match &endpoint.hardware {
        _ if identities.configured.is_none() => Ok(SafeEndpoint(endpoint)),
        Hardware::LocalUsb(device) if identities.matches(device) => {
            Err("the default output may be a JetKVM's sound card".into())
        }
        Hardware::LocalNotUsb | Hardware::LocalUsb(_) => Ok(SafeEndpoint(endpoint)),
        Hardware::Other(reason) => Err(format!(
            "cannot tell whether the default output is a JetKVM's sound card: {reason}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn device(vendor: u16, product: u16, manufacturer: Option<&str>) -> Descriptor {
        Descriptor {
            ids: UsbIds { vendor, product },
            manufacturer: manufacturer.map(Into::into),
        }
    }

    /// A custom identity, as a device configured to look like a keyboard presents.
    const CUSTOM: UsbIdentity = UsbIdentity {
        vendor_id: 0x046d,
        product_id: 0xc31c,
    };

    /// Local hardware off USB plays, and so does a USB device that is no JetKVM; one that
    /// may be the connected JetKVM, anything unidentified, or no output stays silent.
    #[test]
    fn local_hardware_plays_unless_it_may_be_the_jetkvm() -> color_eyre::eyre::Result<()> {
        let identities = Identities::check(Identity::Usb(CUSTOM), Ok(&[] as &[Descriptor]))
            .map_err(|reason| color_eyre::eyre::eyre!(reason))?;
        let output = |hardware| Endpoint {
            key: 7,
            name: "Speakers".into(),
            rate: 48_000,
            hardware,
        };
        let key =
            |selected: Result<SafeEndpoint<u32>, String>| selected.map(|safe| safe.endpoint().key);

        // This computer's own hardware, and a USB speaker
        let built_in = select(Some(output(Hardware::LocalNotUsb)), identities);
        assert_that!(key(built_in), ok(eq(&7)));
        let speaker = Hardware::LocalUsb(device(0x2717, 0x5086, Some("MV-SILICON")));
        assert_that!(key(select(Some(output(speaker)), identities)), ok(eq(&7)));

        // A USB device with any identity of the connected JetKVM
        for jetkvm in [
            device(0x046d, 0xc31c, None),
            device(0x1d6b, 0x0104, None),
            device(0x1234, 0x5678, Some("JetKVM")),
        ] {
            let selected = select(Some(output(Hardware::LocalUsb(jetkvm.clone()))), identities);
            assert_that!(
                key(selected),
                err(contains_substring("JetKVM's sound card")),
                "{jetkvm:?}"
            );
        }

        // Anything unidentified, or no output
        let other = select(
            Some(output(Hardware::Other("it is no sound card".into()))),
            identities,
        );
        assert_that!(key(other), err(contains_substring("it is no sound card")));
        assert_that!(
            key(select(None, identities)),
            err(eq("there is no default output"))
        );
        Ok(())
    }

    /// The session has audio only with the device's identity known, the USB devices listed,
    /// and none of them possibly the connected JetKVM.
    #[test]
    fn audio_needs_the_jetkvm_known_to_be_absent() {
        let others = [
            device(0x0499, 0x1509, Some("Yamaha")),
            device(0x046d, 0xc52b, None),
        ];
        assert_that!(
            Identities::check(Identity::Usb(CUSTOM), Ok(&others)),
            ok(anything())
        );

        // The identity could not be read, or the devices could not be listed
        assert_that!(
            Identities::check(Identity::Unknown, Ok(&others)),
            err(contains_substring("identity"))
        );
        assert_that!(
            Identities::check(
                Identity::Usb(CUSTOM),
                Err::<&[Descriptor], _>("permission denied")
            ),
            err(contains_substring("permission denied"))
        );
    }

    /// A device with the configured identity, the default one, or the default manufacturer
    /// may be the connected JetKVM, with or without its strings.
    #[test]
    fn any_identity_of_the_jetkvm_stops_audio() {
        for attached in [
            // The configured identity, strings missing
            device(0x046d, 0xc31c, None),
            // The default gadget, left live by a failed reconfiguration
            device(0x1d6b, 0x0104, None),
            // The default manufacturer with other IDs
            device(0x1234, 0x5678, Some("JetKVM")),
        ] {
            let devices = [device(0x0499, 0x1509, None), attached.clone()];
            assert_that!(
                Identities::check(Identity::Usb(CUSTOM), Ok(&devices)),
                err(eq(ATTACHED)),
                "{attached:?}"
            );
        }
    }

    /// Without a JetKVM there is no loop to keep out of: every output plays, the sound card of a
    /// JetKVM attached here for something else among them.
    #[test]
    fn without_a_jetkvm_every_output_plays() -> color_eyre::eyre::Result<()> {
        let jetkvm = device(0x1d6b, 0x0104, Some("JetKVM"));
        let attached = [jetkvm.clone()];
        let identities = Identities::check(Identity::NoJetkvm, Ok(&attached))
            .map_err(|reason| color_eyre::eyre::eyre!(reason))?;
        assert_that!(identities.matches(&jetkvm), eq(false));
        for hardware in [
            Hardware::LocalUsb(jetkvm),
            Hardware::Other("it is a Bluetooth headset".into()),
        ] {
            let output = Endpoint {
                key: 7,
                name: "Headset".into(),
                rate: 48_000,
                hardware,
            };
            assert_that!(select(Some(output), identities), ok(anything()));
        }
        Ok(())
    }

    /// A JetKVM attached later is recognized, other devices are not.
    #[test]
    fn a_jetkvm_attached_later_is_recognized() -> color_eyre::eyre::Result<()> {
        let identities = Identities::check(Identity::Usb(CUSTOM), Ok(&[] as &[Descriptor]))
            .map_err(|reason| color_eyre::eyre::eyre!(reason))?;
        assert_that!(identities.matches(&device(0x0499, 0x1509, None)), eq(false));
        assert_that!(identities.matches(&device(0x046d, 0xc31c, None)), eq(true));
        Ok(())
    }
}
