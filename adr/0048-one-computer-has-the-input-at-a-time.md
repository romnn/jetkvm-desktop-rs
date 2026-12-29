# 48. One computer at a time has the input, and leaving it finishes what it began

**Status:** proposed · **Date:** 2026-12-29

Supersedes the shared OpenGL context of the list and the viewer in
[ADR 29](0029-opengl-where-there-is-no-vulkan.md) and the need to close the list before opening the viewer in
[ADR 36](0036-a-thread-compiles-the-shaders.md).

## Context

The viewer can go from one computer to another, or back to the list, without being closed.
Its windows stay, and so do the system's facts about them, while everything that belongs to the computer goes.
In between is a moment in which the user looks at one computer and acts on the other.
What goes wrong there goes wrong at a computer that the user did not mean: a click, a dropped file, a setting,
or a password that was copied for the last one.

## Decision

**A computer has the input once a picture of its own viewer was presented in the window, also one of only its
background.**

- Keys, mouse, clipboard, dropped files, the microphone and the name in the title begin in that one step,
  `App::activate`.
  Nothing decides on its own whether it is meant.
- The viewer that is left empties the window while that is still its own, so the old picture does not stand
  there under the new name.
- A key belongs to the viewer and the session that took its press.
  Its repeats and its release reach nobody else: they would fill the field for a password of the next computer, or
  give it half of a key that was meant for the last one.
  Each computer lets go of all its keys and buttons before the next one begins.
- What the system tells of a window only as it changes stays with the window: its focus, whether it is covered,
  and where the pointer is.
  The next viewer starts with it, as the system does not say it again.

**The first window chooses the graphics driver for every computer.**

- Whether the list or the viewer opens first, it keeps the surface and device that accepted its configuration.
- The list can open beside the viewer, so it has its own drawing thread and device just like the side window.
  With OpenGL each thread has its own context so a covered window cannot hold up the others.
- Destroying a device that a decoder shared can block Vulkan indefinitely.
  Successive viewers reuse that device, with a separate one for connections that disable hardware decoding.

**Leaving a computer closes its connection and gives outstanding writes time to finish.**

- The viewer gives the decoder a second to stop.
  The tasks of the outgoing stage, including the microphone, and outstanding settings and pairing writes
  share a two-second deadline.
  This includes changes begun in a window that has since closed.
- The deadline ends the wait, so a disk operation that has already started can finish later.
  One writer for the app saves settings in order, each at the place it belonged to when the user changed it.
  A later write cannot overtake one still in progress.
- The window keeps its surface until the shader thread has finished, however long that takes.
  Destroying it earlier can crash the viewer with OpenGL ([ADR 36](0036-a-thread-compiles-the-shaders.md)).
- The next window reports unfinished file transfers, power actions and settings changes once.
  A missing answer leaves the outcome unknown.
  The report can appear beside a question or a connection error, and travels on if the window never draws.
  Nothing is repeated on another computer.
- Quitting wins over any other destination and skips the next reading of the list or ends the wait for it.
  No other choice counts on the way.
- Only the end of the app waits until the TVs have heard that the stream is over.

**A choice is an entry of the list as the user saw it: its connection in the settings, and whom that leads to.**

- That is the address of the JetKVM, and the key of the computer or, without one, its addresses.
  A text means one machine or none, which is ADR 54.
- Before the next viewer begins, the app allows two seconds to read the settings and pairings together.
  A change to the pairings must have finished before that reading can confirm a choice.
  The entry that is still the same one is taken, with its way, its settings and the place where they are saved,
  always together.
- If the reading fails, the entry is gone or it leads to another machine by then, the list opens and says why.
  Nothing is dialled.
  A click on `office` never reaches the computer that got this name a moment ago, and the settings of the one
  before are not written into its place.
- A computer that proves a key which the list has becomes that entry for its viewer from then on.

**This computer's clipboard has one owner for the life of the app.**

- What was copied while the viewer asked for a code, a password or the PIN of a TV goes to no computer until
  something else is copied, whichever window asked and however the question ended.
- A marked secret already on the clipboard at activation stays here, even for the first viewer to present.
  It may have been copied for a computer whose window never drew.

## What was thought of and left out

- **A viewer for each computer that stays connected.**
  It would switch faster, and keep a decoder, a connection and the microphone of a computer that nobody looks at.
- **The last picture until the next one is there.**
  It looks smoother, and shows a computer that no longer gets what the user does.
- **A time in which clicks are ignored after a switch.**
  How long depends on the machine, and either loses a click or lets one through.
- **Going back to the old address where an entry is gone.**
  That reached computers which the user had just removed.
- **The name alone, or the number of the row, as the choice.**
  Either can be another computer by the time the button is released.

## What is not known

- wgpu does not say when a picture was really on the screen, or whether presenting it failed.
  So the state begins as the picture is handed over, a frame or so early, and until then the window is black.
- Whether every system draws a window once more that is covered or minimized.
  If not, the old picture stays there until the next one replaces it, and nothing reaches the next computer before.
- Windows tells only of the release of Print Screen.
  The viewer checks whether it is held at activation, on focus and when the session takes input.
  This has not been tried on Windows.

## References

- `crates/jetkvm-desktop/src/stages.rs`: what comes after what
- `App::activate` in `crates/jetkvm-desktop/src/app.rs`, `native.rs`, `input.rs` and `unfinished.rs`
- `Identity` in `crates/jetkvm-desktop/src/config.rs`
- `LocalClipboard` in `crates/jetkvm-desktop/src/clipboard/mod.rs`
