# 2. Three crates, and only the app crate knows the window toolkit and the UI library

**Status:** proposed, extended by [ADR 23](0023-a-tv-plays-the-stream-with-moonlight.md) · **Date:** 2026-12-18

## Context

The protocol, the video pipeline and the user interface change for different reasons.
The protocol follows the JetKVM firmware, the video pipeline follows each platform's decoder and GPU API, and the user interface may be replaced entirely (see [ADR 1](0001-the-app-owns-its-render-loop.md)).
A test harness, a command-line tool or another front end should be able to drive a JetKVM without pulling in a window toolkit.

## Decision

The workspace has three crates:

| Crate | Owns | May not depend on |
|---|---|---|
| `jetkvm-desktop-client` | HTTP login, WebSocket signaling, the WebRTC session, JSON-RPC, the binary HID protocol, the OS Services channels | any graphics, window, UI or decoder crate |
| `jetkvm-desktop-video` | hardware decoding and the wgpu pass that draws a decoded frame | winit, egui |
| `jetkvm-desktop` | the window, input mapping, panels, and the threads that connect the other two | (nothing) |

`jetkvm-desktop-video` does not depend on `jetkvm-desktop-client` either: the app hands it encoded access units, so the decoder knows nothing about WebRTC.

`depfence check` enforces these boundaries in the lint workflow (`depfence.toml`).

## Consequences

- Mapping winit key codes to USB HID usages lives in the app, because it needs winit; the HID usages themselves are protocol and live in `jetkvm-desktop-client`.
- The wgpu device is created by the app, which owns the window and the surface, and is lent to the renderer.

## References

- `depfence.toml`, `crates/*/Cargo.toml`.
- depfence: <https://github.com/romnn/depfence>
