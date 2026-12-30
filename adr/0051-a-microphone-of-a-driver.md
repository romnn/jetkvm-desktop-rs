# 51. On macOS, the viewer's voice goes into a microphone driver

**Status:** proposed · **Date:** 2026-12-29

The viewer follows [ADR 31](0031-the-microphone-is-on-for-one-session.md).

## Context

On macOS, OS Services uses a driver that an administrator installs to offer a virtual microphone.

## Decision

- **The voice never comes out of a speaker.**
  The service plays it only into an output that it knows for certain to be the one of the driver: by its exact
  name, and once more after it was opened.
  Where the system does not say what an output is, the service plays nothing and says so.
- **It never makes a program change its microphone.**
  It changes no default, and the microphone of the driver is there all the time, so that a program keeps the one
  that the user chose.
  What it gives while no viewer uses the computer, [ADR 50](0050-sound-and-microphone-belong-to-whoever-uses-the-computer.md) says.
- **What a viewer said is gone when it leaves.**
  The network, the playback thread and the driver's audio callback all check whether the microphone is off.
  The driver accepts the viewer's voice from one playback client and discards buffered voice when that client starts or stops, including when it is killed.
  A program gets the viewer's voice in whole blocks.
  - A packet that the network held back, from up to a moment before "off", can still be heard if the viewer turns
    its microphone on again before it arrives (ADR 31).
- **The viewer hears when programs lose it.**
  The service tries for 5 seconds to have the microphone back, as a sound system can start anew.
  If the viewer asked for `guestMicrophoneEnded` with `notifyEnded`, the service then ends the microphone
  and says why, and the viewer stops recording.
  For older viewers the service keeps trying, as they would go on recording.
- **OS Services supplies the macOS driver.**
  It is a plug-in of the sound system, outside of the kernel, made with
  [libASPL](https://github.com/gavv/libASPL) (MIT).
  - It has a microphone and an output that macOS shows to nobody.
    The service plays into that output like any program, so the voice needs no way of its own into the
    sandbox of the driver.
  - The program has it in itself and writes it with `sudo ipkvm-os-services --install-microphone`.
    So the plug-in never comes from a file that another program could have replaced.
    It is written beside its place first, and the one before comes back if macOS does not load the new one.
  - It is small and stays the same over many versions of the service.
    It says a version, which changes only when the two no longer understand each other.
  - Its signature is ad hoc.
- **Nothing piles up.**
  NetEq gives blocks of 10 ms, and the driver takes as much as it wants, by its own clock.
  The buffer holds what the driver takes at once plus two blocks.
  There is no second clock and no second jitter buffer.
- **System protections stay enabled.**

## Alternatives

- **BlackHole** (GPL-3) exposes an output that everybody can see.
- **A microphone that comes and goes** could send a program to the computer's own.

## Consequences

- A program that knows the name of the output can play into it, and another signed-in user may hear the microphone.
- A program can fall back to the computer's own microphone if the user removes the driver.
- Audio capture excludes the service's playback so the viewer does not hear its own voice.
  The system audio tap leaves that playback running.

## Not known

- Whether macOS loads the driver with its ad hoc signature on a physical Mac.
- Whether macOS loads it without ending its sound system first, and how long the sound is gone.
- How late programs hear the voice.
- How long libASPL can hold up the sound: its calls for one device take the same lock, so a program that starts to
  record can wait for one that already does.
- Whether the driver outlives an update of macOS.

## References

- [`src/direct/microphone/`](https://github.com/romnn/os-services/tree/main/src/direct/microphone) of
  OS Services
- `tools/mac-session/session.py` there
