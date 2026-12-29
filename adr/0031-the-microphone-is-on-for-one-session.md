# 31. The microphone is on for one session, and exists on the target while it is on

**Status:** proposed · **Date:** 2026-12-26

Makes the audio line of [ADR 13](0013-audio-plays-only-where-it-cannot-loop.md) `sendrecv`, as that
record expected, and extends its rules to recording.
Adds to what the side window of [ADR 21](0021-a-viewer-and-a-side-window.md) shows.
[ADR 51](0051-a-microphone-of-a-driver.md) adds macOS and Windows, on which this record knows no microphone.

**Nobody has tried the microphone through a real JetKVM yet**, only through the stand-in of
`crates/jetkvm-desktop-device`.
Recording has run on Linux alone; the code for macOS and Windows, and macOS' question for the
permission, only compile.

## Context

The target's sound reaches the user, but the user's voice does not reach the target, so nobody can hold
a call on it.

- **A JetKVM** plays the audio it receives on its one audio line into the target as a USB microphone,
  in G.722, once that is on in its settings (firmware 0.5.12,
  [#36](https://github.com/romnn/jetkvm-desktop-rs/issues/36)).
  [`getMicrophoneState`](https://github.com/jetkvm/kvm/blob/9d44c276b8c5ac418a1dec1be5cdd56b2c231a6b/microphone.go)
  answers with `enabled`, which is the setting, and `active`, which is whether the target has the
  microphone.
- **OS Services on Linux** has to add a microphone to PipeWire or PulseAudio without root, and it must be
  gone with the viewer, even when the service is killed.
  A module loaded into either server, such as a null sink or a pipe, outlives the program that loaded
  it.
- **macOS** lets only an installed driver add a microphone.
- A microphone that is on without the user knowing is worse than one that is off when it should not be.

## Decision

- **The switch belongs to the session.**
  Every session offers its own, which is off at first, so a reconnect, another machine, the JetKVM taking
  over and a restart all begin with it off, without a rule for any of them.
  A click carries the identity of the switch it was made on, and counts for no other.
  It is not a setting, and has no option on the command line.
- **The recording belongs to the app,** and to no session and no window, since it can outlast both: the
  system takes its time to open and to close a device.
  The app's one `Microphone` is off, on, or stopping, and one job runs while it is not off.
  Turning it on starts that job, and only the end of the job, after the device is closed and the target's
  microphone removed, turns it off.
  Meanwhile no other job starts, so there are never two recordings.
- **The viewer says when it goes on, and the side window shows that it is not off:** a red label over the
  picture fades out once it can have been read, as nothing covers the picture for good
  ([ADR 21](0021-a-viewer-and-a-side-window.md)), and the first tab of the side window says "Microphone on"
  beside a red dot at least as long as the device is open, from the click on, also without a picture or a
  connection.
  The side window can be behind the viewer, show another tab or be scrolled, so it is no guarantee that
  the user sees it.
  Against a recording that goes unnoticed, the microphone goes on only by a click in the side window, the
  label says so where the user looks next, and macOS, Windows and some Linux desktops show a microphone in
  use themselves.
  Where it stops by itself, the viewer says so too, as someone in a call would go on speaking.
- **It is on only while the side window is open,** whose switch turns it off.
  Closing that window, the end of the session and quitting do the same as the switch.
  Quitting does not wait for the job: the end of the program closes the device, and the end of the session
  removes the target's microphone.
- **Permission, target, device, start.**
  The job asks macOS for the permission first, as it would otherwise hand over silence, then lets the
  target add its microphone, then opens the device without starting it, and starts it last.
  It looks after each of these steps, and right before the start, whether it was turned off meanwhile.
  What goes wrong turns the microphone off and says why; it is never retried by itself.
- **What turning it off promises:** nothing more goes to the transport, as handing over a packet and ending
  the voice take the same lock.
  A device that has not been told to start by then never is.
  If the system is starting it already, it closes as soon as that call returns, and may record until then;
  the side window shows it, and nothing of it is sent.
  What was handed over before is on its way, and RED may repeat it.
- **Fresh speech before complete speech.**
  Every part of the recording carries the time of its first sample, and what is older than 100 ms is not
  sent.
  The RTP time belongs to the session's audio line and goes on across all times the microphone is on, so it
  never goes back, and a gap in the recording is a gap in it.
- **The session encodes a packet as it sends it,** so its encoder has seen exactly what the decoder at the
  other end sees, but for what the network loses.
  G.722 keeps state from packet to packet, and a JetKVM decodes everything on the line with one decoder, so
  one encoder serves the session; a new one after a pause could begin with a loud crack.
  OS Services decodes each time the microphone is on with a new decoder, so Opus gets a new encoder then.
- **One audio line, now `sendrecv`, and no renegotiation.**
  With the microphone off, no device is open and nothing is sent.
  The answer names the codec, and one that does not take audio on the line means no microphone.
  OS Services takes mono Opus at 96 kbit/s in packets of 10 ms with RED, as it sends its own sound
  ([ADR 27](0027-a-directly-connected-computer-sends-opus.md)), and a JetKVM G.722 in packets of 20 ms,
  as it sends them itself.
- **OS Services answers `getMicrophoneState` as a JetKVM does**, where it can add a microphone, and adds
  or removes it with `guestMicrophoneSet`.
  A device that does not know the first call has no microphone, and the window offers no switch: a Mac,
  an older OS Services, older firmware.
  `getMicrophoneState` is only read; the JetKVM's setting is the user's to change.
  It is read as the session begins, for the switch, and again when the user turns the microphone on, so
  that nothing records for a target that does not have it.
  What the window says after that is only that this computer records and sends.
- **On Linux with PipeWire, the microphone is the one of [ADR 50](0050-sound-and-microphone-belong-to-whoever-uses-the-computer.md).**
- **With PulseAudio, the sound server makes the microphone and records it from OS Services**, with
  `module-tunnel-source`, which both servers have for the microphone of another computer.
  OS Services speaks the few requests of that protocol that being recorded takes.
  The microphone lives as long as this connection.
- **OS Services gives the sound server 10 ms of the voice every 10 ms, by the clock of the target.**
  [`neteq`](https://crates.io/crates/neteq), a port of WebRTC's jitter buffer, makes that of the packets:
  it follows the network and the viewer's clock by playing a little faster or slower, holds the voice back
  by about 20 ms for packets that come late, and drops what is more than 100 ms behind.
  Neither sound server says how much of the voice programs have still ahead of them, so handing over what
  comes when it comes leaves programs behind for good after every break of the network.
- **It records the first channel of the default microphone, pinned,** through the backends that play the
  sound already: the sound server's protocol on Linux, Core Audio on macOS, and cpal on Windows.
  cpal everywhere would bring back what ADR 13 left out: a link to `libasound`, and functions that only
  macOS 14.2 has.
- **It refuses the inputs that may loop:** a USB device with a JetKVM's default identity or its name, what
  could not be identified at all, and on Linux the monitor of an output and the microphone that OS Services
  adds to this same computer.
  "Could not be identified" is not "is something else": a Bluetooth headset, a laptop's own microphones and
  a virtual device are known to be no USB device, and are taken.
  A user who makes a virtual device the default input, such as Windows' _Stereo Mix_ or a noise filter,
  chose what is behind it.
  For a session with a JetKVM, its own USB identity counts too.
- **The macOS program carries the usage text in itself**, in the section that takes the place of a
  bundle's `Info.plist`, as the release is a program without a bundle.

## Alternatives

- **A null sink with a remap source**, which works on both servers, stays behind after a crash.
- **A pipe source** stays behind as well, and PipeWire's keeps 171 ms in reserve.
- **A playback stream with the property `media.class=Audio/Source`** is a microphone on PipeWire and ends
  with its connection, but PulseAudio has nothing like it.

## Consequences

- With both ways to the target, a call has to be switched on again after the JetKVM took over, and
  programs on the target see another microphone.
- Every JetKVM is now offered `sendrecv` instead of `recvonly`, also while the microphone is off.
  The JetKVM's own web page offers the same from the start, so its sound should go on; if it ever stops
  with this version, the offer is the first suspect.
- Programs find the microphone as `jetkvm-desktop`, and the user picks it there: in a trial with a sound
  card beside it, the card stayed the default.
- A program on the target that goes on recording once the microphone is gone can get another one, such as
  the target's own; the target's sound server decides that.
- A sound at the user's microphone is in a recording on the target about 70 ms later with PipeWire and
  50 ms with PulseAudio, at the median of a minute, and 116 and 83 ms at most.
  Both sides ran in one virtual machine, with a pipe for a microphone, so the network and the microphone's
  own hardware come on top.
  `neteq` and the packet itself take about 35 ms of that, and a buffer in PipeWire's module 30 ms.
- PipeWire's module takes back a delay by a few milliseconds a second at most.
  Where the clock of PipeWire itself falls behind, the voice comes later by as much for a while: up to
  200 ms in a virtual machine without a sound card, on a computer that was busy with other work.
- PipeWire works in steps of at most 10 ms while a program records the microphone, whatever that program
  asked for.
- A microphone that is muted gives silence like one in a quiet room, only more even; the window says so
  after two seconds of nothing but zeros.
- On Linux and macOS, the clock that the age of the voice is measured by stops while the computer sleeps.
  If the session survives that, up to 100 ms from before can be sent after it.
- Started from a terminal, macOS asks for the permission in the terminal's name.
- A JetKVM's microphone with another USB identity and name is not recognized, nor one behind a virtual
  device.
- Where the sound server runs on another computer, a sound card there is refused unless the sound server
  says that it is on PCI or Bluetooth.
- PipeWire takes every source for hardware that does not call itself virtual, by `node.virtual` or its class,
  so one that a user made without either is refused, with the reason in the window.
- On Windows laptops whose USB audio goes through Intel's Smart Sound driver, a USB headset cannot be told
  from a JetKVM and is refused; the laptop's own microphones and Bluetooth ones work.
- Opening the microphone of a Bluetooth headset can turn its sound to telephone quality.
- **The viewer does not cancel the echo from the speakers into the microphone, as the call does.**
  A program there that makes calls plays into the computer's output and records from its microphone, so it has both sounds.
  Measured with the canceller of WebRTC, as browsers have it: 47 to 64 dB of the echo are gone for a way there and back of up to 500 ms, also with clocks 60 ppm apart.
  One of our own would add 10 ms to the voice for nothing.

## References

- `crates/jetkvm-desktop/src/audio/microphone.rs`, `crates/jetkvm-desktop-client/src/microphone.rs`
- [`src/direct/microphone/`](https://github.com/romnn/os-services/tree/main/src/direct/microphone) of
  OS Services
