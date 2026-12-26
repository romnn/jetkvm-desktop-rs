# 27. A directly connected computer sends its sound as Opus

**Status:** proposed · **Date:** 2026-12-25

Extends the offer of [ADR 13](0013-audio-plays-only-where-it-cannot-loop.md), which had G.722 and
PCMU alone and no RED, and limits its two rules, and
[ADR 18](0018-audio-plays-on-any-sound-hardware-but-a-jetkvms.md), to JetKVMs.
Changes [ADR 26](0026-one-way-to-the-target-is-in-use.md), where the JetKVM played the sound beside the
direct way.

## Context

The client can connect straight to a computer that runs IP-KVM OS Services.
That computer captures what it plays by itself, at 48 kHz in stereo.
Sent as G.722, it would lose everything above 7 kHz and one of its sides.

The rules of ADR 13 and ADR 18 keep the client from playing into a JetKVM's USB sound card, which
would send the audio back.
A computer that captures its sound itself has no such card: what plays here does not reach it.

## Decision

- The sound is that of the way in use, like the picture and the input.
  One thread plays the sessions put in use one after the other, so no two are heard at once.
- The offer has Opus too, after G.722 and PCMU, with RED: each packet repeats the one before.
  A JetKVM goes on sending G.722.
- `opus-rs` decodes it, which already encodes the sound for a TV ([ADR 23](0023-a-tv-plays-the-stream-with-moonlight.md)).
- The playback buffer, the resampler and the outputs work in stereo.
  G.722 and PCMU play the same on both sides, and a TV still gets one channel.
- The resampler takes Opus as well, though most outputs run at its 48 kHz: it also follows the
  output's clock, which no other part does.
- OS Services answers `getUsbConfig` with `null`, as it is no USB device.
  With it, neither rule applies, and the sound plays on every output.
  A device that cannot answer may be a JetKVM, and there is no sound.

## Consequences

- A target whose OS Services captures no sound is silent while it is connected to directly, although its
  JetKVM could play it.
  The user can choose the JetKVM then.
- With 5% of the packets lost, about one in 400 is missing instead of one in 20.
  That costs 160 kbit/s, and a lost packet arrives 10 ms later.
- A client on the computer it shows, connected through `127.0.0.1` to try it, hears itself: an echo
  12 dB quieter each time.
- The offer leaves out that the client prefers stereo, which str0m cannot say of a codec with RED.
  OS Services sends stereo all the same.
- Whether a JetKVM's firmware is content with the longer offer is to be tried on a device.

## References

- `crates/jetkvm-desktop-client/src/audio.rs`, `crates/jetkvm-desktop/src/audio/`
