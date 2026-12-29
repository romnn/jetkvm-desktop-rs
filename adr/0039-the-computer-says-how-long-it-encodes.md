# 39. The computer says how long a picture took there

**Status:** proposed · **Date:** 2026-12-28

Supersedes the last point of the decision in [ADR 21](0021-a-viewer-and-a-side-window.md), by which the
latency left out what happens on the target.

## Context

The latency is the first number of the side window, and the one that every change is weighed against
([ADR 9](0009-latency-first-reliable-on-every-machine.md)).
It had the network and this computer in it, and not the capture and the encoder of the target, which can
take longer than both.

The two computers share no clock, so the viewer cannot measure that part.
OS Services can: it knows when the screen showed a picture and when it hands that to the network.

## Decision

- **OS Services sends the time itself, not a moment.**
- **Each picture carries its own time, in the video.**
  OS Services already puts an SEI message into the access units, with the positions of the mouse that reach
  the display.
  The time is one more field of it, so it takes the same way directly and through a JetKVM, which passes the
  video on as it is.
  `PROTOCOL.md` of OS Services has the message.
  A notification on the channel for calls would reach only viewers that are connected directly.
- **The time begins when the screen showed the picture,** and ends when the picture goes to the network, or
  to the JetKVM.
  ScreenCaptureKit and DXGI say when that was, and every other capture reads the screen as it is at that
  moment.
  So it has the waiting, copying, converting and encoding in it, on every system.
- **It is a part of the latency like the other two,** before them in the bar and the graph.
  Only a sum with all three is called the end-to-end latency.
- **A latency is one value: its three parts, as averages over the same pictures.**
  The time to encode is in it only if each of these pictures says its own.
  The large number is one such value, the bar another, and each point of the graph a third, so no part
  stands beside one that was measured over other pictures.
- **Its pictures come from one source, in one session, without a pause.**
  The source changes between HDMI and OS Services, sessions end, also when the viewer changes from the
  direct connection to the JetKVM or back, and a capture pauses while the screen is off.
  One meter holds all that the viewer knows of the pictures from one source.
  A new one takes its place at each of these changes, so nothing has to be reset, and nothing is left over.
- **A picture whose first packet was read before the change counts for nothing.**
  It is of the source before, and waited for the decoder or the renderer when the change came.
  The change is the moment when the pictures end, and not when the next ones begin, as the first of those can
  be here before the device tells of them.
- **The number and the bar start anew with the meter,** and show nothing until it has measured a picture.
  The graph keeps its past and has a gap there.
- **Without the time to encode, the side window says that it is unknown:** beside the number, in the bar, and
  where the target encodes also that OS Services does not say it.
  That is so with version 1.0.0 and with a later one that does not know the time, which the viewer cannot
  tell apart, so it does not ask for an update.
  An unknown time never counts as zero without a word.
- **The major version stays** ([ADR 33](0033-one-major-version-speaks-one-direct-protocol.md)).
  A viewer of version 1.0.0 reads the positions as before and nothing behind them, and decoders skip the
  message.
  The size of the message says whether the time is there, which it is not from OS Services 1.0.0.

## Consequences

- Each picture is 34 bytes longer in H.264 and 35 in H.265, which is 17 kbit/s at 60 pictures a second.
- The end-to-end latency leaves out what no program can see: the way of the input to the target, the time
  until the target's screen shows a change, and that of the monitor here.
- Through a JetKVM, it also leaves out how long that takes to pass a picture on, which nothing says.
  The side window has "+ JetKVM" beside the number then.
- A JetKVM that captures from HDMI encodes by itself, and does not say how long that takes.
- A picture does not say where it comes from, so the viewer tells the pictures of two sources apart by the
  moment at which the device reported the change.
  When one source follows the other without a pause, a picture of the new one that came before that report
  counts for nothing, and the latency stays unknown until the next one.
  A picture of the old source that the network delivers after the report counts for the new one.

## References

- `crates/jetkvm-desktop-client/src/message.rs`, `crates/jetkvm-desktop/src/measure.rs`,
  `crates/jetkvm-desktop/src/side/history.rs`, `crates/jetkvm-desktop/src/side/metrics.rs`
- `src/video/message.rs` and `PROTOCOL.md` of [OS Services](https://github.com/romnn/os-services)
