# 18. Audio plays on this computer's sound hardware, unless it is a JetKVM's

**Status:** proposed, partly superseded by [ADR 75](0075-identifying-the-device-behind-an-audio-controller.md) · **Date:** 2026-12-21

Supersedes rule 1 of [ADR 13](0013-audio-plays-only-where-it-cannot-loop.md), which played only on
PCI and High Definition Audio hardware.

## Context

The one loop is the client playing into the connected JetKVM's USB sound card, which sends the audio
back (ADR 13).
That card exists only on the computer the JetKVM is plugged into.

ADR 13's rule 1 played only on this computer's own PCI or High Definition Audio hardware, which can
never be that card, whatever is attached.
It judged the output by its bus rather than by whether it is a JetKVM, so every USB speaker, headset
and DAC stayed silent, though most of them sit on a computer that no JetKVM is plugged into.
A desktop with USB speakers got no audio from a JetKVM plugged into another computer
([#52](https://github.com/romnn/jetkvm-desktop-rs/issues/52)).

Finding the JetKVM among the attached USB devices stays unreliable, for the reasons ADR 13 gives:
the USB library leaves out a device whose probe failed, and hotplug events arrive late.
Reading the one device an output belongs to is different.
The platform names that device for the output itself, so no list can leave it out, and the device
describes itself with the identity it presents now:

- on Linux, the sysfs device of the sink's ALSA card is an interface of a USB device, whose
  `idVendor`, `idProduct` and `manufacturer` the kernel keeps;
- on Windows, the device an endpoint belongs to has an instance ID such as
  `USB\VID_2717&PID_5086&MI_00\…`, which names the vendor and product IDs;
- on macOS, Apple's USB audio driver ends a device's model UID with its vendor and product IDs as
  four hex digits each, such as `USB Audio:1d6b:0104`, which Chromium relies on too, and Core Audio
  gives the device's manufacturer.

## Decision

The default output plays when the platform positively identifies it as this computer's own sound
hardware, and that hardware is not a JetKVM's sound card:

- **PCI and High Definition Audio hardware plays**, identified as ADR 13 decided, the Linux check
  that the sink's card is this computer's and not a forwarded sound server's included.
- **So does a codec that Intel Smart Sound drives on Windows.**
  Its instance ID starts with `INTELAUDIO\FUNC_`, then with the vendor and the device as after `HDAUDIO\`.
  The other devices of Smart Sound name the link they are on, with USB and Bluetooth among them, so they stay
  silent, also a USB headset, which its driver does not name.
- **So does a card on Linux whose driver is on the platform bus below a device on PCI,** as on laptops whose
  sound goes through a signal processor.
  The platform bus alone says nothing: a loopback card is on it, and the card of an ARM board can feed a USB
  device by itself ([the kernel's documentation](https://docs.kernel.org/sound/soc/usb.html)), which nothing
  at the card shows.
- **A USB device plays unless its identity may be the connected JetKVM's**: the vendor and product
  IDs that the device's `getUsbConfig` reports, the default IDs `1d6b:0104`, or the manufacturer
  `JetKVM`, the identities rule 2 of ADR 13 already watches for.
  A match stays silent with the reason "the default output may be a JetKVM's sound card", and the
  player tries again later, as after any other refusal.
- **Anything else stays silent**, without an override: an output whose USB device cannot be
  identified, Bluetooth, AirPlay, virtual and network outputs, the sound of ARM boards on Linux, and what this
  record does not name, as perhaps the speakers of Windows on ARM.

The rest of ADR 13 stands: the stream is pinned to the output that was checked, and checked to be on
it once it plays; rule 2 still ends audio for the session while the connected JetKVM may be attached
here; and every reopening checks the output again.

## Consequences

- USB speakers, headsets and DACs play on Linux, Windows and macOS where the platform names their
  device's IDs.
  One it does not name stays silent: a Windows endpoint whose device is no `USB\` device, as behind
  some vendors' drivers, or a macOS model UID in another format, which Apple does not document.
- PCI and High Definition Audio hardware keeps rule 1's guarantee, which does not depend on finding
  the JetKVM.
  A USB output's safety rests on the identity its own device presents.
- If a JetKVM attached to this computer presents another USB identity than the one the window read
  when the connection started, both rules can miss it.
  That happens after a change of identity that failed halfway, or one made during the session
  while the JetKVM's USB went elsewhere.
  For USB outputs the two rules no longer fail independently: where ADR 13 kept the audio out of
  such a JetKVM, its sound card can now play as the default output, and the audio loops.
  A loop detector that recognizes the client's own output coming back
  ([#44](https://github.com/romnn/jetkvm-desktop-rs/issues/44)) would catch it, together with a
  window in a virtual machine, whose emulated sound card, on PCI or USB, does not show where the
  host sends its audio.
- Nobody has tried a laptop with a signal processor or with Intel Smart Sound on the real thing yet.
- Windows keeps no manufacturer string for a USB device, so there only the IDs are compared, as rule 2
  does.

## References

- `crates/jetkvm-desktop/src/audio/safety.rs`, `linux.rs`, `windows.rs`, `macos.rs`
- [ADR 13](0013-audio-plays-only-where-it-cannot-loop.md)
