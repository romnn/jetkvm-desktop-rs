# 10. Video recovery belongs to the decoder, delivered input to the session

**Status:** proposed, partly superseded by [ADR 16](0016-a-loss-is-resent-or-costs-one-keyframe.md), extended by [ADR 17](0017-pointer-moves-go-out-at-most-60-a-second.md) · **Date:** 2026-12-18

Supersedes the video recovery and pointer-collapsing parts of
[ADR 4](0004-str0m-carries-webrtc.md), the full-queue part of
[ADR 5](0005-the-newest-frame-wins.md), and the sentence of
[ADR 3](0003-hardware-decoding-per-platform.md) that leaves parameter sets on Windows to
Microsoft's decoder.

## Context

The session dropped video until the next keyframe after a gap or a full decoder queue, while the
decoder kept a keyframe gate of its own and the window forwarded decode failures to whichever session
was current.
Frames the session dropped could carry parameter sets the decoder needed to restart, and the two
gates disagreed about when decoding could resume.

On input, collapsing queued pointer moves of equal buttons merged a press at one point with a drag
to another, so the target pressed where the pointer ended up.
Held keys were tracked when a report was queued rather than when it was sent, so a release could be
lost on a write error while the session went on.

## Decision

### Video recovery

- The session hands every complete access unit to the decoder.
  When frames were lost, on the network or because the decoder's queue was full, it marks the next
  unit it delivers as following a loss.
  It sends keyframe requests (PLI) when asked, at most every 300 ms.
- The decoder decides whether it can take a picture: after a loss or a failed decode it skips
  pictures until the next random-access picture, still taking in parameter sets, and asks its own
  session for a keyframe meanwhile.
  Every platform keeps the stream's parameter sets in the one store ADR 3 describes, a fixed slot
  per ID, and follows each picture's first slice to the chain of sets it uses.
  On Linux and Windows the decoder sends the hardware whole pictures only, and a picture goes behind
  its chain, in the same packet, whenever the decoder was not sent that chain last: after it
  opened, and after a set of the chain changed.
  FFmpeg's H.264 decoder refuses parameter sets on their own, and a picture sent without its whole
  chain can be taken without error and still decode to nothing.
  On macOS a loss closes the VideoToolbox session, and the next random-access picture opens one
  from its chain.
- The decoder thread decodes every queued unit, whatever an earlier one did.

### Input

- The session keeps one ordered, bounded HID queue, into which the app admits each report directly
  and from which the session's task hands them to SCTP; no other queue lies in between.
  A pointer move that keeps the buttons as they are replaces such a move at the end of the queue;
  presses, releases and every other report keep their place.
  A full queue means the device stopped taking input, and the session ends rather than grow it.
- What the target holds, which the session's task alone tracks, advances when SCTP takes a report.
  Closing the session replaces the queue with reports that release every key and button the target
  holds, and the app waits for that close before it stops.
  Firmware 0.5.12 also releases held keys and buttons itself when it ends a session, so a release
  lost in the close cannot leave input held.
- A write error on the HID or RPC channel ends the session.

### Calls and setup

- Each call owns its deadline, its unsent request and its reply; a call that expires before SCTP
  takes it is never sent, and a request larger than one message is refused when made.
- Data channels opened during a session leave room in SCTP for HID reports and calls.
- Each step of setting up a session, up to the HID handshake that makes input ready, gets its own
  deadline.

## Consequences

- A lost parameter set no longer keeps the decoder from restarting, and sets that arrive split
  across access units all reach a restarted decoder.
- A click lands where it was made, and closing the window releases what the target holds.

## References

- `crates/jetkvm-desktop-client/src/session/`, `crates/jetkvm-desktop-video/src/decode/store.rs`,
  `crates/jetkvm-desktop-video/src/decode/stream.rs`, `crates/jetkvm-desktop/src/pipeline.rs`.
