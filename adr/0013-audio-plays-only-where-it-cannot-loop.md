# 13. Audio plays the target's sound, only where it cannot loop back

**Status:** proposed, partly superseded by [ADR 18](0018-audio-plays-on-any-sound-hardware-but-a-jetkvms.md), extended by [ADR 31](0031-the-microphone-is-on-for-one-session.md) · **Date:** 2026-12-19

Supersedes the sentence of [ADR 4](0004-str0m-carries-webrtc.md) that the offer has no audio, and
its consequence that audio is out of scope.

## Context

The device captures what the target plays into its USB sound card and sends it as G.722 at 16 kHz,
or as PCMU at 8 kHz when the offer lacks G.722, in packets of 20 ms (firmware 0.5.12, `webrtc.go`).
It sends nothing while audio is off in its settings, and after more than 100 ms of silence it moves
its RTP clock on by the silence while its sequence numbers stay contiguous.

The device takes its audio only from its USB sound card, never from HDMI (`audio.go`).
So the one loop is the client playing into a JetKVM's USB sound card, which sends the audio back,
louder each time.
The client often runs on the machine the JetKVM is plugged into, which sees that card as one of its
outputs.

Finding the JetKVM among the attached USB devices cannot rule the loop out alone.
The USB library leaves out a device whose probe failed, hotplug events arrive late, and a remote or
virtual output, such as a PipeWire tunnel to another machine's sound server, can reach the card with
nothing attached here.
Every JetKVM presents the generic composite gadget `1d6b:0104` with the manufacturer `JetKVM` by
default, and its settings can change both.
A failed reconfiguration can leave the old identity live while the settings already report the new
one.

cpal links ALSA dynamically on Linux, so a missing `libasound` would stop even a build that plays no
audio from starting, against [ADR 6](0006-releases-link-everything-they-can-statically.md).
cpal 0.17 and later also link the process-tap functions of macOS 14.2, which the release's SDK and
older systems lack.

## Decision

### The session

- The offer has one `recvonly` audio line with G.722 and PCMU, without RED.
  The microphone, a later change, makes it `sendrecv`.
- str0m waits for at most 2 packets or 10 ms across a gap, instead of 15 packets or a second.
- Packets go to the player through a bounded queue of 4, which drops the newest when full, never
  through the unbounded event or command queues; the drops are counted and logged now and then.
  Audio stays out of video's recovery and statistics, and the latency log leaves out the payload
  types the offer gives audio.
- `--no-audio` leaves the audio line out, and no sound device is looked at.
- The client only reads the device's settings, `getAudioConfig` and `getUsbConfig`; when audio is
  off there, the panel says where to turn it on.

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

### Where audio may play

Two independent rules, either of which stops playback, live in `audio/safety.rs`.

1. **Audio plays only on this computer's own PCI or High Definition Audio hardware, pinned to
   it.**
   This rule carries the guarantee: such hardware is never a JetKVM's USB sound card, whatever
   is attached.
   The default output qualifies only when the platform positively identifies it:
   - on Linux, an ALSA card whose sysfs device is on PCI, with no USB device above it.
     The sound server may run on another computer behind a forwarded socket, so the sink's card
     counts only when its long name, which the kernel writes with the card's bus address,
     matches this computer's card of that number.
     The peer credentials of the socket cannot tell: a socket-activated server's socket
     belongs to systemd;
   - on macOS, the transport types built-in, PCI, HDMI and DisplayPort;
   - on Windows, an endpoint whose device's instance ID starts with `HDAUDIO\`: a codec on the HD
     Audio link, onboard or the GPU's HDMI and DisplayPort.
     Intel Smart Sound devices, `INTELAUDIO\`, include USB audio and do not qualify.

   Anything else stays silent, with the reason in the panel and without an override.
   The stream opens only on an endpoint this check passed, pinned to that device, and is checked
   to be on it once it plays.
   Automatic routing, such as a new default, hotplug or the sound server's fallback, cannot move
   it.
   Outside this rule are two cases:
   - a program or a user that deliberately relinks the stream inside the sound server, for
     example with `pw-link`, which could cause feedback with any player;
   - a client inside a virtual machine on the target, whose host routes the VM's audio into
     the JetKVM's USB sound card, for example as the host's default output.
     The VM's emulated sound card, such as QEMU's Intel HD Audio, looks like local PCI hardware
     from inside, and the host's USB, the JetKVM included, is invisible to the VM.
     Only a loop detector that recognizes the client's own output coming back would catch
     this, which [#44](https://github.com/romnn/jetkvm-desktop-rs/issues/44) tracks.
2. **No audio for the session while the connected JetKVM may be attached here**, a best-effort
   backstop.
   Before any output opens, the client compares the attached USB devices with the identity the
   device's `getUsbConfig` reports, read as the kernel's configfs reads it, and with the default
   identity and manufacturer.
   A match, an unreadable identity or an unlistable bus ends audio for the session, without an
   override, and a match among later hotplug events silences the callback at once and closes
   the output.
   The USB library leaves out devices it fails to probe, and on Windows a failed enumeration can
   look like an empty bus, so this rule can miss an attached JetKVM.
   When it sees one, it also covers a stream deliberately relinked toward it.

The user's <kbd>Mute</kbd> is a plain mute on top of both.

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

- USB, Bluetooth and Intel Smart Sound outputs, and on Linux platform audio, get no audio, in
  exchange for a guarantee that does not depend on finding the JetKVM.
- A session with its JetKVM attached to this computer by USB has no audio, even on a safe output.
- A JetKVM connected to this computer by video alone, without USB, cannot be detected; the first
  rule still keeps audio out of its sound card.
- Echo from speakers into a room microphone is not prevented.
- G.722 and PCMU carry speech-grade audio, up to 7 kHz.

## References

- `crates/jetkvm-desktop-client/src/audio.rs`, `crates/jetkvm-desktop/src/audio/`
- [Firmware 0.5.12](https://github.com/jetkvm/kvm/tree/release/0.5.12): `webrtc.go`, `audio.go`,
  `internal/rtpclock/rtpclock.go`, `config.go`
