# 63. A connection outlives the display

**Status:** proposed · **Date:** 2026-12-29

## Context

A monitor can go to sleep or disappear when a laptop leaves its dock.
An open shell, the clipboard and file transfers need no display, and a key can wake one.
A Mac used to end the direct connection if the display took more than five seconds to wake
([os-services#143](https://github.com/romnn/os-services/issues/143)).
How long it takes depends on the monitor.

## Decision

- **Keep the direct connection while the display is off or missing.**
  OS Services tells the viewer why there is no picture and waits 100 ms between attempts to reopen the capture.
  Video resumes when a display is available.
- **On a Mac, renew one declaration of user activity once a second** while the user's session has the screen.
  This includes the time when macOS lists no display, since a sleeping monitor can disappear from the list.
  Of the displays that are on, prefer the viewer's choice, then the main display
  ([ADR 65](0065-the-viewer-chooses-the-display.md)).
- **The connection, the ScreenCaptureKit stream and the capture have separate lifetimes.**
  A capture owns its encoder.
  Losing the display or changing its size retires the stream and discards its last picture.
  A blank or stopped frame also invalidates the picture and ends the capture, but the same stream can give
  the next picture.
  An idle display still shows its last picture.
- **A Mac can wait indefinitely for its first picture.**
  After a second without one, OS Services can report that it is still waiting.
  On Linux and Windows an open capture has ten seconds to deliver its first picture.
- **The stream delegate reports when a running stream ends and why.**
  A new stream can recover from a display change.
  If the user stops or refuses sharing, the connection ends.
  All streams for that viewer share the refusal, so even a late answer from a retired stream counts.
- **An encoder failure on a Mac can also leave the connection open without a picture.**
  If the viewer explicitly chose the display, OS Services tries another active display after ten seconds
  of consecutive failures at the same resolution.
  With an automatically selected display or no other active display, it keeps trying the same one.
  Lowering the resolution can then restore the picture.
- **While another user has the screen, OS Services withholds the picture and input.**
  On a Mac it releases held keys and buttons and ignores further input from the viewer.
  Windows also withholds the picture and input while locked or asking for permission on its secure desktop.

## Other ways

- A longer timeout still ends the connection for a monitor that wakes more slowly, or one that is unplugged.
- Starting a new stream whenever the capture ends can discard a stream just before its first picture.
- Reconnecting would lose an open shell and leave the viewer waiting for the same display.

## Consequences

- The viewer can still use the clipboard, transfer files and use an allowed shell without video.
- On a Mac, sound captured through ScreenCaptureKit needs a display too.
  OS Services retries when that capture fails.
- If the computer itself sleeps, it leaves the network and the connection still ends.
