# 87. Cancel the echo where the viewer plays it

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 31](0031-the-microphone-is-on-for-one-session.md) to calls on speakers.

## Context

The other people in a call hear themselves when the viewer's speakers reach its microphone.
Only the viewer has both the samples it actually hands to its output and the recording from its microphone.
The other computer sees a virtual or USB microphone after the voice has already crossed the connection.

## Decision

Use the [Rust port of WebRTC AEC3](https://crates.io/crates/aec3) for cancellation on the recording thread.
It implements the same adaptive filtering and delay estimation on all three systems and keeps separate references for the two speakers.
The port's new code is MIT and its WebRTC portions are BSD-3-Clause.
It links into all six releases with Rust dependencies alone, as required by [ADR 6](0006-releases-link-everything-they-can-statically.md).
The implementation uses only the echo canceller and its frame buffers, with no second audio pipeline, automatic gain control or noise suppression.

The same session supplies the speaker reference and the recording.
The output callback hands over the samples it writes after gain and muting, including the silence it plays when the buffer runs out, tagged with their output frame index and start time.
Its reference queue exists only while recording for a session that may still play sound, and the callback never waits for it.
When the viewer cannot play sound for the session, as with `--no-audio`, `allow-sound = false` or `Output::Off`, the recording skips the canceller so it adds no delay and no work.
The recording thread keeps one continuous capture framer and overlap-add path for the whole eligible recording, advancing through render silence when playback is absent or stalled, and resets only render-side buffering, delay estimation and adaptive filters when the output changes, stalls or drops reference frames across a queue gap.
It drains only reference blocks up to the current capture packet's end time and, when starting or resetting playback with queued reference history, catches up the render delay buffer's read cursor to that packet so echo is found from the first word even when the microphone starts late or stalls.
It converts the reference to the voice codec's rate and gives the canceller 10 ms frames.
Opus already uses 10 ms packets and G.722 uses two such frames per packet, so neither waits for an extra frame.
The canceller's signal delay comes from its filter blocks and, at 48 kHz, the filter bank.
The generated-signal test measures that delay against the 10 ms budget while checking that speech survives alongside the echo.

Use a reference only for positively identified physical hardware at both ends, including physical Bluetooth speakers and microphones and built-in laptop microphones such as Intel Smart Sound DMIC on Windows, while keeping the existing JetKVM output restrictions unchanged.
A system-managed virtual source or sink may already be part of an echo canceller, and the viewer leaves it in charge.
The viewer leaves the call's audio processing and the other computer's routing alone.
Neither exposes a reliable signal for whether its own echo cancellation is active.

## Alternatives

- [Voice Processing on macOS](https://developer.apple.com/videos/play/wwdc2019/510/) couples capture and render in a voice-processing audio engine and requires stopping it to change modes.
  Using it would replace the viewer's independently pinned streams and require handing playback back when recording ends.
- [Windows communications processing](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/windows-11-apis-for-audio-processing-objects)
  depends on the render reference and on the endpoint providing an echo-cancelling audio effect.
  The communications category alone gives no common capability or delay bound across drivers.
- The [PipeWire echo-cancel module](https://docs.pipewire.org/page_module_echo_cancel.html) can own the reference locally, but it requires a module on the host and a different audio route.
  The viewer also runs with PulseAudio and must be able to pin the output under the JetKVM feedback rules.
- C++ bindings to WebRTC's audio processor would add a native library and toolchain to each release for the same algorithm.
  The Rust port adds one audio crate and five supporting numeric crates, with no new system requirements.
