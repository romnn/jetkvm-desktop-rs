# 76. Wayland shortcuts require a confirmed local lock

**Status:** partly superseded by [ADR 77](0077-wayland-can-deliver-super-without-inhibition.md) · **Date:** 2026-12-29

Supersedes the Wayland eligibility rule in [ADR 62](0062-the-desktop-keeps-control-of-locking.md).

## Context

Inhibiting shortcuts can silence the only binding that starts the screen locker.
A desktop can run a locker directly on Super+L without listening for logind's Lock signal.
This depends on the user's configuration on Sway and other compositors.
Excluding Sway also loses a tap on Super on systems that do handle the signal.

## Decision

The viewer requests inhibition only after the user has locked this computer through the viewer.
**Lock This Computer** in Settings lets the user do that even when the desktop takes Super+L.
Both paths ask logind to lock the local session.
The viewer needs an initially clear `LockedHint` and confirmation of the lock within the same three seconds.
A successful method call alone only means that logind sent the request.

The confirmation belongs to the running app and survives switching target computers.
Each new request releases inhibition and needs fresh confirmation.
The viewer never locks the computer on its own to test the route.

## Consequences

Until confirmation the desktop keeps its shortcuts, even in full screen.
A locker that never reports its state cannot enable capture.
If the locker stops working later, the next request can fail.
The viewer warns the user and leaves shortcuts with the desktop.

The compositor can still refuse or revoke inhibition.
Only an active inhibitor allows a remote Super tap, since a local shortcut can hide the other key from the viewer.
