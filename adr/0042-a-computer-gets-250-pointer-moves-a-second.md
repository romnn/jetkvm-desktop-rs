# 42. A computer gets 250 pointer moves a second

**Status:** proposed · **Date:** 2026-12-28

Supersedes, for a direct connection, that pointer moves go out at most 60 a second
([ADR 17](0017-pointer-moves-go-out-at-most-60-a-second.md)).

## Context

That limit is there for a JetKVM, whose firmware writes each report to USB in order.
OS Services enters a move into the desktop as it arrives, without such a queue behind it.
At 60 a second, the position that a picture shows is 8 ms old on average before its way there begins, which
is a sixth of the time from the hand to the picture.

## Decision

- **To a computer, a move goes out no sooner than 4 ms after the last pointer report.**
  The position is then 2 ms old on average.
- **To a JetKVM, the limit stays,** also with OS Services behind it, as the moves go through its USB.
- **There is a limit at all,** as a mouse can report 1000 times a second, and each report is a packet and an
  event on the desktop there.

## Consequences

- What follows the mouse on the other computer, such as a window that is dragged, is some 6 ms closer to the
  hand.
- A desktop that took longer than 4 ms to take a move would fall behind while the mouse moves.
