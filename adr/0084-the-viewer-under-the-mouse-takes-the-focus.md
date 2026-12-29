# 84. The viewer under the mouse takes the focus

**Status:** accepted · **Date:** 2026-12-29

## The rule

**Between two viewers in full screen, the one under the mouse has the keyboard, as if one had clicked into it.**
Two monitors with a computer on each then feel like one computer with two displays.

## How

- **A viewer in full screen takes the focus when the pointer comes onto its picture,** if the window that has it belongs to another viewer in full screen.
  To every other window a click decides, as on any desktop.
- **It asks its desktop for that, as a click would lead to, and does nothing else.**
  Keyboard, shortcuts, clipboard and the release of held keys already follow the focus, so there is nothing to hand over and the two viewers do not talk to each other.
- **A drag stays where it began,** as the desktop sends the pointer to that window until the button is up.
- **A touch is no pointer** and moves nothing.
- **`follow-mouse = false`** turns it off.

## On each system

- **X11:** the active window, its class and its full-screen state say whether it is another viewer in full screen, and the window manager is asked to activate ours.
- **macOS, Wayland and Windows:** only the viewer that has the focus can let another one take it, which they do not do yet, so a click moves it.

## Consequences

- A key that is held while the mouse moves over is let go on the first computer.
