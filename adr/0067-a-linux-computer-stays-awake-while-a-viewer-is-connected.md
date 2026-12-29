# 67. A Linux computer stays awake while a viewer is connected

**Status:** proposed · **Date:** 2026-12-29

## Context

Someone watching a film or a long build can go hours without touching the keyboard or mouse.
Linux can then blank the screen, lock it or suspend the computer.
Once it sleeps, the viewer loses the connection
([os-services#149](https://github.com/romnn/os-services/issues/149)).

## Decision

**OS Services asks Linux to stay awake while a direct viewer uses the desktop.**
The viewer's session owns the requests.
A separate thread handles them so a slow desktop delays neither the network nor the first picture.

- Ask logind to inhibit idle actions.
  On KDE, PowerDevil passes that request on to the screen locker.
- Where needed, ask the running desktop services that control the screen and automatic suspension.
- On X11, suspend the X server's screen saver and display power timer.
- On sway, attach the idle inhibitor to a transparent pixel on the background layer.
  The surface takes no input.

## Other ways

- Simulating mouse movement would change what programs see as user input.
- Changing the user's settings could leave them changed after a crash.
- Blocking sleep itself would interfere with a user who asks for it.

## Consequences

- The user can still lock the screen or put the computer to sleep.
- When the viewer leaves, the files and connections holding the inhibitors close.
  The operating system closes them after a crash too.
- A desktop that honors none of these requests keeps its own idle behavior.
  The [sign-in screen](0045-the-sign-in-screen-of-a-linux-computer-comes-from-the-users-own-service.md)
  has no desktop session for these requests.
