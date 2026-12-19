# 13. Audio plays the target's sound, only where it cannot loop back

**Status:** proposed · **Date:** 2026-12-19

Supersedes the sentence of [ADR 4](0004-str0m-carries-webrtc.md) that the offer has no audio, and
its consequence that audio is out of scope.

## Context

The device captures what the target plays into its USB sound card and sends it as G.722 at 16 kHz,
or as PCMU at 8 kHz when the offer lacks G.722, in packets of 20 ms (firmware 0.5.12, `webrtc.go`).
It sends nothing while audio is off in its settings, and after more than 100 ms of silence it moves
its RTP clock on by the silence while its sequence numbers stay contiguous.

The client often runs on the machine the JetKVM is plugged into.
That machine sees the JetKVM as a USB sound card, so playing into that card would send the client's
own output back to it, louder each time.
Every JetKVM presents the same USB identity by default, the generic composite gadget `1d6b:0104`
with the manufacturer `JetKVM` and no serial number, and its settings can change it.

cpal links ALSA dynamically on Linux, so a missing `libasound` would stop even a build that plays no
audio from starting, against [ADR 6](0006-releases-link-everything-they-can-statically.md).

## Decision

### The session

- The offer has one `recvonly` audio line with G.722 and PCMU, without RED.
  The microphone, a later change, makes it `sendrecv`.
- str0m waits for at most 2 packets or 10 ms across a gap, instead of 15 packets or a second.
- Packets go to the player through a bounded queue of 4, which drops the newest when full, never
  through the unbounded event or command queues.
  Audio stays out of video's recovery, statistics and latency log.
- `--no-audio` leaves the audio line out, and no sound device is looked at.
- The client only reads the device's settings, `getAudioConfig` and `getUsbConfig`; when audio is
  off there, the panel says where to turn it on.

### Playback

- One player thread per connection attempt decodes each packet and writes it, resampled to the
  output's rate, into one lock-free ring that the output's callback reads.
- That ring is the only buffer: a 40 ms reserve that grows by 20 ms when the output runs dry in a
  running stream and shrinks by 5 ms after 20 quiet seconds, between 20 ms and 100 ms.
  The resampling ratio follows the reserve by at most ±0.1% to absorb the two sample clocks'
  drift, a short loss plays as silence, and audio the output already replaced with silence, or
  that lies too far behind, is dropped instead of played late.
- A disconnect ends the player and its output; the next attempt gets fresh queues and decoders.

### Where audio may play

One module, `audio/safety.rs`, decides, and a stream opens only on the output it passed:

- The default output plays only when it is traced to its physical device, never by its name, and
  that device is not a JetKVM: on Linux through its ALSA card in sysfs, on macOS through Core
  Audio's transport type and the USB location or serial number in its UID, and on Windows through
  its Plug and Play container.
  An output that cannot be traced, such as a virtual, network or aggregate one, stays silent, and
  there is no override.
- A JetKVM is any USB device with the default IDs, the manufacturer `JetKVM`, or the IDs the
  connected device's settings configure.
- The stream is pinned to that device, so a later change of the default cannot move it into a
  JetKVM, and every reopen checks again.
- Playback starts muted while any JetKVM is attached to this machine, or while that cannot be
  told, and a JetKVM attached later mutes it; the user may unmute.

### Platforms

- **Linux** speaks the PulseAudio protocol in Rust to the user's sound server, PulseAudio or
  PipeWire, with a stream that may not move, and links no audio library.
- **macOS and Windows** play through cpal, on the enumerated device rather than the one that
  follows the default.

## Consequences

- A JetKVM plugged into this machine starts every session muted, even when the output is safe.
- Outputs the client cannot trace, such as an effects sink or a network output, stay silent.
- Echo from speakers into a room microphone is not prevented.
- G.722 and PCMU carry speech-grade audio, up to 7 kHz.

## References

- `crates/jetkvm-client/src/audio.rs`, `crates/jetkvm-desktop/src/audio/`
- [Firmware 0.5.12](https://github.com/jetkvm/kvm/tree/release/0.5.12): `webrtc.go`, `audio.go`,
  `internal/rtpclock/rtpclock.go`, `config.go`
