# 40. The pointer of the user's own desktop is the only one

**Status:** proposed · **Date:** 2026-12-28

## Context

OS Services draws the pointer into the picture, so it comes a whole way there and back after the hand,
and the arrow of the user's own desktop is over it.
Only that arrow says where a click lands, as each click carries its position
([#191](https://github.com/romnn/jetkvm-desktop-rs/issues/191)).

## Decision

- **There is one pointer on the screen, and it is always where a click made now lands.**
  It is the one of the user's own desktop.
  Nothing ever moves it, whatever moves the pointer of the other computer.
  While another display takes over there, a click lands nowhere rather than beside it
  ([ADR 53](0053-a-click-is-for-the-picture-it-was-made-on.md)).
- **The viewer asks, with the call `guestPointerSet {"drawn": true}`.**
  OS Services leaves the pointer out of the picture then, and says what it looks like in `guestPointer`
  notifications: `{"hidden": true}`, `{}` for a shape that it does not know, or
  `{"x": 5, "y": 7, "png": "…"}` with the pixel that points, in the pixels of the picture.
  An OS Services that cannot do this does not know the call, and everything stays as it was.
  So neither side has to name a version or an ability.
- **It is a call and not a part of the offer, because a TV can join later.**
  A TV shows the same picture and has no pointer of its own, so the viewer asks for the pointer back while
  one plays, which interrupts nothing.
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
- **Nothing confirms from which picture on the pointer is gone.**
  While the capture or a TV changes that, the late pointer can show for a fraction of a second under the true
  one, as version 1.0.0 shows it all the time.
  A click lands under the true one throughout.

## Consequences

- The pointer is as fast as on the user's own desktop.
  Its shape comes as late as a picture.
- What moves the pointer there, such as a program or a second person, is not seen here.
- OS Services can do this on a Mac so far.
  Elsewhere the pointer stays in the picture.
