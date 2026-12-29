# 83. The focused Wayland window shares the clipboard

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 49](0049-one-clipboard-in-which-the-last-copy-counts.md) on which copy is shared.

## Context

GNOME has no Wayland data-control protocol.
Without Xwayland, the viewer's clipboard library cannot share text or paste into the viewer's own fields.
GNOME gives a drag to only one data device on the app's Wayland connection.

## Decision

- When data control and X11 are unavailable, use the data device that already receives file drops to receive clipboard offers for all viewer windows.
  Keep the existing desktop clipboard where it is available.
- Check the secret mark and read the text from the same offer.
  A paste into the viewer's own field may read marked text, and the field waits for it before accepting a following Enter.
  ADR 49 still governs what crosses the connection, including the protection for prompt text and the conditions for sending a marked copy.
- Distinguish an offer that arrives on focus from a copy made while focused.
  Returning to the viewer with the same local text leaves a newer remote copy in place.
  A reply from the other computer can only replace the local offer that was current when the request started.
- On focus loss, offer the remote text with the last keyboard serial.
  The compositor can ignore a write when focus moves to another app, so the next offer decides what the local clipboard holds.
  Switching to **Controls** first keeps focus within the app.

## Consequences

On GNOME without Xwayland, the viewer sees local copies only while one of its windows has focus.
OS Services has no focused window and still needs Xwayland on GNOME.
