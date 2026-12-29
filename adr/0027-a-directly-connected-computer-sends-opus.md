# 27. A directly connected computer sends its sound as Opus

**Status:** accepted · **Date:** 2026-12-29

## Context

Over a direct connection, OS Services captures what the computer plays, at 48 kHz in stereo, and sends it.
People listen to music and watch films that way, so it has to sound as it does there.

A JetKVM takes its sound from its USB sound card, in G.722 or PCMU.
What plays here can get into that card and come back, which [ADR 13](0013-audio-plays-only-where-it-cannot-loop.md) and
[ADR 18](0018-audio-plays-on-any-sound-hardware-but-a-jetkvms.md) prevent.
A computer that captures its own sound has no such card.

## Decision

- **Opus in stereo with 320 kbit/s, in packets of 10 ms.**
  Each packet repeats the one before, so a single lost one is not heard.
  There is no setting for the codec: no other one has less delay, and at this rate none sounds better.
- **As loud as it is there, on every output.**
  Only the sound of a JetKVM is 12 dB quieter, so that a loop would fade.
- **One sound at a time:** that of the way in use, like the picture and the input.
- **No sound from the computer that the viewer runs on.** It would hear itself again and again.
- OS Services says that it is no USB device by answering `getUsbConfig` with `null`.
  A device that cannot answer may be a JetKVM, and there is no sound.
- `opus-rs` decodes it, which already encodes the sound for a TV ([ADR 23](0023-a-tv-plays-the-stream-with-moonlight.md)).
- The resampler takes Opus too, though most outputs run at its 48 kHz: it also follows the output's clock,
  which no other part does.

## Consequences

- A computer whose OS Services captures no sound is silent while it is connected to directly, although its
  JetKVM could play it.
  The user can choose the JetKVM then.
- With 5% of the packets lost, about one in 400 is missing instead of one in 20, and a lost packet arrives 10 ms later.
- Measured on a generated piece, 320 kbit/s keeps the noise of the codec 28, 25, 18 and 14 dB below the sound at 0–4, 4–10, 10–16 and 16–20 kHz.
  With 160 kbit/s it was 20, 12, 7 and 3 dB, for the same work of the processor.
