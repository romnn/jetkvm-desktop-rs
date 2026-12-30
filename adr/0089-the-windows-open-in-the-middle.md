# 89. The windows open in the middle, at a size to work in

**Status:** accepted · **Date:** 2026-12-30

Extends [ADR 21](0021-a-viewer-and-a-side-window.md) with the size and the place of its windows.

## Context

Whoever opens a window without a size or a place gets those of the system or of winit.
Under X11 that is 800 by 600 pixels, which is a quarter of the area on a screen scaled to 200 %, in the top left
corner.

## Decision

- **The viewer opens at 1600 by 900 points,** which is large enough to work in, and about as high as the side
  window.
- **It is smaller where the two windows would take more than four fifths of the screen's width or height.**
  So the desktop stays visible around them.
  The side window gets lower for the same reason.
  Where less than 640 points would be left for the viewer, as on a screen turned upright, it takes the width of both.
- **The viewer and the side window are in the middle of the main screen as a pair,** and the list of computers is
  in the middle too.
- **A window that is open keeps its size and place** when the user goes to another computer.
  The height still follows the shape of the picture.
- **Everything is reckoned in points.**
  Two screens can differ in how many pixels one has, and a window is created before it is on its screen.
- **On Wayland, the viewer opens at 1024 by 576 points, and the desktop decides where.**
  A program cannot place a window there, and does not learn which screen it will be on.
  The scale that it is told is rounded up, so at 125 % the screen would seem much smaller than it is.

## What was left out

- **The size of the other computer's screen.**
  It is known only once the first picture is there, and is often larger than this screen.
- **The size and place of the last time.**
  Whoever wants all of the screen has full screen.
- **The screen where the last window was.**
  It would have to be handed from one window to the next, for the few seconds between the list and the viewer.

## References

- `crates/jetkvm-desktop/src/placement.rs`
