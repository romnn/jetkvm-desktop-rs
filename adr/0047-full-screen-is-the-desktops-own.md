# 47. Full screen is the desktop's own, and the viewer only asks for it

**Status:** proposed · **Date:** 2026-12-29

Adds to what [ADR 21](0021-a-viewer-and-a-side-window.md) says of the viewer, the side window and the top edge.

## Context

A maximized window leaves the bar with the clock and the dock, so the other computer never feels like the one in
front of you ([#185](https://github.com/romnn/jetkvm-desktop-rs/issues/185)).
A desktop has a full screen of its own that covers these too, and often its own ways into it: the green button of a
Mac, a key of the window manager, an entry in the window's menu.

## Decision

- **The viewer asks the desktop for its full screen,** and is no window of its own over everything.
  On macOS that is the native one with its own space, on X11 `_NET_WM_STATE_FULLSCREEN`, on Wayland
  `xdg_toplevel.set_fullscreen`, and on Windows a window as large as the monitor, which covers the taskbar.
  The display keeps its mode.
- **The desktop decides whether the window is full, and the window is asked each time.**
  So the desktop's own ways in and out count like the viewer's buttons.
  What the viewer saw last serves only to notice a change.
  winit gives back on X11 what was asked for last.
  The fork `romnn/winit` reads the property that the window manager sets instead, and sends every request, as
  what the property said last can be outdated.
- **It fills the monitor that the window is on,** and the window comes back to its place and size.
  Both are left to the window manager: winit moved the window on X11 by itself, and then the way back
  that the desktop has led to another place.
- **A button leads in and out,** at two places on Linux and Windows: beside the computer's name at the top of the side
  window, and at the top edge of the viewer, where the pointer calls it.
  No shortcut leads in, as the other computer could not have that any more.
  A Mac has its green button and the **View** menu, which come at the top edge in full screen too, so the viewer adds
  nothing there.
  The menu leaves Control+Command+F for the other computer.
- **Ctrl+Escape only leaves full screen.**
  This uses the physical Control key even on a Mac, where Command usually sends Control.
  The viewer releases any Control it sent to the other computer.
  Neither that computer nor a prompt sees the press, repeats or release of Escape.
- **Nothing stays over the picture.**
  As it begins, words that fade say where the way out is.
- **A button of the mouse that is held on the other computer is released there as the change comes,** at the
  place where it was last, as the window goes from under the pointer.
- **The side window stays open beneath,** also when it is set to be on top.
  Closing it would turn the microphone off ([ADR 31](0031-the-microphone-is-on-for-one-session.md)), and on another
  monitor it is of use.
  **Controls** brings it to the front, at the top edge or in the **View** menu of a Mac, where it no longer closes
  the window.
  Under Wayland a window comes to the front only for a click of the user, so the fork of winit hands the
  desktop the one in the viewer.

## Alternatives

- **A window without a frame over all others** would cover the picture's screen too, but every desktop treats it
  differently: a panel can stay above it, and a Mac's menu bar does not come.
- **An exclusive mode of the display** can change its resolution and takes seconds to begin and end.
- **F11**, as in a browser, is a key that programs on the other computer use.

## Consequences

- Under Wayland, the desktop can refuse to bring a window to the front.
  GNOME 46 does it for both buttons.
  Sway never puts a window over one in full screen, so there the user has to leave that for the side window.
- On a Mac, the side window belongs to the desktop that it was opened on, and **Controls** is expected to lead
  there.
  Nobody has tried that, nor full screen on Windows.
- Windows may take Ctrl+Escape for the Start menu before any window sees it.
  This is unverified. [#207](https://github.com/romnn/jetkvm-desktop-rs/issues/207) removes this limit.
- A window manager for X11 that does not know full screen ignores the button.
- In one of about thirty changes tried on GNOME with X11, the window stayed full after the desktop's shortcut, and
  the desktop said so too.
  It was probably a key that a very busy computer missed, but nobody has shown that.

## References

- `crates/jetkvm-desktop/src/app.rs`, `crates/jetkvm-desktop/src/prompts.rs`,
  `crates/jetkvm-desktop/src/side/computers.rs`.
