# 64. Scrolling goes over as it is

**Status:** proposed · **Date:** 2026-12-29

## Context

The report for the wheel that a JetKVM takes counts whole notches.
The viewer turned every scroll into them, also for OS Services, so a page there jumped by three lines at a
time, where it glides here ([#215](https://github.com/romnn/jetkvm-desktop-rs/issues/215)).

## Decision

- **OS Services gets the distance in parts of a notch,** 120 to one as Linux and Windows count, once it says
  `fineWheel` in `guestInput`.
  It is a report of the direct connection alone, of type `0x80`, with the distance up and to the right as two
  signed numbers of two bytes.
- **A pixel of a touchpad is 3 of these parts,** so 40 pixels are a notch, as before.
- **Whole wheel notches go through at once as notches and leave any remainder alone.**
  Applications on a Mac bring a wheel's notch in smoothly by themselves and follow a touchpad one to one, so
  OS Services has to tell the two apart there.
- **Each side keeps the fraction of a step it cannot send,** even when the direction changes.
  The viewer counts whole notches for a JetKVM, an older OS Services and X11.
  OS Services counts whole points on a Mac.
  On each axis the total distance scrolled, counting both directions, never exceeds the total input.
  The final position can be ahead or behind by less than one step.
  For example, 40 pixels forward and 39 back leave a JetKVM one notch forward until the last pixel back.
- **The momentum is that of the viewer's system,** passed on like any other scroll.
  Only this computer knows when a finger touches it again.
  Neither side makes up a momentum of its own.
- **The viewer sends scrolls in order as long as SCTP accepts them.**
  On a long-distance connection, many reports can be on their way before the first acknowledgement comes back.
  Waiting for it makes a steady scroll pause and jump.
  If SCTP refuses a write, the report stays at the front of the queue.
  Adjacent scrolls of the same kind add up in the queue as long as both axes fit in one report.
  A touchpad scrolls 120 times a second or more, and overflowing the queue of 256 reports ends the session.
  A Mac repeats the pointer position with each scroll.
  The viewer skips a repeated position only while a scroll waits, as a display that wakes needs the position again.
  A lone pointer move keeps its own pace ([ADR 17](0017-pointer-moves-go-out-at-most-60-a-second.md)
  and [ADR 42](0042-a-computer-gets-250-pointer-moves-a-second.md)).

## Other ways

- **The phases of a gesture,** that a finger came down, went up, or that the momentum began.
  A Mac knows them, and could let a page swing at its end.
  Whether its applications take them from a program is not known, and nothing else needs them.
- **Starting afresh when the direction turns,** as the viewer did.
  What was sent then no longer matches what was scrolled.
- **A wheel of `uinput` under X11,** beside the pointer of XTEST.
  X11 scrolls by less than a notch for an input device alone, which this would be.
  It needs the permission that only Wayland needs today, and a second device whose events can overtake the
  pointer's.

## Consequences

- A viewer on Linux has no momentum: libinput leaves it to each program.
- On Wayland a touchpad event can be queued at one screen scale and read at another.
  Moving the window from a 2× screen to a 1× screen at that instant doubles that event's distance.
- When the pointer moves to another window there while the momentum lasts, that window scrolls on, where a Mac
  would stay with the first one.
- None of this was tried with a real touchpad or a fine wheel yet, only with the events that they make.
