# 5. A bounded pipeline in which the newest frame wins

**Status:** proposed, partly superseded by [ADR 10](0010-recovery-and-input-have-one-owner-each.md) and [ADR 41](0041-a-picture-does-not-wait-for-the-display.md) · **Date:** 2026-12-18

## Context

A remote desktop is interactive: a frame shown late is worse than a frame not shown.
Browsers smooth playback with a jitter buffer, which adds delay whenever frames arrive unevenly.
Any unbounded queue between the network and the screen, before or after the decoder, can make the picture fall behind and stay behind.

## Decision

- Between the session and the decoder sits a queue of a few encoded frames.
  The session never waits for it: when it is full, the session starts the recovery of [ADR 4](0004-str0m-carries-webrtc.md) and drops frames until the next keyframe.
- The decoder decodes every frame it receives, in order, because later frames reference earlier ones.
- Between the decoder and the render thread sits one slot.
  A new decoded frame replaces one that has not been drawn yet, and the render thread is woken once however many frames arrived.
- The render thread draws when a frame arrives, not on a timer.
  It acquires the surface texture first and only then takes the newest frame, so a stall in acquiring cannot age a frame already chosen.
- It presents with `Mailbox` when the surface supports it, and `Fifo` with the lowest frame latency otherwise.
- Nothing holds frames back to even out their timing.

## Consequences

- Motion can look less even on a lossy network than in the browser, in exchange for always showing the newest picture.
- The client counts received, decoded, drawn and dropped frames and the age of the frame on screen, so a drop or a backlog is visible.

## References

- `crates/jetkvm-desktop/src/pipeline.rs`.
