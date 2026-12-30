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
  So the desktop stays visible around them, and neither covers a panel or a dock.
  The side window gets lower for the same reason.
- **The viewer and the side window are in the middle as a pair.**
  The place beside the viewer stays free if the side window is closed, as it can be opened later.
- **The list of computers is in the middle too.**
- **The next window opens on the screen where the last one was,** and the first one on the main screen.
- **A window that is open keeps its size and place** when the user goes to another computer.
  The height still follows the shape of the picture.

On Wayland, only the desktop can place a window, so there it is the size alone.

## What was left out

- **The size of the other computer's screen.**
  It is known only once the first picture is there, and is often larger than this screen.
- **The size and place of the last time.**
  Whoever wants all of the screen has full screen.

## References

- `crates/jetkvm-desktop/src/placement.rs`
