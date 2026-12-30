# 87. Send mouse movements while a program holds the pointer

**Status:** accepted · **Date:** 2026-12-30

## The rule

**When a program on the other computer catches the pointer, the viewer holds its own pointer in place, hides it, and sends raw mouse movements instead of positions.**
When the program lets go or the user presses Ctrl+Escape, all returns to normal.

## How

- **OS Services adds `"caught": true` beside `"hidden": true` in `guestPointer`** when a program hides and holds the pointer with no button held at the start (X11 via an unmapped-window grab probe at 10 Hz only while hidden; Windows via `GetCursorInfo` and `GetClipCursor`; macOS and Wayland never set it).
- **Direct input adds report `0x82`** (big-endian `i16` `dx`, `dy`, buttons), injected as relative motion (XTEST, uinput `REL_X`/`REL_Y`, `SendInput` without `MOUSEEVENTF_ABSOLUTE`, or macOS deltas); while `caught`, absolute reports (`0x03`) only release buttons.
- **The viewer holds the pointer** with `CursorGrabMode::Locked` (or `Confined` + recenter), hides it, reads `DeviceEvent::MouseMotion` only while held, and sums movements at the input cadence.
  It lets go on release, focus loss, disconnect, or Ctrl+Escape (captured on Windows even in a window while held), re-holding after Ctrl+Escape only on a new catch or a click into the picture.
- **An unsaved "Hold the mouse" switch** in **Settings → Window** covers macOS, Wayland, and programs that warp without grabbing; JetKVM is left out because its relative report format is not in our records.

## Consequences

- No counter, reply, speed setting or new shortcut is needed, and nothing runs while no pointer is hidden or held.
