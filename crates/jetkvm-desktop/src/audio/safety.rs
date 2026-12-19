//! Keeps audio from looping back through a JetKVM, in one place.
//!
//! The client often runs on the very machine the JetKVM is plugged into, which shows up as
//! a USB sound card whose input the device sends back to the client.
//! Playing into that card would feed the client's audio back into itself, louder each time.
//! So the output is chosen here, by the physical device it plays on, never by its name:
//!
//! - The default output plays only when it is traced to hardware that is not a JetKVM: a
//!   USB device with another identity, or a bus no JetKVM attaches to.
//!   Anything else, a virtual, network or aggregate device, or one that cannot be traced,
//!   keeps the audio silent, and there is no override.
//! - Playback starts muted while any JetKVM is attached to this machine by USB, or while
//!   that cannot be told, and a JetKVM attached later mutes it again.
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

/// The identities a JetKVM may present: the default one, and the one the connected
/// device's USB settings configure, once read.
#[derive(Debug, Clone, Default)]
pub struct Identities {
    configured: Option<UsbIds>,
}

impl Identities {
    /// Adds the identity the connected device's settings configure.
    pub fn with_configured(identity: &UsbIdentity) -> Self {
        Self {
            configured: Some(UsbIds {
                vendor: identity.vendor_id,
                product: identity.product_id,
            }),
        }
    }

    /// Whether `device` may be a JetKVM: the IDs decide, since strings may be missing,
    /// and the default manufacturer marks one with other IDs too.
    pub fn matches(&self, device: &Descriptor) -> bool {
        device.ids == DEFAULT_IDS
            || self.configured == Some(device.ids)
            || device.manufacturer.as_deref() == Some(DEFAULT_MANUFACTURER)
    }
}

/// The physical device an output plays on, as the platform traces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hardware {
    /// One of these USB devices attached to this machine: one, unless the platform groups
    /// several devices as one physical device.
    Usb(Vec<Descriptor>),
    /// Hardware on a bus no JetKVM attaches to: built in, PCI, HDMI, DisplayPort or
    /// Bluetooth.
    OtherBus,
    /// Where the audio ends up is not known, for this reason.
    Unresolved(String),
}

/// An audio output, with what playing on it needs.
#[derive(Debug)]
pub struct Endpoint<K> {
    /// What the platform opens the output by.
    pub key: K,
    /// Its name, shown to the user and never used to decide anything.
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
pub fn select<K>(
    default: Option<Endpoint<K>>,
    identities: &Identities,
) -> Result<SafeEndpoint<K>, String> {
    let Some(endpoint) = default else {
        return Err("there is no default output".into());
    };
    match &endpoint.hardware {
        Hardware::Usb(devices) if devices.iter().any(|device| identities.matches(device)) => {
            Err(format!(
                "the default output, {}, is a JetKVM's own sound card",
                endpoint.name
            ))
        }
        Hardware::Usb(devices) if devices.is_empty() => Err(format!(
            "the default output, {}, is not traced to a USB device",
            endpoint.name
        )),
        Hardware::Usb(_) | Hardware::OtherBus => Ok(SafeEndpoint(endpoint)),
        Hardware::Unresolved(reason) => Err(format!(
            "the default output, {}, cannot be traced to its hardware: {reason}",
            endpoint.name
        )),
    }
}

/// Why playback is muted while a JetKVM is attached.
pub const ATTACHED: &str = "a JetKVM is attached to this computer by USB";

/// Whether playback is muted, and why when this machine's USB devices decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mute {
    pub muted: bool,
    /// Why playback was muted for safety, until the user unmutes it.
    pub reason: Option<String>,
}

impl Mute {
    /// Starts muted while a JetKVM is attached to this machine, or while whether one is
    /// cannot be told.
    ///
    /// `devices` is the attached USB devices, or why they could not be listed, and
    /// `identities` the identities to look for, `None` when the connected device's could
    /// not be read.
    pub fn start(devices: Result<&[Descriptor], &str>, identities: Option<&Identities>) -> Self {
        let reason = match devices {
            Err(reason) => Some(format!(
                "whether a JetKVM is attached cannot be told: {reason}"
            )),
            Ok(devices)
                if devices
                    .iter()
                    .any(|device| identities.cloned().unwrap_or_default().matches(device)) =>
            {
                Some(ATTACHED.into())
            }
            Ok(_) => identities.is_none().then(|| {
                "whether a JetKVM with its own USB identity is attached cannot be told, as the \
                 device's USB settings could not be read"
                    .into()
            }),
        };
        Self {
            muted: reason.is_some(),
            reason,
        }
    }

    /// Mutes playback when `device`, just attached, may be a JetKVM.
    pub fn on_attached(&mut self, device: &Descriptor, identities: &Identities) {
        if identities.matches(device) {
            self.muted = true;
            self.reason = Some(ATTACHED.into());
        }
    }

    /// Mutes or unmutes playback as the user asks, which settles any earlier reason.
    pub fn set_by_user(&mut self, muted: bool) {
        self.muted = muted;
        self.reason = None;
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

    fn output(hardware: Hardware) -> Endpoint<u32> {
        Endpoint {
            key: 7,
            name: "Speakers".into(),
            rate: 48_000,
            hardware,
        }
    }

    fn configured(vendor_id: u16, product_id: u16) -> Identities {
        Identities::with_configured(&UsbIdentity {
            vendor_id,
            product_id,
        })
    }

    /// Outputs on another USB device or on a bus no JetKVM attaches to play.
    #[test]
    fn outputs_traced_to_other_hardware_play() {
        let identities = Identities::default();
        let usb = select(
            Some(output(Hardware::Usb(vec![device(
                0x0499,
                0x1509,
                Some("Yamaha"),
            )]))),
            &identities,
        );
        assert_that!(usb.map(|safe| safe.endpoint().key), ok(eq(&7)));
        let built_in = select(Some(output(Hardware::OtherBus)), &identities);
        assert_that!(built_in, ok(anything()));
    }

    /// A JetKVM's sound card never plays, whether it presents the default identity, the
    /// default identity without its strings, or the connected device's own.
    #[test]
    fn a_jetkvm_never_plays() {
        let identities = configured(0x046d, 0xc31c);
        for jetkvm in [
            // The default gadget
            device(0x1d6b, 0x0104, Some("JetKVM")),
            // The default gadget on a system that keeps no strings
            device(0x1d6b, 0x0104, None),
            // Custom IDs with the default manufacturer
            device(0x1234, 0x5678, Some("JetKVM")),
            // The connected device's custom identity, strings missing
            device(0x046d, 0xc31c, None),
        ] {
            let selected = select(
                Some(output(Hardware::Usb(vec![jetkvm.clone()]))),
                &identities,
            );
            assert_that!(
                selected,
                err(contains_substring("JetKVM's own sound card")),
                "{jetkvm:?}"
            );
        }
    }

    /// An output whose physical device groups a JetKVM with other USB devices never plays.
    #[test]
    fn a_device_grouped_with_a_jetkvm_never_plays() {
        let grouped = vec![device(0x046d, 0x0825, None), device(0x1d6b, 0x0104, None)];
        let selected = select(Some(output(Hardware::Usb(grouped))), &Identities::default());
        assert_that!(selected, err(anything()));
    }

    /// Of two identical gadgets, neither plays, as nothing tells them apart.
    #[test]
    fn identical_gadgets_are_both_excluded() {
        let identities = Identities::default();
        let attached = [device(0x1d6b, 0x0104, None), device(0x1d6b, 0x0104, None)];
        for gadget in &attached {
            let selected = select(
                Some(output(Hardware::Usb(vec![gadget.clone()]))),
                &identities,
            );
            assert_that!(selected, err(anything()));
        }
        let mute = Mute::start(Ok(&attached), Some(&identities));
        assert_that!(mute.reason, some(eq(ATTACHED)));
    }

    /// An output whose hardware is unknown, such as a virtual sink, never plays, nor does a
    /// system without a default output.
    #[test]
    fn unresolved_and_missing_outputs_stay_silent() {
        let identities = Identities::default();
        let no_device = select(Some(output(Hardware::Usb(Vec::new()))), &identities);
        assert_that!(no_device, err(contains_substring("not traced")));
        let virtual_sink = select(
            Some(output(Hardware::Unresolved("a virtual output".into()))),
            &identities,
        );
        assert_that!(virtual_sink, err(contains_substring("cannot be traced")));
        let none = select::<u32>(None, &identities);
        assert_that!(none, err(eq("there is no default output")));
    }

    /// Playback starts muted while a JetKVM is attached, or while whether one is cannot be
    /// told, and unmuted otherwise.
    #[test]
    fn playback_starts_muted_near_a_jetkvm_or_in_doubt() {
        let identities = configured(0x046d, 0xc31c);
        let others = [
            device(0x0499, 0x1509, Some("Yamaha")),
            device(0x046d, 0xc52b, None),
        ];
        let clean = Mute::start(Ok(&others), Some(&identities));
        assert_that!(
            clean,
            eq(&Mute {
                muted: false,
                reason: None
            })
        );

        // A gadget with the connected device's custom identity
        let custom = [device(0x046d, 0xc31c, None)];
        let mute = Mute::start(Ok(&custom), Some(&identities));
        assert_that!(
            mute,
            eq(&Mute {
                muted: true,
                reason: Some(ATTACHED.into())
            })
        );
        // A default gadget, while the connected device's identity is unknown
        let default = [device(0x1d6b, 0x0104, Some("JetKVM"))];
        assert_that!(Mute::start(Ok(&default), None).reason, some(eq(ATTACHED)));
        // No gadget seen, but a custom identity could hide one
        let unknown = Mute::start(Ok(&others), None);
        assert_that!(unknown.muted, eq(true));
        assert_that!(unknown.reason, some(contains_substring("cannot be told")));
        // The USB devices could not be listed
        let unlisted = Mute::start(Err("permission denied"), Some(&identities));
        assert_that!(unlisted.muted, eq(true));
        assert_that!(
            unlisted.reason,
            some(contains_substring("permission denied"))
        );
    }

    /// A JetKVM attached while playback runs mutes it again, even after the user unmuted,
    /// while other devices change nothing.
    #[test]
    fn a_jetkvm_attached_later_mutes_playback() {
        let identities = Identities::default();
        let mut mute = Mute::start(Ok(&[]), Some(&identities));
        assert_that!(mute.muted, eq(false));

        mute.on_attached(&device(0x0499, 0x1509, Some("Yamaha")), &identities);
        assert_that!(mute.muted, eq(false));

        mute.on_attached(&device(0x1d6b, 0x0104, None), &identities);
        assert_that!(
            mute,
            eq(&Mute {
                muted: true,
                reason: Some(ATTACHED.into())
            })
        );

        // The user may unmute, and another JetKVM mutes again.
        mute.set_by_user(false);
        assert_that!(
            mute,
            eq(&Mute {
                muted: false,
                reason: None
            })
        );
        mute.on_attached(&device(0x1234, 0x5678, Some("JetKVM")), &identities);
        assert_that!(mute.muted, eq(true));
    }
}
