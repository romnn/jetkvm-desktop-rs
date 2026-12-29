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
//!   Anything else gets no audio, without an override; Bluetooth, virtual and remote outputs
//!   among it.
//! - [`Guard::check`], a best-effort backstop, gives no audio for the session while the
//!   connected JetKVM may be attached to this computer, or while that cannot be told.
//!
//! Both hold for a JetKVM only.
//! A computer the client is connected to directly says that it is none: it captures what it plays
//! itself, and hears nothing of what plays here.
//!
//! The microphone has the same loop the other way round: a JetKVM's USB microphone, which repeats
//! what the client sends.
//! [`select_microphone`] judges it by the device it belongs to as well.
//!
//! A stream opens only on a [`SafeEndpoint`], which only those two make.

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

/// What the audio is kept away from.
#[derive(Debug, Clone, Copy)]
pub enum Guard {
    /// The connected JetKVM, wherever it turns up.
    JetKvm(Identities),
    /// Nothing, as there is no JetKVM.
    Nothing,
}

impl Guard {
    /// Returns what to keep the audio away from for the connected device's `identity`.
    ///
    /// # Errors
    ///
    /// Returns why there can be no audio when the identity is not known.
    pub fn new(identity: Identity) -> Result<Self, String> {
        match identity {
            Identity::Usb(UsbIdentity {
                vendor_id,
                product_id,
            }) => Ok(Self::JetKvm(Identities {
                configured: UsbIds {
                    vendor: vendor_id,
                    product: product_id,
                },
            })),
            Identity::NoJetkvm => Ok(Self::Nothing),
            Identity::Unknown => Err("the device's USB identity could not be read".into()),
        }
    }

    /// Decides whether the session may have audio, from the connected device's configured
    /// identity and the `devices` attached here, or why they could not be listed; returns what to
    /// watch for, or why not.
    pub fn check<'a>(
        identity: Identity,
        devices: Result<impl IntoIterator<Item = &'a Descriptor>, &str>,
    ) -> Result<Self, String> {
        let guard = Self::new(identity)?;
        let Self::JetKvm(identities) = guard else {
            return Ok(guard);
        };
        let mut devices = devices
            .map_err(|reason| format!("this computer's USB devices could not be listed: {reason}"))?
            .into_iter();
        if devices.any(|device| identities.matches(device)) {
            return Err(ATTACHED.into());
        }
        Ok(guard)
    }
}

/// The identities the connected JetKVM may present over USB: the one its settings
/// configure, and the default one, which a failed reconfiguration leaves live.
#[derive(Debug, Clone, Copy)]
pub struct Identities {
    configured: UsbIds,
}

impl Identities {
    /// Those of a JetKVM whose settings nobody read.
    const DEFAULT: Self = Self {
        configured: DEFAULT_IDS,
    };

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
    /// Local hardware with a known non-USB audio link, including the fixed outputs of a board.
    LocalNotUsb,
    /// A sound device attached to this computer by USB, as the USB device the output belongs
    /// to describes itself.
    LocalUsb(Descriptor),
    /// A physical Bluetooth audio device, refused for JetKVM playback but eligible for echo
    /// cancellation on direct calls.
    Bluetooth,
    /// A built-in microphone link, such as Intel Smart Sound DMIC, refused for JetKVM playback
    /// but eligible for echo cancellation.
    #[cfg_attr(
        not(any(windows, test)),
        expect(dead_code, reason = "only Windows Smart Sound constructs this variant")
    )]
    BuiltInMicrophone,
    /// Something that is known to be none of these, such as AirPlay or a virtual device, for
    /// this reason.
    Other(String),
    /// It could not be found out what it is, for this reason, so it may be on USB.
    Unidentified(String),
}

impl Hardware {
    /// Whether the endpoint is positively identified physical hardware rather than a virtual or
    /// unidentified device, so viewer-side echo cancellation can use it.
    pub(super) fn is_physical(&self) -> bool {
        matches!(
            self,
            Self::LocalNotUsb | Self::LocalUsb(_) | Self::Bluetooth | Self::BuiltInMicrophone
        )
    }
}

/// An audio output or a microphone, with what a stream on it needs.
#[derive(Debug)]
pub struct Endpoint<K> {
    /// What the platform opens it by, pinned to it.
    pub key: K,
    /// Its name, for the settings.
    pub name: String,
    /// Its frames per second.
    pub rate: u32,
    pub hardware: Hardware,
}

/// An output [`select`] found safe to play on, or a microphone [`select_microphone`] found safe to
/// record from.
#[derive(Debug)]
pub struct SafeEndpoint<K>(Endpoint<K>);

impl<K> SafeEndpoint<K> {
    pub fn endpoint(&self) -> &Endpoint<K> {
        &self.0
    }
}

/// Decides whether to play on the system's default output, which must be nothing the `guard`
/// keeps the audio away from; returns why not otherwise.
pub fn select<K>(default: Option<Endpoint<K>>, guard: Guard) -> Result<SafeEndpoint<K>, String> {
    let Some(endpoint) = default else {
        return Err("there is no default output".into());
    };
    let Guard::JetKvm(identities) = guard else {
        return Ok(SafeEndpoint(endpoint));
    };
    match &endpoint.hardware {
        Hardware::LocalUsb(device) if identities.matches(device) => {
            Err("the default output may be a JetKVM's sound card".into())
        }
        Hardware::LocalNotUsb | Hardware::LocalUsb(_) => Ok(SafeEndpoint(endpoint)),
        Hardware::Bluetooth => Err(
            "cannot tell whether the default output is a JetKVM's sound card: it is a \
             Bluetooth device"
                .into(),
        ),
        Hardware::BuiltInMicrophone => Err(
            "cannot tell whether the default output is a JetKVM's sound card: it is a \
             built-in microphone"
                .into(),
        ),
        Hardware::Unidentified(reason) | Hardware::Other(reason) => Err(format!(
            "cannot tell whether the default output is a JetKVM's sound card: {reason}"
        )),
    }
}

/// Decides whether to record from the system's default microphone; returns why not otherwise.
///
/// It is never a JetKVM's, not even of one that has nothing to do with the session, nor one that could
/// not be identified.
/// The `guard` knows the identity of the one that the session is with.
pub fn select_microphone<K>(
    default: Option<Endpoint<K>>,
    guard: Guard,
) -> Result<SafeEndpoint<K>, String> {
    let Some(endpoint) = default else {
        return Err("this computer has no microphone".into());
    };
    let identities = match guard {
        Guard::JetKvm(identities) => identities,
        Guard::Nothing => Identities::DEFAULT,
    };
    match &endpoint.hardware {
        Hardware::LocalUsb(device) if identities.matches(device) => {
            Err("the default microphone may be a JetKVM's".into())
        }
        Hardware::Unidentified(reason) => Err(format!(
            "cannot tell whether the default microphone is a JetKVM's: {reason}"
        )),
        Hardware::LocalUsb(_)
        | Hardware::LocalNotUsb
        | Hardware::Bluetooth
        | Hardware::BuiltInMicrophone
        | Hardware::Other(_) => Ok(SafeEndpoint(endpoint)),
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

    /// What a JetKVM with the [`CUSTOM`] identity may present.
    const IDENTITIES: Identities = Identities {
        configured: UsbIds {
            vendor: CUSTOM.vendor_id,
            product: CUSTOM.product_id,
        },
    };

    /// Local hardware off USB plays, and so does a USB device that is no JetKVM; one that
    /// may be the connected JetKVM, anything unidentified, or no output stays silent.
    #[test]
    fn local_hardware_plays_unless_it_may_be_the_jetkvm() {
        let guard = Guard::JetKvm(IDENTITIES);
        let output = |hardware| Endpoint {
            key: 7,
            name: "Speakers".into(),
            rate: 48_000,
            hardware,
        };
        let key =
            |selected: Result<SafeEndpoint<u32>, String>| selected.map(|safe| safe.endpoint().key);

        // This computer's own hardware, and a USB speaker
        let built_in = select(Some(output(Hardware::LocalNotUsb)), guard);
        assert_that!(key(built_in), ok(eq(&7)));
        let speaker = Hardware::LocalUsb(device(0x2717, 0x5086, Some("MV-SILICON")));
        assert_that!(key(select(Some(output(speaker)), guard)), ok(eq(&7)));

        // A USB device with any identity of the connected JetKVM
        for jetkvm in [
            device(0x046d, 0xc31c, None),
            device(0x1d6b, 0x0104, None),
            device(0x1234, 0x5678, Some("JetKVM")),
        ] {
            let selected = select(Some(output(Hardware::LocalUsb(jetkvm.clone()))), guard);
            assert_that!(
                key(selected),
                err(contains_substring("JetKVM's sound card")),
                "{jetkvm:?}"
            );
        }

        // Bluetooth, built-in microphones, anything unidentified, or no output
        let bluetooth = select(Some(output(Hardware::Bluetooth)), guard);
        assert_that!(key(bluetooth), err(contains_substring("Bluetooth")));
        let built_in_mic = select(Some(output(Hardware::BuiltInMicrophone)), guard);
        assert_that!(
            key(built_in_mic),
            err(contains_substring("built-in microphone"))
        );
        let other = select(
            Some(output(Hardware::Other("it is no sound card".into()))),
            guard,
        );
        assert_that!(key(other), err(contains_substring("it is no sound card")));
        assert_that!(
            key(select(None, guard)),
            err(eq("there is no default output"))
        );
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
            Guard::check(Identity::Usb(CUSTOM), Ok(&others)),
            ok(anything())
        );

        // The identity could not be read, or the devices could not be listed
        assert_that!(
            Guard::check(Identity::Unknown, Ok(&others)),
            err(contains_substring("identity"))
        );
        assert_that!(
            Guard::check(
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
                Guard::check(Identity::Usb(CUSTOM), Ok(&devices)),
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
        let guard = Guard::check(Identity::NoJetkvm, Ok(&attached))
            .map_err(|reason| color_eyre::eyre::eyre!(reason))?;
        for hardware in [
            Hardware::LocalUsb(jetkvm),
            Hardware::Bluetooth,
            Hardware::Other("it is a virtual output".into()),
        ] {
            let output = Endpoint {
                key: 7,
                name: "Headset".into(),
                rate: 48_000,
                hardware,
            };
            assert_that!(select(Some(output), guard), ok(anything()));
        }
        Ok(())
    }

    #[test]
    fn the_microphone_is_never_a_jetkvms() {
        let select = |hardware, guard| {
            let endpoint = Endpoint {
                key: 7,
                name: "Microphone".into(),
                rate: 48_000,
                hardware,
            };
            select_microphone(Some(endpoint), guard)
        };
        let beside_a_jetkvm = Guard::JetKvm(IDENTITIES);
        let usb = |vendor, manufacturer| Hardware::LocalUsb(device(vendor, 0x5678, manufacturer));
        for jetkvm in [
            usb(0x1234, Some("JetKVM")),
            Hardware::LocalUsb(device(DEFAULT_IDS.vendor, DEFAULT_IDS.product, None)),
            Hardware::Unidentified("its USB device names no IDs".into()),
        ] {
            for guard in [beside_a_jetkvm, Guard::Nothing] {
                let refusal = select(jetkvm.clone(), guard);
                assert_that!(refusal, err(contains_substring("JetKVM's")));
            }
        }
        let virtual_mic = Hardware::Other("it is a virtual microphone".into());
        for microphone in [
            usb(0x1234, Some("Blue")),
            Hardware::LocalNotUsb,
            Hardware::Bluetooth,
            Hardware::BuiltInMicrophone,
            virtual_mic,
        ] {
            for guard in [beside_a_jetkvm, Guard::Nothing] {
                assert_that!(select(microphone.clone(), guard), ok(anything()));
            }
        }
        // What the settings of the session's JetKVM make it look like is known only there.
        let UsbIds { vendor, product } = IDENTITIES.configured;
        let configured = Hardware::LocalUsb(device(vendor, product, None));
        assert_that!(select(configured.clone(), beside_a_jetkvm), err(anything()));
        assert_that!(select(configured, Guard::Nothing), ok(anything()));
        let none = select_microphone::<u32>(None, Guard::Nothing);
        assert_that!(none, err(anything()));
    }

    /// Physical devices, Bluetooth included, qualify for echo cancellation; virtual and
    /// unidentified devices do not.
    #[test]
    fn physical_hardware_includes_bluetooth_and_excludes_virtual_devices() {
        assert_that!(Hardware::LocalNotUsb.is_physical(), eq(true));
        assert_that!(
            Hardware::LocalUsb(device(0x2717, 0x5086, None)).is_physical(),
            eq(true)
        );
        assert_that!(Hardware::Bluetooth.is_physical(), eq(true));
        assert_that!(Hardware::BuiltInMicrophone.is_physical(), eq(true));
        assert_that!(Hardware::Other("virtual".into()).is_physical(), eq(false));
        assert_that!(
            Hardware::Unidentified("unknown".into()).is_physical(),
            eq(false)
        );
    }

    /// A JetKVM attached later is recognized, other devices are not.
    #[test]
    fn a_jetkvm_attached_later_is_recognized() {
        assert_that!(IDENTITIES.matches(&device(0x0499, 0x1509, None)), eq(false));
        assert_that!(IDENTITIES.matches(&device(0x046d, 0xc31c, None)), eq(true));
    }
}
