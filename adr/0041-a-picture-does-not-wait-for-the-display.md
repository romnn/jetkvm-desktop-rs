# 41. A picture does not wait for the display

**Status:** proposed · **Date:** 2026-12-28

Supersedes that a picture is presented with `Mailbox` or `Fifo` ([ADR 5](0005-the-newest-frame-wins.md)).

## Context

A picture that is ready waits for the display's next refresh: with `Fifo`, which is all that X11 with an
NVIDIA card and macOS offer without tearing, and with `Mailbox` too.
At 60 Hz that is 8 ms on average, as long as decoding a picture of 3024x1964 takes on a GTX 1080.
`Fifo` also makes a draw wait for the one before it.

`Immediate` shows a picture at once, in the middle of a refresh if need be, so fast motion can show a tear.
Moonlight offers the same choice as V-Sync.

## Decision

- **The viewer presents with `Immediate` where the surface has it,** as the lowest latency comes first
  ([ADR 9](0009-latency-first-reliable-on-every-machine.md)), and else as before.
- **`tearing = false` in the settings file turns that off,** as a tear is a matter of taste.
  There is no command line option and no switch in the side window, since nobody changes it often.
- **The side window waits for the display,** as nothing in it is urgent.

## Consequences

- A desktop that composes its windows hides the tear and shows a picture at its own next refresh.
  In full screen, many pass the window straight to the display, and there the tear shows.
- The time after `present` returns is not in the latency that the side window shows, so the gain is not
  seen there.
