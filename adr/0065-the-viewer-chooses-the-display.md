# 65. The viewer chooses the display, and keeps the choice

**Status:** proposed · **Date:** 2026-12-29

## Context

A direct connection showed one display of the other computer, which nobody could choose, so whoever had two
monitors never saw the second
([#212](https://github.com/romnn/jetkvm-desktop-rs/issues/212)).
Through a JetKVM, its own web page has that choice, and this record is not about that.

Which display to open was decided anew by each capture, from the order of the system or from which one is the main
display.
A choice has to outlast a capture, a connection and the monitor itself.

## Decision

- **The viewer has the choice, for each computer by its public key.**
  Two viewers of one computer want different displays, and the choice of the one must not meet the next.
- **It is in `displays.toml` in the viewer's own folder, and not in the settings file**
  ([ADR 57](0057-one-settings-file.md)).
  It names a monitor by its serial number, which nobody writes by hand and which does not belong into a file that
  people publish.
  It is not in `paired.toml` either, as version 1.0.0 refuses a line there that it does not know, and as the
  computers of the settings file are not in that.
- **OS Services knows the monitor again, and the viewer only keeps an ID that it does not read.**
  On Linux the ID is the maker, model and serial number from the EDID, and the connector.
  On a Mac it is the UUID that macOS gives the display, and on Windows the path of the monitor's device.
  Names such as `card0`, `DISPLAY1` or a number of macOS go to another display once one is gone.
- **A monitor at another connector is taken for the chosen one only if no other one there is equal to it.**
  Some monitors have no serial number, so two of a kind differ in nothing but their connectors.
- **While the chosen display is missing, the computer shows the one that it would show without a choice.**
  The choice stays, and the display is shown again as soon as it is back.
  The side window says which one is missing.
- **Another display is another capture, in the same connection.**
  The keys that are held, the sound, files and shells know nothing of it.
  What is dragged is let go on the display where it began
  ([ADR 53](0053-a-click-is-for-the-picture-it-was-made-on.md)).
- **A display that cannot be captured is not tried again until the next choice,** and another one is shown.
  Only when that fails too does the connection end.
- **The viewer ends a drag as soon as the user chooses a display.**
  It drops mouse input aimed at a picture until it presents one for that choice.
  Without a picture, a move with no button down can still wake the screen.
  A second choice replaces the first, even if both name the same display.
  No click waits for a later picture.
- **The viewer numbers each choice within its session.**
  It sends `guestDisplaySet {"id": "…", "choice": 1}` for the first choice, including one read from disk.
  With no saved choice it asks for the list with `{"id": null, "choice": 0}` and keeps the mouse in use.
  The call returns `true` on acceptance.
  A retry has the same number and the same effect.
  OS Services lists the displays in `guestDisplays` in `videoInputState`.
  An older OS Services answers `METHOD_NOT_FOUND`, so the viewer offers no choice and uses the mouse as before.
- **OS Services puts the number on every picture from the resulting capture.**
  A capture that was already running must send a fresh picture even on a still desktop.
  This includes choosing the display already shown and returning to it after a failed choice.
  A missing or failed display keeps its name in the settings while the fallback picture carries the new number.
  Pictures still on their way from an earlier choice keep their own number.
- **The number follows the encode time in the SEI message of [ADR 39](0039-the-computer-says-how-long-it-encodes.md).**
  It occupies two big-endian words, the upper 15 bits first and the lower 15 bits second.
  As with the other words, the top bit of each is set.
  With these words present, an encode time of `0xffff` means unknown.
  Without them, the message has its earlier meaning.
- **Only presentation confirms the choice.**
  The viewer takes the number from the access unit that the decoder identifies for the picture it presents.
  A reply, a display list, an unidentified picture or a picture dropped before presentation cannot confirm it.
- **Saving and switching proceed independently.**
  The viewer reads the choice once per computer while connecting, without holding up video.
  Until the choice is known, the mouse cannot act on a picture.
  A new choice takes effect in memory at once, even if the viewer reconnects before the file changes.
  The settings writer saves choices in order and finishes queued writes when the viewer closes.

## Other ways

- **Compare the positions of the mouse on the two displays.**
  The four quarters of ADR 53 repeat, and choosing the current display need not change its positions at all.
- **Wait for the call to return.**
  Video and replies travel separately, so a reply can arrive while the user still sees the previous display.
- **To keep the encoder, or a capture for each display:** both cost memory on the graphics card all the time, for
  something that happens a few times a day.
- **To make the chosen display the main one there:** it changes the desktop of whoever sits at that computer.

## Consequences

- The picture stands still while the other display is opened, until its first picture is there.
- OS Services lists its displays every 5 seconds while such a viewer is there, and at once when the one that is
  shown changes.
  So a monitor that comes back is shown up to 5 seconds later.
- On Windows, the path of a monitor has the connector in it, so a monitor that is plugged in elsewhere has to be
  chosen again.

## What is not known, and the limits

- Automatic changes of the desktop still have the limits of ADR 53.
- Nobody has tried this with real monitors: two of a kind, a dock, or a laptop with two graphics cards.
- How long the change takes on real computers has not been measured.
