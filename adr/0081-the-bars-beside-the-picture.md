# 81. The bars beside the picture in full screen

**Status:** proposed, partly superseded by [ADR 82](0082-the-bars-travel-with-the-picture.md) and [ADR 86](0086-the-full-screen-bars-can-go-beside-the-camera.md) · **Date:** 2026-12-29

Extends [ADR 47](0047-full-screen-is-the-desktops-own.md) and [ADR 58](0058-the-side-window-is-read-at-a-glance.md).

## Context

In full screen the side window can be behind the picture.
When the two screens have different shapes there is room to say how the connection is without covering any of the other computer.

## Decision

- Use the space below the picture, or at its right, except that Terminal stands at the left.
  Leave the top free for the camera and the desktop's controls.
  A bar needs 28 points below the picture or 96 points beside it.
  The viewer measures from the same rectangle that draws the video.
- Show the way out there for five seconds, then the theme the user chose.
  Quiet is the default.
  In a bar at the side, Path uses three short strokes with the time beside each.
  Moving the pointer over either bar makes the words brighter, and dragging past the picture does nothing.
- Take the numbers and the verdict from the same history as the side window.
  The bars work with that window closed too.
- Prepare the changed text and shapes away from the thread that presents pictures.
  A single job records the draw into a texture just large enough for them.
  The viewer submits that work with its next picture and reuses the texture until something changes.
  A still picture gets a redraw for the change.

## Consequences

The bars can catch up a picture later.
A resize or a change of computer can leave them black until they do.
