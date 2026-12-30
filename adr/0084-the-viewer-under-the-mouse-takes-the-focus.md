# 84. The viewer under the mouse takes the focus

**Status:** accepted · **Date:** 2026-12-30

## The rule

**Between two viewers in full screen, the one under the mouse has the keyboard, as if one had clicked into it.**
Two monitors with a computer on each then feel like one computer with two displays.

## How

- **The focused viewer in full screen gives away the right to take focus as soon as the pointer leaves its window, and the full-screen viewer the pointer enters takes it.**
  Nobody asks and nobody answers: there is no socket, pipe, listener or background task.
  Leaving toward another program gives that right away briefly too, which is harmless because only another full-screen viewer acts on pointer entry and the desktop revokes or ignores the grant as soon as another window has input or focus.
- **Only the right to take the focus moves.**
  Keyboard, shortcuts, clipboard and the release of held keys already follow the focus, so no key, clipboard or state crosses between viewers.
- **A drag stays where it began.**
  The desktop keeps pointer events with the window while a button is held, and the focused viewer yields no focus while a button is held.
- **A touch is no pointer** and moves nothing.
- **`follow-mouse = false`** turns off both yielding and taking focus.
- **A viewer whose desktop lacks the protocol does nothing,** so a click moves focus as before.

## On each system

- **X11:** the active window, its class and its full-screen state say whether it is another viewer in full screen, and the window manager is asked to activate ours when the pointer moves onto the picture.
- **Wayland:** on leaving, the focused viewer creates an `xdg_activation_v1` token with its latest keyboard serial and its own surface, and writes it by atomic rename into one user-only file in `$XDG_RUNTIME_DIR/jetkvm-desktop/`.
  If it loses focus, leaves full screen, gets the pointer back, or closes while that token is still there, it removes the file.
  On entering, the other viewer checks that file for up to 250 ms through `App::wake_at()`, removes it, and activates its own surface if the file is younger than one second.
  Without `xdg_activation_v1`, nothing happens.
- **macOS 14 and newer:** on leaving, the focused viewer calls `yieldActivationToApplication:` for each other running application with the same executable; on entering, while another viewer is frontmost, the other viewer calls `activate` and makes its viewer window key (retrying for up to 250 ms if the leave arrives slightly later).
  On older macOS nothing happens.
  Not yet tried on a Mac.
- **Windows:** on leaving, the focused viewer calls `AllowSetForegroundWindow(ASFW_ANY)`; on entering, only when the foreground window belongs to another full-screen viewer process does the other viewer call `SetForegroundWindow` directly for its own window without winit's synthetic Alt press (retrying for up to 250 ms if the leave arrives slightly later).
  Not yet tried on Windows.

## Consequences

- A key that is held while the mouse moves over is let go on the first computer.
- No extra desktop or accessibility permission is needed on any system.
