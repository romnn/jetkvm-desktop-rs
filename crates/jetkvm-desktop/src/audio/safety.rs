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
//!   computer's own PCI or High Definition Audio hardware, which can never be a JetKVM's
//!   sound card; this rule carries the guarantee.
//!   Anything else gets no audio, without an override; USB, Bluetooth and Intel Smart Sound
//!   outputs among it.
//! - [`Identities::check`], a best-effort backstop, gives no audio for the session while the
//!   connected JetKVM may be attached to this computer, or while that cannot be told.
//!
//! A stream opens only on a [`SafeEndpoint`], which only [`select`] makes.

use jetkvm_client::audio::UsbIdentity;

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
    configured: UsbIds,
}

impl Identities {
    /// Decides whether the session may have audio, from the connected device's configured
    /// identity, `None` when it could not be read, and the `devices` attached here, or why
    /// they could not be listed; returns the identities to watch for, or why not.
    pub fn check<'a>(
        identity: Option<UsbIdentity>,
        devices: Result<impl IntoIterator<Item = &'a Descriptor>, &str>,
    ) -> Result<Self, String> {
        let Some(UsbIdentity {
            vendor_id,
            product_id,
        }) = identity
        else {
            return Err("the device's USB identity could not be read".into());
        };
        let identities = Self {
            configured: UsbIds {
                vendor: vendor_id,
                product: product_id,
            },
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
        device.ids == self.configured
            || device.ids == DEFAULT_IDS
            || device.manufacturer.as_deref() == Some(DEFAULT_MANUFACTURER)
    }
}

/// What the platform found the output to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hardware {
    /// This computer's own PCI or High Definition Audio hardware, which is never on USB:
    /// built in, a PCI card, or HDMI and DisplayPort from the GPU.
    LocalNotUsb,
    /// Anything else, or anything not identified, for this reason.
    Other(String),
}

/// An audio output, with what playing on it needs.
#[derive(Debug)]
pub struct Endpoint<K> {
    /// What the platform opens the output by, pinned to it.
    pub key: K,
    /// Its name, for the status panel.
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

/// Decides whether to play on the system's default output; returns why not otherwise.
pub fn select<K>(default: Option<Endpoint<K>>) -> Result<SafeEndpoint<K>, String> {
    let Some(endpoint) = default else {
        return Err("there is no default output".into());
    };
    match &endpoint.hardware {
        Hardware::LocalNotUsb => Ok(SafeEndpoint(endpoint)),
        Hardware::Other(reason) => Err(format!(
            "the default output is not sound hardware of this computer off USB: {reason}"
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

    /// Only local hardware off USB plays; everything else, or no output, stays silent.
    #[test]
    fn only_local_hardware_off_usb_plays() {
        let output = |hardware| Endpoint {
            key: 7,
            name: "Speakers".into(),
            rate: 48_000,
            hardware,
        };
        let built_in = select(Some(output(Hardware::LocalNotUsb)));
        assert_that!(built_in.map(|safe| safe.endpoint().key), ok(eq(&7)));
        let usb = select(Some(output(Hardware::Other("it is on USB".into()))));
        assert_that!(usb, err(contains_substring("it is on USB")));
        let none = select::<u32>(None);
        assert_that!(none, err(eq("there is no default output")));
    }

    /// The session has audio only with the device's identity known, the USB devices listed,
    /// and none of them possibly the connected JetKVM.
    #[test]
    fn audio_needs_the_jetkvm_known_to_be_absent() {
        let others = [
            device(0x0499, 0x1509, Some("Yamaha")),
            device(0x046d, 0xc52b, None),
        ];
        assert_that!(Identities::check(Some(CUSTOM), Ok(&others)), ok(anything()));

        // The identity could not be read, or the devices could not be listed
        assert_that!(
            Identities::check(None, Ok(&others)),
            err(contains_substring("identity"))
        );
        assert_that!(
            Identities::check(Some(CUSTOM), Err::<&[Descriptor], _>("permission denied")),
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
                Identities::check(Some(CUSTOM), Ok(&devices)),
                err(eq(ATTACHED)),
                "{attached:?}"
            );
        }
    }

    /// A JetKVM attached later is recognized, other devices are not.
    #[test]
    fn a_jetkvm_attached_later_is_recognized() -> color_eyre::eyre::Result<()> {
        let identities = Identities::check(Some(CUSTOM), Ok(&[] as &[Descriptor]))
            .map_err(|reason| color_eyre::eyre::eyre!(reason))?;
        assert_that!(identities.matches(&device(0x0499, 0x1509, None)), eq(false));
        assert_that!(identities.matches(&device(0x046d, 0xc31c, None)), eq(true));
        Ok(())
    }
}
