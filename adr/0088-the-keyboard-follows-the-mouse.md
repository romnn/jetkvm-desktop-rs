# 88. The keyboard follows the mouse between two full-screen viewers

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 48](0048-one-computer-has-the-input-at-a-time.md) and amends the X11 pointer rule in
[ADR 62](0062-the-desktop-keeps-control-of-locking.md).

## Context

A viewer on each monitor means two processes.
The desktop can refuse to focus the window under the pointer, and changing native focus releases
keys that the user is still holding.

## Decision

The viewer with native focus keeps responsibility for desktop shortcuts and locking.
When both viewers are in full screen, take input and allow `follow-mouse`, the other viewer can
ask for the keyboard when the pointer is over it, including when a reconnect restores input.
The focused viewer grants it once the pointer has left and the last mouse button is up.
On X11 the pointer over that second viewer counts for the keyboard grab too.
The idle, lock and sleep rules still apply.

Only a new press follows the pointer.
The focused viewer records which presses it passed on and sends their releases along the same
connection, even after the pointer returns.
The receiving viewer applies its own shortcut list and paste rules.
Mouse buttons stay with the window that received them.
Touch input does not move the keyboard by itself: a touch in progress neither claims nor hands over
the keyboard, and touch-emulated pointer entry on X11 does not ask for the keyboard until a real
mouse event arrives.
Tapping the other viewer clicks its picture and leaves native focus to the desktop: if the desktop
focuses that viewer and the mouse pointer is no longer over the first one, the tapped viewer takes
the keyboard; if the mouse pointer stays on the first viewer, `follow-mouse` keeps the keyboard
with the mouse.
Focus loss and session changes end a touch in progress as usual.
[Clipboard sharing](0049-one-clipboard-in-which-the-last-copy-counts.md) and the keyboard
indicator in Controls follow the grant, except on GNOME without Xwayland where the clipboard
stays with native focus ([ADR 83](0083-the-focused-wayland-window-shares-the-clipboard.md)).
The departing viewer acknowledges its final clipboard read after publishing any newer text locally.
A paste shortcut pins the local copy immediately and waits for that acknowledgment within its existing deadline.
Only plain text matching the acknowledged publication can replace the pinned copy.
An interrupted clipboard read ends the wait, resumes sharing and refuses one paste.

The focused viewer publishes a loopback port and two fresh random values in a private file for
this user and desktop.
Each viewer checks the other value before accepting input.
This trusts processes with access to the user's private files.
The connection carries key events and changes of ownership, never clipboard contents.
On native focus loss, the sender marks the end of the forwarded stream after its queued strokes.
The receiver revokes the grant at the end of the stream, even if a clipboard acknowledgment is still due.
Only a receiver with native focus and evidence of the keys still held takes over their presses.
Native keys that arrive first wait for the remaining forwarded events, within a deadline and a bounded queue.
Leaving full screen, asking a question or ending the session closes the connection.
The receiver releases outstanding keys on disconnect if it did not complete the transition to native input.
The origin of a press discards any releases it can no longer forward.
