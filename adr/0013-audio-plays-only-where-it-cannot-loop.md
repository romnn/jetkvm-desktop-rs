# 13. Audio plays the target's sound, unless the viewer shows this computer

**Status:** accepted · **Date:** 2026-12-30

Supersedes the sentence of [ADR 4](0004-str0m-carries-webrtc.md) that the offer has no audio, and
its consequence that audio is out of scope.
Extended by [ADR 27](0027-a-directly-connected-computer-sends-opus.md),
[ADR 31](0031-the-microphone-is-on-for-one-session.md) and
[ADR 78](0078-sound-and-microphone-are-offered-independently.md).

## Context

A JetKVM captures what the target plays into its USB sound card and sends it as G.722 at 16 kHz,
or as PCMU at 8 kHz when the offer lacks G.722, in packets of 20 ms (firmware 0.5.12, `webrtc.go`).
It sends nothing while audio is off in its settings, and after more than 100 ms of silence it moves
its RTP clock on by the silence while its sequence numbers stay contiguous.
Over a direct connection, OS Services sends stereo Opus at 48 kHz
([ADR 27](0027-a-directly-connected-computer-sends-opus.md)).

When a viewer shows the computer that it runs on, playing the target's sound or sending the
microphone can loop back into the same computer, louder each time.
That happens when a direct connection connects to this computer, or when the connected JetKVM is
attached to this computer by USB.

cpal links ALSA dynamically on Linux, so a missing `libasound` would stop even a build that plays no
audio from starting, against [ADR 6](0006-releases-link-everything-they-can-statically.md).
cpal 0.17 and later also link the process-tap functions of macOS 14.2, which the release's SDK and
older systems lack.

## Decision

### The session

- The offer has one audio line whose direction depends on `allow-sound` and `allow-microphone`
  ([ADR 78](0078-sound-and-microphone-are-offered-independently.md)).
- str0m waits for at most 2 packets or 10 ms across a gap, instead of 15 packets or a second.
- Packets go to the player through a bounded queue of 8, which drops the newest when full, never
  through the unbounded event or command queues; the drops are counted and logged now and then.
  Audio stays out of video's recovery and statistics, and the latency log leaves out the payload
  types the offer gives audio.
- `--no-audio` leaves the audio line out, and no sound device is looked at.
- The client only reads the device's settings, `getAudioConfig` and, for a JetKVM, `getUsbConfig`;
  when audio is off there, the panel says where to turn it on.

### Playback

- One player thread per connection attempt decodes each packet and writes it, resampled to the
  output's rate, into one lock-free ring that the output's callback reads.
- rubato's asynchronous sinc resampler converts the rate, a packet at a time, with a 64-tap filter
  that delays the audio by 2 ms for G.722 and 4 ms for PCMU.
  Its cutoff is set to 0.94 of the codec's Nyquist frequency rather than rubato's automatic 0.79,
  which would lose 29 dB at 7 kHz: G.722 stays within 1 dB up to 7 kHz and PCMU up to 3.4 kHz,
  and the nearest images, at 9 and 4.6 kHz, lie about 100 dB down.
  Linear interpolation would leave images 47 dB down.
- That ring is the only buffer: a 40 ms reserve that grows by 20 ms when the output runs dry in a
  running stream and shrinks by 5 ms after 20 quiet seconds, between 20 ms and 100 ms.
  The resampling ratio follows the reserve by at most ±0.1% to absorb the two sample clocks'
  drift, a short loss plays as silence, and audio that lies too far behind is dropped instead of
  played late.
- A packet that waited more than 100 ms since it arrived, as while the player stalled, is dropped
  before decoding, and the stream starts over after it.
- The callback skips to a frame the player names and counts what it skipped, so a skip asked for
  against a reserve the callback has since played drops nothing newer.
- A disconnect ends the player and its output; the next attempt gets fresh queues and decoders.

### When sound and microphone stay off

The viewer plays no sound and sends no microphone when it shows the computer that it runs on:

- **Over a direct connection,** when the peer's IP address equals this computer's local IP address
  for the signaling socket (`is_this_computer`).
- **Through a JetKVM,** when a JetKVM is attached to this computer by USB: a USB device whose
  vendor and product IDs match `getUsbConfig` (when readable), or the default gadget IDs
  `1d6b:0104`, or whose manufacturer is `JetKVM`.
  `nusb` lists the attached USB devices and watches hotplug events across Linux, macOS and Windows
  ([ADR 15](0015-established-crates-over-our-own.md)).
  When a JetKVM is attached during a session, playback mutes and closes and any active recording
  stops; when it is detached, playback can open again.
- **Whatever cannot be answered counts as no:** an unreadable `getUsbConfig`, an unlistable USB bus
  or an unavailable hotplug watch does not turn off sound or the microphone.
- **No sound device is judged by its hardware, bus, path or name.**
  Playback opens the system's default output and recording opens the default microphone (excluding
  Linux sink monitors that repeat an output), pinned to that device.

The user's <kbd>Mute</kbd> is a plain mute on top.

### Platforms

- **Linux** speaks the PulseAudio protocol in Rust to the user's sound server, PulseAudio or
  PipeWire, and links no audio library.
  Each attempt opens its own connection and shuts its socket down when done, which ends the
  protocol crate's reactor thread.
- **macOS** plays through a HAL output unit of Core Audio, pinned to the device's ID, and links
  nothing newer than macOS 10.6.
- **Windows** plays through cpal, on the enumerated endpoint rather than the one that follows the
  default.

## Consequences

- Sound and microphone work on every output and input of the computer, including Bluetooth,
  AirPlay, USB, virtual devices, Intel Smart Sound and ARM boards.
- A viewer that runs on the computer a JetKVM shows over video alone without USB, or inside a
  virtual machine whose host holds the JetKVM, cannot detect the JetKVM; `--no-audio` turns sound
  off there.
- With a second JetKVM on the USB of this computer, sound through the one that is shown stays off too, as both say the same
  of themselves by default.
  A direct connection is not affected.
- Echo from speakers into a room microphone is not prevented.
- G.722 and PCMU carry speech-grade audio, up to 7 kHz.

## References

- `crates/jetkvm-desktop-client/src/audio.rs`, `crates/jetkvm-desktop/src/audio/`
- [Firmware 0.5.12](https://github.com/jetkvm/kvm/tree/release/0.5.12): `webrtc.go`, `audio.go`,
  `internal/rtpclock/rtpclock.go`, `config.go`
