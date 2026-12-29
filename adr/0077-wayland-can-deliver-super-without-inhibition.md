# 77. Wayland can deliver Super without inhibition

**Status:** proposed · **Date:** 2026-12-29

Supersedes the Super tap rule in [ADR 76](0076-wayland-shortcuts-require-a-confirmed-lock.md).

## Context

A Wayland desktop can keep Super+L for its screen locker and pass a bare Super key to the viewer.
Some lockers never report a lock to logind, so the viewer may never request shortcut inhibition.

## Decision

In full screen or with **Send all keys** on, the viewer sends a lone Super press and release
even before it asks for inhibition or where the desktop lacks the protocol.
It waits for release so that another key or loss of focus can cancel the tap.
Once the viewer requests inhibition, it respects refusal or revocation and sends taps only while the inhibitor is active.

Inhibition still requires a confirmed local lock.
The app owns the request and its result, so switching computers neither cuts the three seconds short
nor loses the warning if the lock fails.

## Consequences

If the desktop consumes the other key of a chord and leaves focus in the viewer, the viewer sees
the same events as for a bare Super tap.
We accept that the other computer can open its overview in that case.
