# 21. A viewer that shows only the picture, and a side window on a thread and device of its own

**Status:** proposed, partly superseded by [ADR 29](0029-opengl-where-there-is-no-vulkan.md) and [ADR 39](0039-the-computer-says-how-long-it-encodes.md), extended by [ADR 31](0031-the-microphone-is-on-for-one-session.md), [ADR 58](0058-the-side-window-is-read-at-a-glance.md) and [ADR 59](0059-the-drawing-of-the-way.md) · **Date:** 2026-12-22

Supersedes the part of [ADR 1](0001-the-app-owns-its-render-loop.md) that puts everything besides
the picture in a small panel over it.

## Context

One window held the target's screen and, over it, a panel with the connection, a few statistics, the
settings, the power controls and a terminal.
The panel hid part of the picture, and its lines of text made the stream's state hard to judge.

A second window for all of that shows it as graphs, which move all the time.
A window that animates may wait for its display: with `Fifo`, the only mode without tearing on macOS
and on X11 with an NVIDIA driver, acquiring its next image blocks for up to a refresh, and for a
second or longer while the window is covered.
On Linux, configuring or dropping a surface of the device shared with the decoder also holds the
decoder's queues while the whole device goes idle ([ADR 8](0008-vulkan-video-on-linux.md)).
On the thread or the device of the picture, each of these waits would delay the picture, which
[ADR 9](0009-latency-first-reliable-on-every-machine.md) rules out.

## Decision

- **The viewer is for the picture.**
  Without one, it says why and what helps, and it asks for the password where one is needed.
  A password that is half typed when a picture arrives is finished first, as the target would get the
  rest of it.
- **Nothing covers a picture that works for longer than it takes to read.**
  People work in that picture, so the viewer says only that something changed, such as that the JetKVM
  took over or that the target takes no mouse, in words that fade out by themselves and take no click.
  Another change while they show replaces them and takes its own time to read.
  What lasts is in the side window for as long as it does, with what helps.
  The button that opens the side window shows only while the pointer calls it.
  The HUD stays a debugging aid for developers behind `--hud`, and no menu and no setting offers it.
  A shell on the target opens in the user's own terminal, with `jetkvm-desktop machine terminal`.
- **The side window has a drawing thread, a `wgpu` device and an egui context of its own.**
  No wait of it reaches the viewer.
  It draws at most 70 frames a second by its own clock and presents with `Mailbox` where the surface
  supports it, as the viewer does.
  With `Fifo`, a covered window on Wayland waits for a refresh that never comes, and quitting waited
  with it.
- **The main thread owns every state the side window shows.**
  It hands the drawing thread a complete snapshot whenever something changed, about once a second
  otherwise, with the last 30 seconds of measurements in it.
  The drawing thread keeps only what is about drawing: the tab, the animations, and the numbers on
  their way from one value to the next.
- **One slot leads to the drawing thread**, with the newest snapshot and size, and the input since
  its last frame.
  Pointer moves collapse, and a frame ends with each press and release: `egui` decides what was
  clicked by where the pointer is at the end of a frame, so a click on _Cancel_ followed by a move
  could otherwise power the target off.
- **The main thread creates the window and its surface**, as macOS requires, and drops the window
  only after the drawing thread has let go of the surface.
  It never blocks on that thread: quitting closes the side window first, and ends the event loop
  once the thread has let go, or after two seconds.
- **The side window is closed and opened again, never hidden**, as Wayland cannot hide a window.
  There is one at a time, so one asked for while the last is still closing follows it.
  The View menu opens it on macOS; elsewhere the viewer offers it while the pointer is at the top
  edge, since every key belongs to the target.
- **The side window asks for the confirmation of a power action.**
  It answers with the question's ID, so an answer that comes late never reaches another question or
  session, and closing the window cancels.
  Only what is pressed once the question is on the screen can answer it.
- **The latency is what the client can measure:** half the ICE round trip and the arrival of a whole
  frame, as _Network_, then everything up to its submission for display, as _Decode_.
  Neither the firmware nor OS Services says how long capturing and encoding took, so the window does
  not claim to show the whole way.

## Consequences

- A second device costs some tens of megabytes, and both devices still share one GPU.
- Every session collects statistics once a second and follows the device's state over MQTT, not only
  with `--hud`.
- On macOS, `wgpu` asks AppKit on the drawing thread whether the window is covered, although AppKit
  wants such calls on the main thread.
  The window outlives its surface, so it is always there to answer.
- The side window lags the newest measurement by about two seconds, which its smooth curves need.

## References

- `crates/jetkvm-desktop/src/side/`, `crates/jetkvm-desktop/src/prompts.rs`,
  `crates/jetkvm-desktop/src/notices.rs`, `crates/jetkvm-desktop/src/measure.rs`.
