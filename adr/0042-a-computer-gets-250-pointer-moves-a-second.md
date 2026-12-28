# 42. A computer gets 250 pointer moves a second

**Status:** proposed · **Date:** 2026-12-28

Supersedes, for a direct connection, that pointer moves go out at most 60 a second
([ADR 17](0017-pointer-moves-go-out-at-most-60-a-second.md)).

## Context

That limit is there for a JetKVM, whose firmware writes each report to USB in order.
OS Services enters a move into the desktop as it arrives, and since the version after 1.0.0 only the newest
of those that wait for a slow desktop
([os-services#137](https://github.com/romnn/os-services/pull/137)).
At 60 a second, a position waits here for up to 16.7 ms while the mouse moves.

## Decision

- **To a computer, a move that waits alone goes out no sooner than 4 ms after the last pointer report.**
- **To a JetKVM, the limit stays,** also with OS Services behind it, as the moves go through its USB.
- **There is a limit at all,** as a mouse can report 1000 times a second, and each report is work for the
  desktop there.

## Consequences

- What follows the mouse on the other computer, such as a window that is dragged, is closer to the hand.
- OS Services 1.0.0 enters every move, so behind it a desktop that takes longer than 4 ms for one falls behind
  while the mouse moves.
