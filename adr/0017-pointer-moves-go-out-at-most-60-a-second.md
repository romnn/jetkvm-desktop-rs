# 17. Pointer moves go out at most 60 a second

**Status:** proposed, partly superseded by [ADR 42](0042-a-computer-gets-250-pointer-moves-a-second.md) · **Date:** 2026-12-20

Extends the input decisions of [ADR 10](0010-recovery-and-input-have-one-owner-each.md).

## Context

The window sends one absolute pointer report per cursor event, about 110 a second during a fast
sweep on a Mac.
The session's queue merges a move only with one that SCTP has not taken yet, and SCTP took every
report at once, so every move reached the device.

Firmware 0.5.12 puts every report into a FIFO of 256 in front of a synchronous USB HID write and
never merges them (`webrtc.go`, `hidrpc.go`, `internal/usbgadget/hid_mouse_absolute.go`).
When the reports come faster than the device writes them, they wait there and the target's cursor
replays every move late, for longer the longer the pointer moves.
Over the device's own Tailscale connection it wrote about 43 a second, and ten seconds of circles
left five seconds and more of replay.

## Decision

- A pointer move that is the only report waiting goes out no sooner than 1/60 s after the last
  pointer report, and the moves that come meanwhile replace it as before, so the newest position
  goes out.
- A move with any report behind it goes at once, in order, so a press, a release or a key is never
  held back and a click lands where it was made.
- The session's task wakes when the waiting move is due.

## Consequences

- A move reaches the device up to 17 ms later, no more often than the stream's 60 frames show
  positions.
- A key, wheel or button report behind a waiting move sends it at once, so while keys are held,
  whose keep-alive goes every 50 ms, moves can go out more often.
- On a device that writes fewer than 60 reports a second, as over its own Tailscale connection, the
  replay still grows, though far more slowly: ten seconds of circles left about three seconds.
  Lowering the OS Services video to 2.5 Mbit/s at 30 fps, which left the device enough time for
  input, removed it over a remote Tailscale connection.

## References

- `crates/jetkvm-desktop-client/src/session/input.rs`.
- Firmware: <https://github.com/jetkvm/kvm/blob/release/0.5.12/webrtc.go>,
  <https://github.com/jetkvm/kvm/blob/release/0.5.12/internal/usbgadget/hid_mouse_absolute.go>.
