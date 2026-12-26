# 26. One way to the target is in use, and the JetKVM stands in for the direct one

**Status:** proposed · **Date:** 2026-12-25

Extends [ADR 10](0010-recovery-and-input-have-one-owner-each.md), whose session is now that of the way
in use, and [ADR 23](0023-a-tv-plays-the-stream-with-moonlight.md), whose TV gets that session's
picture.

## Context

OS Services captures and encodes the target's screen on the target, and until now only the JetKVM
could fetch it, over USB, and pass it on.
The JetKVM's processor and its 100 Mbit/s Ethernet limit that path, and its extra steps add delay.
[A fork of OS Services](https://github.com/romnn/os-services) takes viewers directly, over a tailnet,
and speaks the JetKVM's protocol with them.

Direct is the faster way, but it exists only while the target's desktop runs.
The JetKVM's way always exists, from the BIOS on, and only the JetKVM powers the target.

## Decision

**The app keeps a session on each way, and one of them is in use.** It carries the picture and all
input, clipboard and files.

- **The whole way switches, never a part of it.**
  A picture from one way and a pointer on the other would need a common idea of the monitors, and a
  setting for each part would be one more thing to get wrong.
  The window has one session, so the two cannot come apart there.
- **The direct way is in use whenever it works** and the user leaves the choice to the app.
  It works once OS Services reports a picture and takes both keyboard and mouse, until its session
  ends.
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
- **One address needs none of this.**
  Its session is in use as soon as it is connected, whether a JetKVM or OS Services answers there.

`ways::Switch` alone puts a session in use.
It owns the decoder, and with it which session feeds the decoder, the TVs and the window.
A `connection::Link` for each way keeps a session there and offers it to the switch.
The two never act on each other.
Had each link followed a shared value that says which way is in use, both could feed a TV at once, and
miss a change that is over before they look.

## Consequences

- The JetKVM takes over as soon as the direct session ends: when OS Services quits or crashes, when
  another viewer takes its place, or when the user says so.
- A target that falls silent, as one that freezes or whose cable is cut, loses the direct session after
  two seconds.
  OS Services always has something to send: its pictures, and a report on them four times a second even
  while there are none.
  So the app gives it up once nothing at all has arrived for that long, whatever the round trip takes.
  WebRTC's own checks could be sent more often instead, but str0m has one interval for these and for
  connecting, and a slow path would then never get connected.
  OS Services lets go of the keys by itself after 250 ms, and of the mouse buttons after 4 s.
- Another client that takes the JetKVM over stops only that way; the direct one goes on, without power
  control and sound.
- Going back to the direct way interrupts the sound for a moment, as the JetKVM is connected to anew.
- A device whose firmware cannot pause its video sends it for nothing beside the direct way, and the
  session drops it.
