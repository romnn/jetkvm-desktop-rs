# 23. A TV plays the stream with Moonlight, from a crate of its own

**Status:** proposed, extended by [ADR 24](0024-tvs-without-an-app-through-tvpipe.md) ·
**Date:** 2026-12-23

Extends [ADR 2](0002-only-the-app-crate-knows-the-ui-toolkit.md) with a crate.

## Context

The target's picture and sound should also play on a TV, an Apple TV first, with as little delay as
possible.
The JetKVM serves one client at a time, so the app has to pass on what it receives.

A TV app of our own would have to be written for each platform and brought into its store.
AirPlay has no maintained open implementation that sends a live screen, and Google Cast buffers for a
fixed delay and does not reach an Apple TV.
[Moonlight](https://moonlight-stream.org) is an open-source app for playing games from another
computer with little delay, in the stores for Apple TV, Google TV and the Fire TV devices that run
Android.

## Decision

**`jetkvm-desktop-cast` speaks Moonlight's protocol as the computer it plays from.**
It takes encoded pictures and packets of sound, and knows no window, UI, decoder or JetKVM protocol,
which `depfence.toml` enforces.
It plays the sound calibration of [ADR 93](0093-the-sound-of-a-tv-matches-its-picture-by-one-number.md), whose crate
also reads videos with FFmpeg, and uses nothing of that part itself.
The app connects it to the sessions, in `tv.rs`, and to the side window.

- **The pictures are passed on as they are**, without decoding and encoding them again.
  Only a keyframe gets the newest parameter sets in front of it, and nothing else, as Moonlight finds
  it by them and the session may hand them over as a unit of their own.
  The sound is encoded again, as the JetKVM sends G.722 and Moonlight plays only Opus.
  The app gives the crate the decoder for it, which runs on the crate's thread and only while a TV
  plays.
  The thread numbers what it is fed, and so tells the decoder of every packet that was left out,
  after which a decoder that predicts from one packet to the next starts anew.
- **The viewer comes first** ([ADR 9](0009-latency-first-reliable-on-every-machine.md)).
  The session hands each access unit to the decoder's queue and then to the TV's, without waiting for
  either.
  Everything else runs on a thread of its own, and a TV that cannot keep up loses only its own
  pictures.
  It is taken from the session and not from the decoder, whose queue drops what the TV could still
  use.
  [A recording](0092-a-recording-is-what-arrived.md) gets it at the same place.
- **A TV's keyframes are few.**
  A keyframe request pauses the viewer for some 300 ms
  ([ADR 16](0016-a-loss-is-resent-or-costs-one-keyframe.md)).
  A TV may cause one when it starts, and then after growing pauses, of up to ten seconds.
  A gap in what the JetKVM sent is the decoder's to ask for, not the TV's too.
- **Streaming is something one does, and no setting.**
  A button in Metrics opens a panel with the TVs, and so does **View → Stream to a TV…** on macOS.
  The side window alone decides whether the panel is open, and tells the thread when that changes.
  The thread alone decides when it is done: once nobody looks and no TV plays or is about to.
  Nothing of this is saved, and a TV with Moonlight that stopped needs the panel once more before it can play
  again.
  A TV that asks for its PIN opens the side window and the panel.
  While the panel is closed, the viewer says over the picture that a TV does not play.
- **Only paired TVs, and only encrypted.**
  It answers only private networks.
  The ports of the stream itself are open only while a TV plays, on the address of this computer the
  TV reached: from another one, which a computer with two network connections may pick by itself, the
  TV takes nothing.
  A TV pairs by the PIN it shows, which both sides prove to know, and launches the stream over HTTPS
  with its certificate.
  The launch carries the key that encrypts the pictures, the sound and the control channel; a TV
  whose Moonlight does not encrypt all three is refused.
  A machine that is not paired gets a few of the web server's connections at a time, one request on
  each, and nothing of a stream's control channel, which takes only what comes from the address of
  the stream's TV.
  Forgetting the TVs changes the file at once, so it holds also when the app quits right after.
  It ends all there is of them, and when the file cannot be written, the panel says that the TVs are still
  paired.
  A TV is paired only once the file names it.
- **One task owns a stream, from its first port to its last.**
  It opens all ports before it tells the TV that it plays, and closes all of them before the next
  stream begins.
  A stream ends when its TV leaves the control channel or does not come to it, when the pictures
  change their codec, when the next stream starts, and when the user stops it.
  None of these names a stream, so nothing of an earlier stream can end or disturb the next.
  A TV's request to cancel is answered and changes nothing, as nothing runs here beyond a stream.
- **What belongs to the TVs ends as one.**
  The connections, the pairing, what a TV launched and the stream are parts of one task, which begins
  when somebody opens the panel, and ends as a whole before the thread reports that it is over.
  The thread does what the window tells it in that order.
  So a TV that was picked plays also when the panel closes right after.
- **Only the thread knows how it is doing.**
  It reports whether it is there for the TVs, what they do, and what keeps Moonlight from playing, whenever that changed.
  The panel shows the last report.
  A TV's request for a PIN has a number, so a PIN is typed and entered for that request alone.
- **The protocol follows [moonshine](https://github.com/hgaiser/moonshine)**, a host in Rust under the
  BSD 2-Clause License.
  It is an application with a compositor of its own, so the crate cannot depend on it.
  Nothing comes from Sunshine or Moonlight itself, which are under the GPL.

Established crates do what is not specific to this protocol
([ADR 15](0015-established-crates-over-our-own.md)): `hyper` and `rustls` for the web server, `rcgen`
for the certificate, `aws-lc-rs` for the cryptography, `mdns-sd` for being found, `rusty_enet` for the
control channel, `fec-rs` for the parity and `opus-rs` for the sound.
`fec-rs` is young, but its matrix is the one Moonlight decodes; `opus-rs` is a port of libopus without
C, which no release build has to compile.
RTSP is read by hand, as Moonlight's leaves out what the general parsers require.

## Consequences

- One TV plays at a time, and the last one to start wins.
- On a desktop PC, a 4K60 picture is on its way to the TV 0.6 ms after it arrived in the median, and
  1.1 ms in 95 of 100 cases.
  A keyframe takes some 4 ms, as it goes out in bursts a Wi-Fi access point can pass on.
- The viewer keeps its rate and its delay while a TV plays.
- The TV gets the size, rate and codec the JetKVM sends, whatever it asks for, and may not be able to
  show them: Android prepares its decoder for the size set in Moonlight.
- Moonlight sets a stream up over a connection that is not encrypted.
  The key does not cross it, so nobody can see or hear the stream by it; who can pose as the TV on
  the network can disturb a stream while it starts.
- The vector that encrypts the sound repeats every 65,536 packets, about five and a half minutes, as
  the TV computes it from a number of 16 bits.
- Moonlight controls nothing on the target: its input is ignored.
- The ports are Moonlight's and cannot be chosen, so no TV can play with Moonlight while Sunshine runs
  on the same computer.
- Chromecasts without Google TV and Fire TV devices with Vega OS have no Moonlight.
- The sound is speech-grade, as the JetKVM's is.

## References

- `crates/jetkvm-desktop-cast/`, `crates/jetkvm-desktop/src/tv.rs`, and `Tap` in
  `crates/jetkvm-desktop-client/src/session/mod.rs`.
