# 93. The sound of a TV matches its picture by one number, which the user can measure

**Status:** proposed · **Date:** 2027-01-02

Extends [ADR 24](0024-tvs-without-an-app-through-tvpipe.md), by which TVs without an app play the stream.

## Context

The viewer gives a picture and the sound that belongs to it the same time, and tvpipe tells the TV to play both
equally late.
What comes out is up to the TV.
An LG TV played the sound about 400 ms after the picture, by two videos of it that lie 10 ms apart.
It did show a picture later when that had a later time, by exactly as much.
No TV says how far it puts the two apart, and nothing on this computer can see or hear it.

## Decision

- **Each TV has one number, `sound-lag`:** how many milliseconds its sound comes out after its picture, or before
  it if the number is negative.
  It is what was measured, and not what to do about it.
- **The viewer makes up for it with the times,** by which it gives the picture a later one, or the sound if that
  comes first.
  Nothing is held back here, and the one that is late already gets no later.
- **It is zero unless the user says otherwise.**
  A guess by the name of the maker would be wrong for a TV with a soundbar, or after an update.
- **It is in the settings file, below `[tvs."NAME"]`,** by the name that the TV has in the list.
  It is for every connection, as it belongs to the TV and not to the computer that it shows.
- **The number is from -500 to 500.**
  tvpipe takes what has a time more than a second ahead for a jump, and a TV that starts slowly uses up some of
  that.
- **The user can measure it with the sound calibration, a test that the viewer plays on the TV,** in the place of the
  stream.
  The TV flashes and beeps every two seconds, and the user moves the beep with − and + until it comes with its
  flash.
  The viewer draws and encodes the test while it plays, and it goes on until the user stops it.
- **The number is saved only when the user presses Save,** and the test alone changes no file.
  Save writes this one value, and every other line stays as it was
  ([ADR 57](0057-one-settings-file.md)).
  For a file that a dotfile manager writes, the lines for it can be copied.
- **The part that talks to the TV chooses between the stream and the test.**
  A recording is made before that, so the test is never in it.
  The test is a stream of its own to the TV, without a `sound-lag`, so the number is the whole of it.
- **`jetkvm-desktop-cast-calibration` has all of this,** and the other crates only play it.
- **TVs with the Moonlight app have no such number,** as the app matches the two itself.

### From a video

- **With the feature `calibration`, a video of the TV says the number.**
  The test then also shows a QR code with its time, about nine new ones a second, and
  `jetkvm-desktop measure-tv <VIDEO>` reads the video and prints the number.
- **The feature is off by default, and the releases have it,** those for Homebrew included.
  It alone decides whether the QR codes and the formats of videos are in the program, which take about ten megabytes.
- **The user needs to install nothing,** on any system.
  The FFmpeg that is linked into the viewer opens the video.
  A Mac decodes the stream without FFmpeg, and links it for this alone.
  dav1d is linked beside it, as FFmpeg decodes AV1 only in hardware by itself.
- **It opens what people film and record with,** from every generation of devices: iPhones, Android phones, cameras
  and camcorders, and screen recordings and video calls on every system.
  Formats that none of them makes are left out, such as RealVideo, Theora, Flash video and those of games.
- **Each picture of the video with a code says between which two moments that code came,** and all of them together
  leave little room.
  An average would be wrong where a phone reads a code better at its end than at its beginning.
- **A video that does not show enough is refused,** such as one with too few codes, rather than guessed from.
- **A crate finds and reads the codes** ([ADR 15](0015-established-crates-over-our-own.md)).
  A code is found in a dark room and at an angle too, and one that is blurred is not read at all rather than wrongly.

## What was left out

- **Measuring with the microphone of this computer.**
  It hears the sound, but nothing sees the picture, and the TV may be in another room.
- **A new code in every picture of the TV.**
  One code that stands for seven pictures is as exact, as the moment counts at which it comes.
  Several small ones that take turns cannot be read from further away.
- **Saving the number by itself when the test ends.**
  The user may only have tried something, and the file can come from a dotfile manager.
- **A countdown before the test.**
  The user starts to film whenever they are ready, as the test goes on until they stop it.
- **A flash alone, without codes.**
  To find it in any light takes a detection of our own, and it says only once in a while where the picture is.

## Consequences

- The picture of a TV with a late sound comes as much later.
  The sound of an LG TV cannot come sooner, as it crackles with less time ahead.

## References

- `crates/jetkvm-desktop-cast/src/receivers/times.rs`
- `crates/jetkvm-desktop-cast-calibration/`
- `crates/jetkvm-desktop/src/config.rs`
