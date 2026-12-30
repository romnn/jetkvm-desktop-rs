# 67. A computer stays awake while a viewer is connected

**Status:** accepted · **Date:** 2026-12-30

## Context

Someone watching a film or a long build can go hours without touching the keyboard or mouse.
The computer can then blank the screen, lock it or go to sleep.
Once it sleeps, the viewer loses the connection
([os-services#149](https://github.com/romnn/os-services/issues/149),
[os-services#249](https://github.com/romnn/os-services/issues/249)).

## Decision

**OS Services keeps the computer awake and its display on while a direct viewer uses the desktop.**
The request ends with the viewer.
`keep-awake = false` in the settings of OS Services leaves the computer to its own settings.

- **On Linux,** a separate thread asks, so a slow desktop delays neither the network nor the first picture.
  - Ask logind to inhibit idle actions.
    On KDE, PowerDevil passes that request on to the screen locker.
  - Where needed, ask the running desktop services that control the screen and automatic suspension.
  - On X11, suspend the X server's screen saver and display power timer.
  - On sway, attach the idle inhibitor to a transparent pixel on the background layer.
    The surface takes no input.
- **On a Mac,** the capture tells macOS once a second that a user is active, which also turns the display on.
  While another user has the screen, that user's settings count.
- **On Windows,** the thread of the capture asks for the system for as long as the viewer is connected, and for
  the display once the viewer may see it.
  A screen saver, and the lock that comes with it, still start.

**With `keep-awake = false`, a Mac and Windows turn the display on once for a viewer that connects.**
After that, the viewer's input does.
On a Mac, the events of a program do not turn a display on, so the input also tells macOS that a user is active.

## Other ways

- Simulating mouse movement would change what programs see as user input.
- Changing the user's settings could leave them changed after a crash.
- Blocking sleep itself would interfere with a user who asks for it.
- On Windows, a power request belongs to a handle instead of a thread, but it also stops the idle lock.

## Consequences

- The user can still lock the screen or put the computer to sleep.
- When the viewer leaves, the files, connections and handles holding the requests close.
  The operating system closes them after a crash too.
- A desktop that honors none of these requests keeps its own idle behavior.
  The [sign-in screen of Linux](0045-the-sign-in-screen-of-a-linux-computer-comes-from-the-users-own-service.md)
  has no desktop session for these requests.
