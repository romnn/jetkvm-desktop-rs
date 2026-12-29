# 62. In full screen, the keyboard belongs to the other computer

**Status:** accepted · **Date:** 2026-12-29

## The rule

**While the viewer is in full screen, every key goes to the other computer,** Super, Alt+Tab and Super+L included.
**Ctrl+Escape leads out,** and then the keyboard is this computer's again ([ADR 47](0047-full-screen-is-the-desktops-own.md)).
With **Send all keys** on, a window does the same while it has the focus.

One exception: the shortcuts that the user names in `keep-shortcuts` stay here and work here, such as the volume keys.
The other computer sees no part of them.
The list is empty until the user fills it, and the viewer keeps no shortcut of its own beside Ctrl+Escape.

## How

- **The viewer asks the desktop for the keyboard and sends each key as it is pressed.**
  It takes no part in locking this computer, watches no login service and lets go after no time.
- **X11:** it grabs the keyboard on winit's connection, which keeps keys in order with clicks.
  The X server ends the grab with the process.
  Moving the pointer out of the window gives the keyboard back, so that a second monitor stays usable.
  The desktop hears nothing of a key under the grab.
  So the viewer lets go of the keyboard, presses and releases a kept key anew and takes the keyboard back.
  A key that is held does its work once.
  It does so only for a shortcut that somebody asked the X server for, as a program that listens to every key has heard it
  already.
- **Wayland:** it asks with `keyboard-shortcuts-inhibit`.
  The desktop decides, and GNOME asks the user the first time.
- **macOS:** a monitor of the app's own events takes them before the menu bar does.
  The system keeps what it takes first: Lock Screen, Spotlight, Mission Control and screenshots.
- **Windows:** a keyboard hook takes them ([ADR 79](0079-windows-input-order.md)).
  Windows keeps the Windows key and Ctrl+Alt+Delete.
- **A question of the viewer, a broken connection and the loss of the focus** give the keyboard back too.

## What a key does on its way

- The first place that sees a shortcut decides where it goes, and the press owns its repeats and its release
  ([ADR 48](0048-one-computer-has-the-input-at-a-time.md)).
- A modifier that can begin a kept shortcut waits for the next key.
  Pressed and released alone, it goes over as a tap.
- Where the desktop did not give the keyboard, Super and Alt wait in the same way, as the desktop can take the next key
  without a word.
- Letters of a kept shortcut follow the layout here, and other keys their place.

## Consequences

- **Under X11, GNOME cannot lock this computer while a viewer holds the keyboard,** neither by itself after a while nor
  before it sleeps: its lock needs the keyboard too.
  The same is true of every program that takes the keyboard there.
  Ctrl+Escape, or the pointer on another monitor, gives it back.
- A Wayland desktop can refuse, or take its shortcuts back with one of its own.
- Under Wayland, a kept shortcut of the desktop does nothing in full screen, as no program can press a key for the desktop.
- A program that listens to all keys on both computers hears a shortcut twice, so such a one belongs in the list.
