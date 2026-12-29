# 26. The direct connection is in use whenever it can be, and the JetKVM is the fallback

**Status:** accepted · **Date:** 2026-12-29

## The rule

**The viewer uses the direct connection whenever it works. Otherwise the JetKVM stands in, and meanwhile the viewer
keeps trying the direct one, all the time and by itself.**

The direct way is always better: OS Services captures and encodes on the computer itself, while a JetKVM gets the
picture over USB or HDMI and passes it on through a slower processor and a slower network port.
A JetKVM works when nothing else does: in the BIOS, after a crash, at a prompt that Windows shows to no program.

## When the direct way works

- **It works once a picture of OS Services has been decoded and OS Services takes both keyboard and mouse.**
  A report that there is a picture is not enough, as on a slow path the first one takes long or cannot be decoded.
- **It stops working** when its session ends, when nothing at all arrived for two seconds, or when OS Services said for
  two seconds that it takes no input or, with no key to change that, has no picture: a locked computer, a question of
  Windows, a program of an administrator in front, another user at the screen.
  A shorter time is no reason, as the place of the mouse is unknown for a moment when a monitor changes.
  A screen that sleeps is none either, as a key wakes it.
- **It comes back by itself in every one of these cases.**
  The next direct session connects beside the JetKVM, stands by for as long as this lasts, and is in use the moment that
  it works.
  Without a session, the viewer tries again after half a second at first and every ten seconds at the latest.

## What waits for the user

- **Taking the place of another viewer.**
  By itself the viewer asks the computer only for a free place, also when another viewer with the same key has it, or two
  of them would take it from each other for ever.
  It goes on trying, and is back once the other one has left.
  OS Services 1.0.0 cannot be asked for a free place only, so there it waits for the user.
- **A computer that is not paired, or that has another key than before.** That takes a code.
- **The user can choose the JetKVM by hand.**
  It stays in use until they change that or close the viewer, and nothing connects directly meanwhile.

## How

- **A session on each way, and one of them in use,** which carries the picture, the input, the sound, the clipboard and files.
  The whole way switches, never a part of it.
- **Neither needs the other.**
  A Mac or a virtual machine may never have a JetKVM, so all that a session has works directly too.
- **The JetKVM stays connected beside the direct way,** with its video paused, and takes over by going on with it.
- **At the start, the JetKVM waits two seconds for the direct way,** or until that has failed, so that its picture is not
  replaced a moment later.
- **A session that has to make room is closed first,** which releases every key and button that it holds.
- `ways::Switch` alone puts a session in use, which also decides which one feeds the TVs and the window.
  A `connection::Link` for each way keeps a session there and offers it to the switch, and the two never act on each other.
- **One address needs none of this.** Its session is in use as soon as it is connected.

## Consequences

- Each change of the way cancels file transfers and turns the microphone off.
- The backoff starts over only after a minute in use, so OS Services that keeps failing changes the way less and less often.
- Until the direct way is in use, two decoders run at once, each on a thread of its own.
- On Windows, the viewer changes to the JetKVM each time that a program of an administrator stays in front for two seconds,
  and back once it is not.
