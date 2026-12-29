# 59. The drawing of the way says who works, which way is in use and what is wrong

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 21](0021-a-viewer-and-a-side-window.md).

## Context

A latency is easier to understand with the way that the picture took: straight or through a JetKVM, in the local
network, over Tailscale or through one of its relays.
That way also changes by itself ([ADR 26](0026-one-way-to-the-target-is-in-use.md)).
So a small drawing stands between the large number and the bar
([#194](https://github.com/romnn/jetkvm-desktop-rs/issues/194)).
Its colors and lines each have one meaning, which the code does not explain.

## Decision

- **The other computer is on the left and this one on the right,** as the picture goes from there to here.
  A JetKVM stands between them only while the picture goes through it, and below the line while it stands by.
  Each state has a layout of its own, so without a JetKVM there is no hole where it would be, and what changes
  moves from one to the next.
- **The color of a device says what it does:** that of _Encode_ in the bar on the one that encodes, and that of
  _Decode_ on the one that decodes.
  One that does neither is black in light and white in dark.
- **The color of a line says only how it is doing.**
  Black or white is well, and also a network that is slow while one can still work
  ([ADR 58](0058-the-side-window-is-read-at-a-glance.md)).
  A line never has the color of a part of the latency.
- **On both, gray is cut off and red is trouble.**
- **The thick line is the way in use, and a thin one stands by.**
- **Tailscale and the local network differ by the word on the line alone,** with what Tailscale says of its way:
  `local`, `internet` or `relay`.
  Only a relay has a mark, a point on the line, as there really is another station.
- **The cable to a JetKVM says HDMI or USB,** as that is who encodes: the JetKVM, or OS Services on the computer.
- **The drawing shows what is known now.**
  A word that would be a guess, or was true of the connection before, is left out.
- **The devices are small outlines, and the lines end at them.**
  Their names stand below, and nothing pops up on hover
  ([ADR 58](0058-the-side-window-is-read-at-a-glance.md)).

## What was left out

- **A line that glows for Tailscale.**
  It looks bad in light, and nobody knows what it means.
- **A double line for Tailscale.**
  There is one connection, which is encrypted, and not two.
- **A lock.**
  The picture, the sound and the input are encrypted on every way.
  A sign that is always there says nothing, and one for Tailscale alone would be wrong about the others.
- **Yellow on the way to red for a slower network.**
  It was the color of the encoder.
- **Devices in black and white too.**
  HDMI and USB would then differ by a word only.
- **Something that flows along the line.**
  The traffic goes both ways.

## Consequences

- The network line is red while the latency verdict is bad and names the network
  ([ADR 58](0058-the-side-window-is-read-at-a-glance.md)).
  Three consecutive readings of total latency over 100 ms make it bad.
  It stays bad until the last three readings average 85 ms or less.
  The line also loses its red when another part takes the network's place.
- The viewer asks `tailscale status` for the way, while the metrics are visible: every 30 seconds, and every 5
  through a relay, as that often gives way to a direct one.
  Until an answer is there, the line has no word.

## References

- `color_of` in `crates/jetkvm-desktop/src/side/diagram.rs`, `crates/jetkvm-desktop/src/side/path.rs`,
  `crates/jetkvm-desktop/src/network.rs`
