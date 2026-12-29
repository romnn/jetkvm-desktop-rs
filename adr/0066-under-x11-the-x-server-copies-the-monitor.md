# 66. Under X11, the X server copies the monitor

**Status:** proposed · **Date:** 2026-12-29

## Context

Under X11 several monitors can show parts of one large screen.
Reading the kernel framebuffer could show the wrong part and send a click to another monitor
([os-services#85](https://github.com/romnn/os-services/issues/85)).
Cropping the framebuffer still meant getting the pixels from the kernel and their position from the X server
at different times.

## Decision

- **Ask the X server to copy the rectangle that the output shows.**
  This holds for every graphics card, even with one monitor.
  The number of monitors can change between choosing a capture method and taking a picture.
- **Watch RandR changes before looking up the output.**
  The server processes requests in order, so its reply after the copy lets OS Services check for changes
  through the time of the copy.
  A change to the output can invalidate the copy.
  When the whole screen changes, OS Services checks the output and the mouse range again.
  A second change that leaves the range unknown during that lookup ends the capture.
- **Use the copied rectangle for the mouse.**
  After a layout change, direct input checks where the output is before accepting a click
  ([ADR 53](0053-a-click-is-for-the-picture-it-was-made-on.md)).
  The pointer arrives separately and can be drawn on the copy.
- **Keep the edges of the copy within the monitor.**
  When the X server enlarges an area, it repeats pixels.
  Blending at the edge could pick up a color from the next monitor.
- **On Intel and AMD, use EGL and OpenGL to read the shared pixmap with or without a pointer.**
  The service waits for the first conversion to finish before accepting the pipeline.
  If the card cannot read or convert the copy, the processor can read it instead.
  Without shared memory the X server sends the pixels in its reply.
- **For a JetKVM, keep the connector name when the output identifies it.**
  When several cards use the same connector number, only a unique matching EDID identifies the connector.
  Otherwise the service uses the X output name with an `x11-` prefix.

## Other ways

- Cropping the kernel framebuffer also requires knowing how the X server rotated or scaled the output.
- Comparing the layout before and after a copy misses a monitor that moves away and back in between.

## Consequences

- X11 desktop capture needs no capture helper or access to the framebuffer.
  The GPU path costs a copy into a pixmap.
  Wayland still uses the framebuffer.
- A rotated monitor appears upright.
  With RandR panning the whole area is scaled to the picture.
- While the X server does not have the screen, there is no picture from it.
  An X server that stops answering also stops the video until it answers or exits.
