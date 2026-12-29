# 62. Send desktop shortcuts to the other computer and lock this one here

**Status:** partly superseded by [ADR 76](0076-wayland-shortcuts-require-a-confirmed-lock.md) · **Date:** 2026-12-29

Supersedes [ADR 46](0046-a-key-goes-to-one-computer.md).

## Context

A tap on Super should open the overview on the other computer.
Alt+Tab should switch its windows.
The desktop normally takes these keys before the viewer hears them.
On X11, taking them away from the desktop can also prevent GNOME from locking the screen.

## Decision

The viewer asks for desktop shortcuts in full screen and, with **Send all keys** on, in a window too.
The request lasts while the picture has focus and takes input.
A question, a broken connection or leaving the computer gives the keyboard back.
The pointer stays free.
Ctrl+Escape leaves full screen without changing the window setting ([ADR 47](0047-full-screen-is-the-desktops-own.md)).

### Linux

The window gets the keys in the same order as clicks.
While the desktop gives the viewer its shortcuts, the viewer sends a lone Super press and release
together on release.
Waiting lets the viewer keep both keys of Super+L here and ask logind to lock this session.
It does that whenever Super+L reaches the viewer, even in a plain window.
The desktop's effective modifiers decide whether this is Super+L, including remapped and latched keys.
The other computer still gets physical key positions.
Even a key the viewer cannot send rules out a lone Super tap.

A successful request only means that logind sent a signal.
The three seconds for confirmation through `LockedHint` include connecting to the bus and finding the session.
If the request fails or times out, the viewer warns the user below any question or missing picture.

**X11** grabs the keyboard on winit's connection.
The X server releases it when the process ends.
The viewer also releases it when the pointer leaves the window, so the desktop menu can open,
and after 50 seconds without input, before GNOME's usual shortest idle interval of one minute.

GNOME needs the keyboard to lock and can give up if another program has it.
Super+L releases the grab before requesting the lock.
For `loginctl lock-session` and sleep the viewer listens for logind's Lock and PrepareForSleep signals.
If it held the keyboard it releases it and asks for the lock again, since GNOME may already have tried.
A [delay inhibitor](https://systemd.io/INHIBITOR_LOCKS/) gives the desktop up to three seconds to
report the lock before the viewer lets the computer sleep.
The grab requires both subscriptions and the delay.
Losing either subscription or the logind service releases the grab.
The viewer can grab again once it has both subscriptions and a fresh delay, including after waking up.

**This computer can stay unlocked on X11** if the viewer hangs, if automatic locking is set to
less than 50 seconds, or if a program calls GNOME's lock directly.
That call can bypass logind entirely.
We accept these limits to let people use desktop shortcuts on the other computer.

**Wayland** uses `keyboard-shortcuts-inhibit` for the focused surface.
The compositor can ask permission, refuse, reserve shortcuts or take them back with its own shortcut.
[ADR 77](0077-wayland-can-deliver-super-without-inhibition.md) covers a Super tap before inhibition.
The desktop still handles its own lock and sleep.

[ADR 76](0076-wayland-shortcuts-require-a-confirmed-lock.md) replaces the Sway exclusion.
On every Wayland desktop the viewer first needs confirmation that it can lock this computer through logind.

### Windows

Windows keeps the Windows key and its shortcuts, including Windows+L, and Ctrl+Alt+Delete.
A keyboard hook on its own thread takes new presses for the viewer and passes local shortcuts through.
Windows delivers modifiers and mouse input.
[ADR 79](0079-windows-input-order.md) describes how captured keys keep their place among those events.
Windows can remove a slow hook.

### macOS

A local event monitor leaves Lock Screen and listed shortcuts to the menu bar.
If the list includes a Command shortcut, the viewer also leaves switching and hiding apps enabled.
The system can take Spotlight, Mission Control and screenshots before the viewer hears them.
Command and Control still trade places by default on the way to the other computer.

### Which keys the viewer sends

The first place that sees a shortcut decides where it goes.
That is the hook or the monitor while capturing, and the window otherwise.
The press owns its repeats and release across changes of capture, focus and session
([ADR 48](0048-one-computer-has-the-input-at-a-time.md)).

`keep-shortcuts` applies in either window size.
Letters follow the local layout and other keys go by position, with exactly the listed modifiers.
The viewer holds back Alt, Super and modifiers that can start a listed shortcut.
Outside capture a release alone cannot distinguish a tap from a shortcut the desktop took.
The next remote key, click or scroll gets the waiting modifiers in press order.
Before a modifier change would complete a local shortcut on the target, the viewer releases the key
that would complete it.

Keeping a shortcut here prevents sending it.
A grab or inhibitor can still keep the desktop from acting on it.
Programs that listen independently can hear it even during capture.
If such a program runs on both computers, its shortcut belongs in the list.
