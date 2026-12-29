# 72. No key outlives a crash of OS Services

**Status:** proposed · **Date:** 2026-12-29

## Context

OS Services releases the keys and mouse buttons of a direct viewer when the viewer lets go or leaves.
A crash can interrupt a press before the release.
Windows and X11 can then leave a modifier down or the mouse dragging, and an X server can keep repeating a key
([os-services#150](https://github.com/romnn/os-services/issues/150)).

## Decision

**Recover held input when the service restarts, before entering new input.**
On Wayland the kernel already removes the virtual input devices when OS Services exits.

### Windows

The process that restarts the service after a crash keeps a shared memory mapping open.
OS Services records each key and button there before pressing it.
It clears the entry if Windows refuses the press or accepts the release.
The keeper never needs to interpret the contents.

The keeper starts OS Services again after two seconds.
The new process releases the recorded keys and buttons, even if no viewer has connected yet.
If Windows refuses a release, as while an administrator's program is in front, the service retries
every 250 ms and before accepting new presses.
The same rule applies to a release refused during a session.

### X11

The X server keeps the state of its XTEST keyboard and pointer.
At startup the input thread asks which keys and buttons those devices hold.
It skips any that a physical device also holds and releases the rest.
There is no state to save across runs.
The usual desktop service restarts after two seconds.

## Other ways

- On Windows, asking which keys are down would also find the keys held at the computer.
  Writing each press to a file would put disk access in the input path.
  Having the keeper send releases would duplicate the retry logic.
- On X11, systemd could stop a separate cleanup process along with the service.
  A virtual keyboard in the kernel would need a permission that X11 otherwise does without.

## Consequences

- On Windows, losing the keeper too loses the record.
  A service started by hand with `--serve` has no keeper to preserve it.
- On X11, recovery waits for the next start of OS Services.
  XTEST cannot distinguish programs, so this can release another program's synthetic key or button too.
