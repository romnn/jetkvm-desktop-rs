# 40. Each picture says who draws the pointer

**Status:** proposed · **Date:** 2026-12-28

## Context

A pointer in the video lags behind the hand by the whole trip there and back.
Each click carries the position of the user's own mouse
([#191](https://github.com/romnn/jetkvm-desktop-rs/issues/191)).
Drawing that pointer over a picture that already has one shows two places to click.
The answer to a request to change who draws it can arrive on either side of the first changed picture.

## Decision

- **The viewer shows its own pointer over the video only when the picture on screen says the capture left it out.**
  In the message of [ADR 39](0039-the-computer-says-how-long-it-encodes.md), bit 15 of `first_x` is clear
  for such a picture and set when the capture includes the pointer.
  The capture sets it according to what it did for that picture, even if the request has since changed.
  The lower 15 bits still give the position.
  The bit comes from the access unit the decoder identifies for the picture that the viewer presents.
  A picture without a message or a known origin leaves the pointer to the sender.
  OS Services 1.0.0 and a JetKVM always leave the bit set or send no message.
- **The viewer never moves the user's pointer.**
  A click carries its current position even when the picture shows an earlier one.
  While another display takes over there, a click lands nowhere rather than beside it
  ([ADR 53](0053-a-click-is-for-the-picture-it-was-made-on.md)).
- **The viewer asks to draw the pointer with `guestPointerSet {"drawn": true}`.**
  OS Services reports its shape in `guestPointer` notifications.
  It sends `{"hidden": true}` for a hidden pointer, `{}` for an unknown shape, or
  `{"x": 5, "y": 7, "png": "…"}` with the tip in pixels of the picture.
  A sender that cannot leave the pointer out does not know the call.
- **A TV shares the video and has no pointer of its own.**
  Nor has [a recording](0092-a-recording-is-what-arrived.md).
  While one plays or records, the viewer asks for `{"drawn": false}`, and asks for `true` again when both are over.
  Neither the request nor its reply changes the pointer over a picture still on screen.
- **Each notification replaces the one before, with the whole image.**
  Images with numbers, sent once, would need a memory on both sides that agrees.
  Without them, an animated pointer costs about 0.6 to 2 Mbit/s while it shows, and any other one a few
  kilobytes when it changes.
  Only the newest one is sent, and only while nothing else waits.
- **A pointer that is hidden there is hidden here until the hand moves.**
  So a program there can never take away what the user aims with.
- **An unknown shape is the arrow.**
- **The shape has a pixel for each one of the display, also on a Retina display.**
  macOS counts in points, so it gets the image with all its pixels and how many of them make a point, anew
  whenever the window comes to another display.
  Without that number, it would draw the image twice as large there.
- **winit comes from the `jetkvm` branch of the fork `romnn/winit`,** which is winit 0.30.13 with fixes of our own.
  Under a Wayland compositor without the cursor-shape protocol, such as GNOME 46, winit drew the arrow in the
  size of the last shape, with its tip up to 58 pixels beside the place of the click.

## Consequences

- When the viewer draws the pointer, it follows the hand immediately.
  Its shape can arrive later, and a program or a second person moving the pointer there is not seen here.
- When the capture draws the pointer, both the viewer and the TV see it with the delay of the video.
