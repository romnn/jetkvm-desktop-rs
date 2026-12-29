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
  The service plays it only into an output that it knows for certain to be the one of the driver: by its exact
  name, and once more after it was opened.
  Where the system does not say what an output is, the service plays nothing and says so.
- **It never sends a program to the computer's own microphone.**
  It changes no default, and the microphone of the driver is there all the time, silent while no viewer
  speaks, so that a program keeps the one that the user chose.
  On Linux it comes and goes with the viewer, as ADR 31 says; there, a program can fall back.
- **What a viewer said is gone when it leaves.**
  "Off" is one thing, which everything that still has some of the voice asks: the network, the thread that
  plays, and on the Mac the call in which the sound system takes it.
  The driver on the Mac plays for one client alone, and forgets when that one starts and stops, also when it is
  killed.
  A program that records just then gets a whole piece of the voice, or silence.
  - A packet that the network held back, from up to a moment before "off", can still be heard if the viewer turns
    its microphone on again before it arrives (ADR 31).
  - On Windows, VB-CABLE has some of it already, which nobody can take back: about 150 ms.
- **The viewer hears when programs lose it.**
  The service tries for 5 seconds to have the microphone back, as a sound system can start anew.
  If the viewer asked for `guestMicrophoneEnded` with `notifyEnded`, the service then ends the microphone
  and says why, and the viewer stops recording.
  For older viewers the service keeps trying, as they would go on recording.
- **macOS gets a driver of our own.**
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
- **On Windows, the user installs [VB-CABLE](https://vb-audio.com/Cable/), if they want a microphone there.**
  - The service knows it by what its driver calls itself, which a user cannot change, and takes its one output
    that is a speaker.
    `CABLE In 16 Ch` belongs to the same driver and is none.
  - While the computer plays its own sound into the cable, the service does not open it, as programs would hear
    everything.
    It says how to choose the speakers again.
    When that happens while the viewer speaks, the service closes it at once.
    The sound of the computer still comes from the cable then, as on a computer that has no other output.
- **Nothing piles up.**
  NetEq gives blocks of 10 ms, and the driver takes as much as it wants, by its own clock.
  Between them waits what the driver takes at once and two blocks more on the Mac, and two blocks on Windows,
  whatever room Windows has.
  There is no second clock and no second jitter buffer.
- **Nothing weakens the protection of a system:** no removed quarantine, no test mode, no protection turned off.

## What is weaker on Windows

VB-CABLE is a cable for everybody, and not a microphone of ours.

- Any program can play into it, also while no viewer is there.
- Its setup can make it the default output, and then its microphone has everything that the computer plays, also
  while the service does not run.
- It keeps up to 7168 samples as its maker delivers it, which is 149 ms, and a user can choose more.
- It takes a restart of Windows, says its maker, and a licence at work.

## Alternatives

- **A driver of our own for Windows** has none of these faults.
  It runs in the kernel, and Microsoft has to sign it, for which it asks an EV certificate.
- **Thesycon's TVirtAudio** is a signed driver to build into a product, which costs a licence.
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
  Until somebody has seen it on a Mac of their own, the documentation says so.
- Whether macOS loads it without ending its sound system first, and how long the sound is gone.
- How late programs hear the voice on a Mac.
  On Windows, it was about 150 ms in a virtual machine, with the way of the recording program.
- How long libASPL can hold up the sound: its calls for one device take the same lock, so a program that starts to
  record can wait for one that already does.
- Whether the driver outlives an update of macOS.

## References

- [`src/direct/microphone/`](https://github.com/romnn/os-services/tree/main/src/direct/microphone) of
  OS Services
- `tools/mac-session/session.py` and `tools/windows-microphone/check.py` there
