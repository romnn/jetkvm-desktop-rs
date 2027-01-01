# 39. The computer says how long a picture took there

**Status:** proposed · **Date:** 2026-12-28

Supersedes the last point of the decision in [ADR 21](0021-a-viewer-and-a-side-window.md), by which the
latency left out what happens on the target.

## Context

The latency is the first number of the side window, and the one that every change is weighed against
([ADR 9](0009-latency-first-reliable-on-every-machine.md)).
What the user feels is how long a change on the other screen takes until it is here.

The two computers share no clock.
OS Services knows when its screen changed and when it hands a picture to the network, and the viewer when that
arrives and when the GPU has drawn it.
A screen that stands still is encoded again and again, as browsers and decoders need it, and such a picture
takes next to nothing.

## Decision

- **The latency is that of a change, and each change counts once:** when the viewer has drawn the first picture
  that shows it.
  OS Services gives each picture the moment when the screen showed its change, and a repeated one the moment
  of the picture before, so the viewer tells them apart.
  A change whose first picture was lost counts when a later one shows it.
  The first picture of a session counts for nothing, as its change can be much older than that, and neither
  does the first one after the window was hidden or a question covered the picture.
- **Every moment belongs to one of three parts.**
  *Encode* goes from the change to the start of sending, *network* from there to the whole picture being here,
  and *decode* from there to the GPU having finished the frame.
  What waits to be sent counts as network, since a slow connection causes it.
- **Each picture carries its own times, in the video.**
  OS Services puts an SEI message into the access units, with the positions of the mouse that reach
  the display.
  The time to encode and the moment of the change are further fields of it, so they take the same way directly
  and through a JetKVM, which passes the video on as it is.
  `PROTOCOL.md` of OS Services has the message.
  A notification on the channel for calls would reach only viewers that are connected directly.
- **Each packet of a direct connection carries the clock of OS Services as it leaves,** in a header extension
  that the viewer offers.
  It is the clock of the moment in the message, so the two give the time until the picture left, with all
  waiting.
- **The time on the way is an estimate:** half of the shortest round trip of the last 30 seconds, and how much
  longer the picture took than the fastest one in them.
  So a queue on the way shows in the very picture that waited in it, and the unknown distance of the clocks falls
  out.
  Clocks that drift apart by 0.1 ms a second, which is much, add up to 3 ms.
  A queue that never empties, and a way there that is slower than the one back, stay unseen.
- **The GPU says when it has finished a frame,** to a callback, which runs when the app asks the device about it.
  The app does that each millisecond while a frame is unfinished, without a draw and without waiting.
- **While the screen stands still, the last latency stands.**
  It counts no second time in an average, and one slow change gives no warning.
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
  An older viewer reads the fields that it knows and offers no extension, and decoders skip the message.
  The size of the message says which fields are there.
  Without the moment of the change, as with OS Services up to 1.1.0, every picture counts, and without the clock
  the way is half of the newest round trip and the time from the first packet to the last.

### Not done

- **A clock that both share,** or a model of their drift, which is small beside what it would take.
- **Waiting for the GPU on a thread:** `wgpu` holds a lock meanwhile that presenting needs, so the next picture
  would be late.
- **Timestamps of the GPU,** which leave out how long the frame waited for other programs.

## Consequences

- Each picture is 44 or 45 bytes longer, and each packet of a direct connection 8, which is less than 1 % of the
  video.
- The latency leaves out what no program can see: the way of the input to the target, and the compositor and the
  monitor here.
  OS Services reads the screen at its own pace from NVIDIA cards under Wayland, where up to a refresh is missing.
- A packet that is sent again carries the clock of that moment, so the time until then counts as waiting to be sent.
  Both are network.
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
