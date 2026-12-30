# 50. Sound and microphone belong to whoever uses the computer

**Status:** accepted · **Date:** 2026-12-29

## The rule

**While a viewer uses the computer, its sound and its microphone belong to the viewer.
Otherwise they belong to the computer.**

It holds for a direct connection.
It is the whole design: whatever needs an exception from it is wrong.

## How

- **OS Services offers an output and a microphone of its own,** both named jetkvm-desktop.
  The user chooses them once and leaves them chosen.
- **Nobody is connected:** the output plays on the real speakers, and the microphone passes on the real one.
- **A viewer uses the computer:** the output goes to the viewer and not to the speakers, and the microphone is the viewer's, or silent while that is off.
- **Nothing of the system is muted, switched, moved, watched or put back.**
  So nothing can stay muted after a crash, and there is nothing to repair.
  Where the system chooses another device, as for headphones, the user chooses ours again, and no code follows or undoes that.
- **When the viewer is gone, however that came about, both come back at once, also into a program that is still recording.**
  A call that goes on then hears the room.
  The computer cannot tell a viewer that is done from one whose network broke, and a microphone that stays silent would be broken for whoever sits there next.
- **The settings file of OS Services can name the real speakers and the real microphone.**
  Without that, they are the ones that were the default when the devices were installed.
  A named device that is gone is not replaced by another one.

## Who uses the computer

- **A viewer that is connected directly uses it.**
  There is no message for that: what the connection carries, sound, microphone or both, says what belongs to the viewer.
  When the user chooses the JetKVM, there is no direct connection ([ADR 26](0026-one-way-to-the-target-is-in-use.md)).
- **It ends** with the connection, or four seconds after the last word from the viewer.
- **Neither the volume, mute nor a broken output of the viewer changes who has it.**
  Somebody who mutes a confidential call must not make the other computer play it aloud.
- **The microphone starts off in every session,** as [ADR 31](0031-the-microphone-is-on-for-one-session.md) says.

## On each system

- **Linux with PipeWire:** a module inside the sound server owns both devices and what is behind them, and OS Services lends it the connection to a viewer.
  A service that crashes gives everything back without doing anything, as the sound server sees it go.
  The module is built on the computer for its version of PipeWire.
- **Linux without PipeWire:** no such devices.
  The viewer hears the computer, its speakers stay on, and there is no microphone.
- **A Mac, the microphone:** a driver of our own, as [ADR 51](0051-a-microphone-of-a-driver.md) says.
  macOS lets no driver open a real microphone, so a small program beside it passes that one on, only while something records.
- **A Mac, the sound:** from macOS 15 on, a tap of Core Audio that mutes what it takes while somebody reads it (`CATapMutedWhenTapped`).
  macOS ends it with the program that has it, so it follows the rule without a device that anybody has to choose.
  It needs the permission "System Audio Recording Only".
  Without that, and before macOS 15, the viewer hears the computer and its speakers stay on.
- **A Mac with another user at the screen:** no sound and no microphone, as they would be that user's.
- **Windows:** the viewer hears the computer, its speakers stay on, and programs there cannot hear the viewer's microphone.

## Consequences

- An output that somebody chose for one program goes past ours, plays there, and the viewer does not hear it.
- Without the devices, the viewer hears a Linux computer, whose speakers stay on, and with PipeWire programs there do not hear the viewer.
- After a lost network, the computer can be silent for up to four seconds.
- After an update of PipeWire, the module is built again.
