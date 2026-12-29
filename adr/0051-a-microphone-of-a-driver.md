# 51. On macOS and Windows, the voice goes into a driver and nowhere else

**Status:** proposed · **Date:** 2026-12-29

Adds macOS and Windows to [ADR 31](0031-the-microphone-is-on-for-one-session.md), which has the rules for
the viewer's side and for Linux.

## Context

Linux makes a microphone for a program that asks for one.
macOS and Windows take one only from a driver that an administrator installs
([os-services #127](https://github.com/romnn/os-services/issues/127)).

## Decision

- **The voice never comes out of a speaker.**
  The service plays it only into an output that it knows for certain to be the one of the driver, and never
  into the default output or into one that has a similar name.
  Where it is not sure, it plays nothing and says why.
- **It never sends a program to the computer's own microphone.**
  It changes no default, and the microphone of the driver is there all the time, silent while no viewer
  speaks, so that a program keeps the one that the user chose.
  On Linux it comes and goes with the viewer, as ADR 31 says; there, a program can fall back.
- **What a viewer said is gone when it leaves.**
  The driver on the Mac forgets it when a viewer turns its microphone off, when one turns it on, and when the
  service is killed.
- **macOS gets a driver of our own.**
  It is a plug-in of the sound system, outside of the kernel, made with
  [libASPL](https://github.com/gavv/libASPL) (MIT).
  - It has a microphone and an output that macOS shows to nobody.
    The service plays into that output like any program, so the voice needs no way of its own into the
    sandbox of the driver.
  - The program has it in itself and writes it with `sudo ipkvm-os-services --install-microphone`.
    That way root never installs a file that another program could have replaced.
  - It is small and stays the same over many versions of the service.
    It says a version, which changes only when the two no longer understand each other.
  - Its signature is ad hoc.
- **On Windows, the user installs [VB-CABLE](https://vb-audio.com/Cable/), if they want a microphone there.**
  - The service knows it by what its driver calls itself, which a user cannot change, and takes its one output
    that is a speaker.
    `CABLE In 16 Ch` belongs to the same driver and is none.
  - While the computer plays its own sound into the cable, the service does not open it, as programs would hear
    everything.
    It says how to choose the speakers again.
- **Nothing piles up.**
  NetEq gives blocks of 10 ms, a buffer of two or three of them waits for the driver, and the driver takes from
  it as much as it wants, by its own clock.
  There is no second clock and no second jitter buffer.
- **Nothing weakens the protection of a system:** no removed quarantine, no test mode, no protection turned off.

## What is weaker on Windows

VB-CABLE is a cable for everybody, and not a microphone of ours.

- Any program can play into it, also while no viewer is there.
- Its setup can make it the default output, and then its microphone has everything that the computer plays, also
  while the service does not run.
- It keeps up to 7168 samples, which is 149 ms.
- It takes a restart of Windows, says its maker, and a licence at work.

## Alternatives

- **A driver of our own for Windows** has none of these faults.
  It runs in the kernel, so Microsoft has to sign it, for which it asks an EV certificate that is sold to
  businesses, for some hundred dollars a year.
  Nobody has decided on that money and that care.
- **Thesycon's TVirtAudio** is a signed driver to build into a product; its price is not known.
- **Open source drivers for Windows:** none was found with a signature that Windows accepts.
  Virtual Audio Driver (MIT) asks for the test mode.
- **BlackHole on the Mac** (GPL-3) works in the same way, but it is an output that everybody sees, and one way is
  enough.
- **A tap of our own sound in a public aggregate device** (macOS 14.2) shows up as a microphone without a driver.
  Whoever tried it recorded only silence, and the program that records would need one more permission.
- **A microphone that comes and goes,** as on Linux, could send a program to the computer's own.
- **To ship VB-CABLE:** its web page allows that, and the text in its archive asks for its author's consent.
  We ship nothing of it.

## Consequences

- **Hidden is not private.**
  On the Mac, a program that knows the name of the output can play into it, and another user who is signed in
  may hear the microphone.
  macOS tells the driver the process of each client, but whose program that is, the driver could only find out
  with checks that its sandbox may not allow.
- A program that records after the driver was removed can get the computer's own microphone.
- Whoever lets Windows or a program play a microphone out loud hears the voice there.
- On the Mac, the sound of the viewer leaves out what the service itself plays, or the user would hear their own
  voice.
  Whatever captures all sound there has to leave the service out too, and must never mute it.

## Not known

- **Whether a normal Mac loads a driver with such a signature.**
  GitHub's Macs with macOS 15 and 26 load ones of other projects.
  Whether their protection is on, the Mac session prints.
  Until somebody has seen it on a Mac of their own, the documentation says so.
- Whether macOS loads it without ending its sound system first, and how long the sound is gone.
- How late programs hear the voice.
  Both checks measure it; the one for Windows also counts the way of its own recording.
- Whether the driver outlives an update of macOS.

## References

- [`src/direct/microphone/`](https://github.com/romnn/os-services/tree/main/src/direct/microphone) of
  OS Services
- `tools/mac-session/session.py` and `tools/windows-microphone/check.py` there
