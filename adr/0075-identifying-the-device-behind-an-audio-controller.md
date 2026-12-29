# 75. Identifying the device behind an audio controller

**Status:** proposed · **Date:** 2026-12-29

Supersedes the exclusions for Smart Sound and ARM boards in
[ADR 18](0018-audio-plays-on-any-sound-hardware-but-a-jetkvms.md).

## Context

A laptop's controller can drive both the speakers and a USB headset.
On Linux, a platform card can even [send audio over USB](https://docs.kernel.org/sound/soc/usb.html).
The controller alone cannot tell us whether playing sound will send it back to the JetKVM.

## Decision

- On Windows, recognize [Intel's SoundWire link](https://www.supermicro.com/en/support/faqs/faq.php?faq=34929)
  and the Snapdragon X Aqstic adapter (`AUCD`, vendor `QCOM`, device `0C29`) by their device IDs.
- For Intel's USB link, use the [endpoint's container](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/audio-endpoint-container-id).
  Windows groups the functions of a physical device there.
  Require a distinct container and one unambiguous USB vendor and product pair across its present USB functions.
  The usual JetKVM checks apply to that pair, for playback and recording.
- On Linux, after checking the local ALSA card and USB ancestry, recognize a platform device
  by its own device tree binding for Raspberry Pi HDMI or built-in audio, or a simple card wired for I²S.

## Consequences

When Windows groups the endpoint with the whole computer or Linux identifies only a generic
signal processor, JetKVM sound stays silent and the side window explains why.
Direct connections still play on any output through the same player and resampler.
