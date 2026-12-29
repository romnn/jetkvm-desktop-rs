# 53. A click is for the picture that it was made on

**Status:** proposed · **Date:** 2026-12-29

## Context

A picture is on the user's screen some 50 to 100 ms after it was taken.
When another display takes over, as when a laptop leaves its dock, or when a display gets another place or size,
the user still sees the old picture for that long and may click on it
([os-services#133](https://github.com/romnn/os-services/issues/133)).
OS Services entered such a click on the new display, where nobody had aimed.

## Decision

- **A click counts only for the display whose picture it was made on, and only while that display is where it was
  for the picture.**
  What decides is the area of the desktop that the pointer lands in, not the size of the picture: two displays can
  be scaled to the same size, and the scale can change without it.
- **This is decided where the click is entered, and the desktop is asked right before.**
  A message from the capture would come too late for the clicks that wait already.
  So the capture tells nothing about its end, and an encoder that begins anew loses no click.
- **The position says which picture a report was made on.**
  Each picture names the positions of the mouse that reach its display, and the viewer spreads its pointer over
  these, version 1.0.0 too.
  In a direct connection, the pictures of one display in one place name a quarter of all positions, and those of
  the next one the next quarter.
  A quarter is 16,384 positions on each axis.
- **A capture ends when its display gets another place,** also on Linux, where the pictures of a scanout go on when
  another display is connected.
  Otherwise the viewer would go on with positions that no longer count.
- **A report that does not count just lets go of what it no longer holds.**
  It moves nothing, and keys are not touched.
  Nothing is held back until the viewer has caught up.
- **When there is no picture any more, what is held is let go at once.**
  A drag ends with a position of its own, and the pointer must not go there with the button down while nobody sees
  it.
  OS Services does this when its display goes dark, and the viewer when its picture goes.
  The viewer also ends a drag from an old picture before it sends a press on a new one.
- **OS Services turns the wheel only after the pointer has been moved onto the display.**
  Its reports name no position, and the pointer can still be on another display.
  The same holds for a press when the system refused the move before it.
- **A picture whose decoder does not say where it came from leaves the positions as they are,** those of the picture
  that was on screen before it.
  The viewer also takes it so when the decoder hands a picture out later than the ones after it.
  OS Services never sends pictures in another order than it shows them, as each would wait for a later one, so its
  first picture says where it came from.
  A click that does not fit is refused by OS Services.

## Other ways

- **Hold the presses back until the viewer says that it shows the new picture:** it needs a word that 1.0.0 does
  not know, and holds back presses that are right.
- **Ignore presses for a moment after each change:** no such time is right for every network.
- **End the connection at each change of the display:** it needs no positions, but the picture is gone for as long
  as a new connection takes.

## What is not known, and the limits

- **Version 1.0.0 takes all positions for a picture without its origin.**
  The mouse is wrong while such a picture is on screen.
  This needs a decoder that holds pictures back or loses their time stamps.
  VideoToolbox returns the picture of the unit that it was given, by the way it is called.
  FFmpeg hands the time stamp through, and holds back only what the stream asks for.
  1,137 pictures from VideoToolbox, NVENC and the software encoder on Windows asked for nothing, and each came out
  with its own origin, from FFmpeg's software decoders and from Vulkan.
  The encoders of AMD and Intel were not tried.
- **After four changes, the first quarter comes again.**
  A viewer whose picture stands still for so long can then click on a wrong display.
  For a manual choice, [ADR 65](0065-the-viewer-chooses-the-display.md) drops clicks until the viewer
  presents a picture for that choice.
- **A viewer counts a picture as seen once it has handed it to the desktop,** which can show it one refresh later.
- **What changes under the pointer without a change of the display,** such as a window that opens, is not known
  here, as with any remote desktop.
- A program that uses the mouse has to read the pictures too, as `examples/input.rs` and the check in `e2e/` do
  with `Message` of the client crate.
