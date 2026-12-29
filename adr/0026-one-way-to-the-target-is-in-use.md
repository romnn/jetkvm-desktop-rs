# 26. One way to the target is in use, and the JetKVM stands in for the direct one

**Status:** proposed, partly superseded by [ADR 27](0027-a-directly-connected-computer-sends-opus.md), extended by [ADR 33](0033-one-major-version-speaks-one-direct-protocol.md) and [ADR 38](0038-each-side-knows-the-other-by-its-key.md) · **Date:** 2026-12-25

Extends [ADR 10](0010-recovery-and-input-have-one-owner-each.md), whose session is now that of the way
in use, and [ADR 23](0023-a-tv-plays-the-stream-with-moonlight.md), whose TV gets that session's
picture.

## Context

OS Services captures and encodes the target's screen on the target, and until now only the JetKVM
could fetch it, over USB, and pass it on.
The JetKVM's processor and its 100 Mbit/s Ethernet limit that path, and its extra steps add delay.
[A fork of OS Services](https://github.com/romnn/os-services) takes viewers directly, over a tailnet,
and speaks the JetKVM's protocol with them.

Direct is the faster way and normally starts with the desktop.
On Linux it can also show the [sign-in screen](0045-the-sign-in-screen-of-a-linux-computer-comes-from-the-users-own-service.md).
The JetKVM can show the target from the BIOS on.

## Decision

**The app keeps a session on each way, and one of them is in use.** It carries the picture and all
input, clipboard and files.

- **The direct connection is the fast way, and the JetKVM is the one that always works.**
  Only the JetKVM has a picture, takes input and plays the sound whatever the computer does, also in the BIOS and
  after a crash, so where there is one, it can always take over.
- **Neither needs the other.**
  A Mac or a virtual machine may never have a JetKVM, so all that a session has works directly too, and nothing
  may count on one being there.
  Only what a computer cannot do for itself, such as switching it on, takes a JetKVM.
- **The whole way switches, never a part of it.**
  A picture from one way and a pointer on the other would need a common idea of the monitors, and a
  setting for each part would be one more thing to get wrong.
  The window has one session, so the two cannot come apart there.
- **The direct way is in use whenever it works** and the user leaves the choice to the app.
  It works once a picture of OS Services has been decoded, if OS Services then shows one and takes both
  keyboard and mouse, until its session ends or it has not taken them for two seconds.
  Otherwise the JetKVM's is, as soon as it is connected.
  At the start, the JetKVM waits two seconds for the direct way, or until that has failed, so that the
  direct one need not replace its picture a moment later.
- **The user can choose the JetKVM**, which then stays in use until the user changes that.
  The choice is not saved, and OS Services is not connected to meanwhile, so it does not work for
  nothing.
- **The JetKVM stays connected beside the direct way**, with its video paused, and takes over by going
  on with it.
  It still powers the target and plays its sound, which OS Services does not have yet.
- **A session that has to make room is closed, and the next one waits for its end.**
  Closing releases every key and button the target holds, as ADR 10 has it, so nothing is held on one
  way while the other takes input.
  It costs 50 ms at most, and only where the session still works.
  Its connection then starts a new session, which stands by.
- **The reconnect backoff is also the wait for the direct way to come back.**
  It starts over only after a minute in use, so OS Services that keeps failing changes the way less and
  less often.
- **A decoded picture is the proof that the direct way shows one.**
  A report that OS Services has a picture is not enough: on a slow or lossy path, the first one takes
  long to arrive or cannot be decoded, and nothing would be on screen until then.
  So the direct session has a decoder of its own from the start, while the JetKVM's pictures go on being
  shown, and that decoder alone asks for the keyframe it needs.
  Its first picture is on screen at once, and only a TV that plays needs another keyframe to start at.
  Once OS Services has said that it has no picture, only one decoded after it shows one again counts,
  as it may show another display by then.
- **OS Services that takes no input while it shows a picture waits for the user.**
  After two seconds, the JetKVM is in use, and the direct way is tried again when the user asks for that,
  so the two never go back and forth.
  A shorter time is no reason, as OS Services loses the place of the mouse for a moment when a monitor
  changes.
  Neither is a screen that sleeps, where the mouse has none: what OS Services says about the mouse counts
  only while it shows a picture.
- **On Windows, OS Services reports no input while a program running as an administrator is in front.**
  Windows can ignore input to every window while reporting success.
  Before sending input and at least every 250 ms, OS Services checks the foreground window.
  When it changes, OS Services compares the program's integrity level with its own.
  It leaves the choice of foreground window to the person at the computer.
  A click on an administrator's window in the background also does nothing, but other windows still take input,
  so the viewer gets no warning then.
- **OS Services that has no picture and takes no keyboard does not wait for the user.**
  So it is while the computer is locked, while Windows asks for permission, or while another user has the
  screen: no key on the direct way helps there, unlike at a screen that sleeps, but one of the JetKVM's
  does.
  After the same two seconds, the app gives the direct session up, and the JetKVM is in use as soon as it
  is connected.
  The next direct session stands by for as long as OS Services reports this, and is in use once it works,
  since the computer can recover without a change of its permissions.
- **One address needs none of this.**
  Its session is in use as soon as it is connected, whether a JetKVM or OS Services answers there.

`ways::Switch` alone puts a session in use.
That also decides which session feeds the TVs and the window.
A `connection::Link` for each way keeps a session there and offers it to the switch.
The two never act on each other.
Had each link followed a shared value that says which way is in use, both could feed a TV at once, and
miss a change that is over before they look.

## Consequences

- The JetKVM takes over as soon as the direct session ends: when OS Services quits or crashes, when
  another viewer takes its place, or when the user says so.
- A target that falls silent, as one that freezes or whose cable is cut, loses its session with OS
  Services after two seconds, be it one of two ways or the only one.
  OS Services always has something to send: its pictures, and a report on them four times a second even
  while there are none.
  So the app gives it up once nothing at all has arrived for that long, whatever the round trip takes.
  WebRTC's own checks could be sent more often instead, but str0m has one interval for these and for
  connecting, and a slow path would then never get connected.
  OS Services releases ordinary keys after 250 ms and modifiers and mouse buttons after 4 s.
- Another client that takes the JetKVM over stops only that way; the direct one goes on, without power
  control and sound.
- Going back to the direct way interrupts the sound for a moment, as the JetKVM is connected to anew.
- Until the direct way is in use, two decoders run at once, each on a thread of its own.
  Where they share the Vulkan device with the window, they take turns on its queues, under the lock of
  [ADR 8](0008-vulkan-video-on-linux.md).
- A device whose firmware cannot pause its video sends it for nothing beside the direct way, and the
  session drops it.
