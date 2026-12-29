# 50. The sound plays only at the viewer, and the system itself gives it back

**Status:** proposed · **Date:** 2026-12-29

## Context

With a direct connection, the viewer plays what the other computer plays.
Its own speakers went on playing too, although whoever connects expects the sound to move to them, as a call
moves to a headset ([os-services#121](https://github.com/romnn/os-services/issues/121)).

Which output a computer plays on, and whether that is muted, belongs to its user and stays.
A program that changes these for a while has to change them back, and one that crashed cannot.

## Decision

- **A computer never stays silent.**
  This comes before everything else here.
  The speakers are silenced only where the system itself undoes it once OS Services is gone, even after a
  crash, a `SIGKILL` or a power cut.
  The user then hears the output that they chose, without OS Services ever starting again.
  Everywhere else they go on playing.
- **The silence belongs to a viewer that plays the sound.**
  A direct connection can stand by beside a JetKVM without playing its sound.
  Even in use, the viewer's output can fail.
  So the viewer says when it begins to play the direct sound and when it stops (`guestSoundSet`).
  Even a suspended output can ask for its initial buffer.
  Playback counts when the output asks for more, even if the viewer is muted.
  On Linux the sound server's automatic dummy output (`auto_null`) counts as no output.
  The player reports a stop before closing the stream, because a driver can block there.
  A JetKVM and OS Services 1.0.0 get no such call.
  Without that word from the viewer, the speakers go on.
- **The silent way and its recording are one thing.**
  It is there only while it hands over sound, which it does also while nothing plays.
  If any part of it fails, at the start or later, all of it goes, and for the rest of this viewer's connection
  the usual capture does the work, with the speakers on.
  Each new attempt would interrupt the sound again.
- **Nothing is repaired later.**
  There is no watchdog, no note of what to restore, and no look at the next start.
  Each of these can fail in turn, and a computer that is silent until then is a broken one.
- **On Linux with WirePlumber 0.5 or newer, the silence is a smart filter.**
  OS Services adds an output of its own, which WirePlumber puts between the programs and the default output.
  Nothing comes out of it, and the capture hears what goes in.
  PipeWire makes it with its module for the output of another computer, and OS Services takes the place of
  that computer.
  When the connection ends, PipeWire removes the output, and WirePlumber connects the programs to the default
  output again.
  The filter leaves the user's choice of output untouched.
- **OS Services looks where the programs go.**
  For as long as it lasts, OS Services keeps a program of its own on the default output that plays nothing.
  Where WirePlumber leads that one, it leads the others.
  If that is not the output of OS Services, because of a rule or another filter, or because somebody turned ours
  off, the silent way ends.
- **On a Mac from macOS 15 on, it is a tap of Core Audio** that mutes what it takes while somebody reads it
  (`CATapMutedWhenTapped`).
  The tap and its device are private to the process.
  It leaves out OS Services itself.
- **The tap needs a permission of its own,** "System Audio Recording Only".
  OS Services asks for it once, as it starts, beside the other two.
  Until it is allowed, ScreenCaptureKit captures as before, and the speakers go on.
- **It asks through the functions behind that permission, which are private,** and never by starting a tap.
  macOS has no public way to ask or to know, and a tap without the permission is silent without an error.
  And a tap that makes macOS ask can break Core Audio in the whole process if nobody answers for a minute.
  If the one that tells is ever gone, there is no tap, and nobody is asked.
  If only the one that asks is gone, a permission that the user gives in the settings still counts.
  A service that somebody started in a terminal does not ask, because macOS would ask for the terminal, and can
  end a program whose app does not say why it wants the sound.
- **A choice that somebody makes at the computer counts.**
  Whoever chooses another output there finds it chosen, now and after the viewer left.
  OS Services never takes a choice back.
- **To mute the viewer does not turn the speakers on.**
  Somebody who mutes a confidential call must not make the other computer play it aloud.
- **The speakers come back when the viewer is gone, and not when that is certain.**
  Four seconds without a word from it are enough, as for the keys that it holds.
  So they come back soon after a lost network and after a sleep.
  The viewer can still hear the computer when the computer hears nothing from the viewer.
  It repeats the report once a second while it plays, even without a reply, so the sound moves back to it
  when contact resumes.
- **On a Mac, there is no sound at all while another user is at the screen,** neither from the tap nor from
  ScreenCaptureKit.
  It would be that user's.
  Each buffer is sent only if the user of OS Services is still there after it was recorded.
- **`keep-speakers-on = true`** in the settings of OS Services leaves the speakers on.
  There is no such wish in the viewer.

## Ways that were tried or thought of

**On Linux**

| Way | Why not |
|---|---|
| Our output as the default | It overwrites the user's choice. WirePlumber 0.5.8 to 0.5.17 can then restore another output with a higher priority. |
| On 0.4, a high priority instead of a choice | Nothing is written, and the choice comes back. But our output becomes the default microphone too, so a call would send what the computer plays. |
| On 0.4, the default written past the choice (`default.audio.sink`) | WirePlumber does not notice when our output goes, and programs play nowhere from then on. |
| On 0.4, to move each program | WirePlumber saves that for each program, over what the user chose for it. |
| A null sink that the sound server loads | It stays after a crash, and swallows everything. |
| To mute the output, or to move or mute each program | The sound server saves it. |

**On Windows,** only a mute silences the speakers, of the output or of each program.
Windows keeps both, over a restart too.
Another default output stays as well, and exclusive use of the output ends the playback of other programs.

**With PulseAudio itself,** the output of our own would go with the connection.
But PulseAudio keeps only one choice of the user, and in a trial forgot it and went on with another output.
Its module that follows a new output would keep the choice, but there is one of it for the whole server, and
it stays loaded.

**On a Mac before macOS 15,** a tap has the rate of the output, by what Chromium found on macOS 14, and we would
have to convert it.

## Consequences

- On Linux the speakers stay on unless OS Services finds PipeWire with WirePlumber 0.5 or newer.
- On Linux, a program that somebody fixed to an output goes on playing there, and the viewer does not hear it.
- On Linux, a program that follows the default output but forbids to be moved (`node.dont-reconnect`) loses its
  sound when the output of OS Services goes, as it does when a headset is unplugged.
  Up to WirePlumber 0.5.17 it stays silent until it plays anew, and from 0.5.18 on it gets an error.
  The filter cannot leave it alone.
  SDL, Firefox, Chromium, miniaudio and cpal forbid it only for an output that somebody chose in them, and the
  filter never takes those.
- After another user was at the screen of a Mac, or the sound server of Linux started again, the speakers go on for
  the rest of the connection.
- Somebody at the computer sees an output "jetkvm-desktop" while a viewer is connected.
- After a wake, or after a lost network, the computer can still be silent for about four seconds.
- A Core Audio that hangs for ever inside one of its calls keeps the thread of the sound, and with it maybe the
  silence, until OS Services ends.

**Open questions**

- How it is on a real Mac, above all after a sleep, and with Bluetooth.
- Whether a permission that is taken back while OS Services runs leaves the tap silent.
  macOS usually ends the program then.
- How it is with real Bluetooth headsets on Linux, whose outputs come and go with the microphone.
