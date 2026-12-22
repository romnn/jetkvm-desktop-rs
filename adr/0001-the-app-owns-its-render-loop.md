# 1. The app owns its render loop: winit, wgpu and egui rather than a UI framework

**Status:** proposed, partly superseded by [ADR 21](0021-a-viewer-and-a-side-window.md) · **Date:** 2026-12-18

## Context

The window is almost entirely one video picture: a remote screen, decoded on the GPU, drawn as fast as it arrives.
Everything else (connecting, settings, statistics, the guest terminal) is a small panel over it.
Latency matters more than polish: the time from a frame leaving the KVM to its pixels on screen is the product.

The candidates were:

- **GPUI and its fork gpui-ce.** The nicest widgets, but no general way to run our own shaders.
  Bringing in an external video frame works differently per platform: `surface()` takes a CoreVideo buffer on macOS only, gpui-ce's texture surfaces work on some renderers, and its Windows renderer cannot draw external textures at all.
  A video project that tried it ended up drawing the video outside GPUI.
- **iced.** Its `Shader` widget gives direct wgpu access on every platform, but iced schedules frames itself.
- **winit, wgpu and egui.** No framework between the decoder and the swap chain.

## Decision

The app creates the window with winit, renders with wgpu, and draws its panels with egui through `egui-winit` and `egui-wgpu`, not `eframe`.
The app decides when a frame is drawn: as soon as a decoded frame arrives, with the lowest-latency present mode the surface offers.
The video is drawn by our own shader, which also converts the decoder's YUV planes to RGB.

## Consequences

- The panels look plainer than GPUI's.
- Overlays, scaling filters and experimental codecs are more shaders in the same pass.
- The renderer does not depend on winit or egui (see [ADR 2](0002-only-the-app-crate-knows-the-ui-toolkit.md)), so it can later be hosted in iced's `Shader` widget or a gpui-ce texture surface if a richer UI is wanted.
- egui 0.38 pins wgpu 30 and winit 0.30, so those upgrade together with egui.

## References

- `crates/jetkvm-desktop` (the app), `crates/jetkvm-desktop-video/src/render.rs` (the video pass).
- GPUI external surfaces on Windows: <https://github.com/zed-industries/zed/discussions/64849>
- iced `Shader` widget: <https://docs.iced.rs/iced/widget/shader/index.html>
