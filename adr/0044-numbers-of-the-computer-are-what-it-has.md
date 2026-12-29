# 44. The numbers of the computer are what it has

**Status:** proposed, partly superseded by [ADR 62](0062-the-viewer-dates-cpu-readings.md) · **Date:** 2026-12-29

## Context

Over a direct connection, the side window shows the refresh rate of the other computer's screen, as it does
through a JetKVM, and how busy its processor is.
Neither belongs to one picture, unlike the time to encode
([ADR 39](0039-the-computer-says-how-long-it-encodes.md)), so neither has a place in the video.

OS Services takes at most 60 pictures a second today.
So the rate of a screen and the number of pictures that can come from it are two numbers, and for a screen with
144 Hz they differ.

## Decision

- **The refresh rate is that of the screen, and nothing caps it.**
  `60 of 144 fps` says that the screen has more than what comes.
  Capped at 60, a screen with 144 Hz would look like one with 60, also to whoever wants to know why no more
  come, and to the code that is to take more of them.
  How many pictures OS Services takes is another number.
- **It is a whole number of Hz,** as 59.94 Hz is what everybody calls 60, and 60 pictures of it are all.
- **A screen without a rate of its own has none here:** one that names none, and one that changes it by itself,
  as with ProMotion, the dynamic rate of Windows 11 or VRR on Linux.
  A rate that the system does not say for certain is none either, as while the screen turns on or when a
  question fails.
  The side window then says only how many pictures came.
- **The rate belongs to the capture.**
  It comes from what the capture has open, together with the size of the picture, and there is none while the
  screen is dark.
  So it is never that of the screen before, and nothing opens a graphics card or waits for the main thread of a
  Mac only to ask for it.
  A capture that goes on with another rate, as when a game turns VRR on, says so with a picture and is not
  opened again, which the user would see.
- **It comes as `fps` in `videoInputState`,** where a JetKVM has the rate of its input, so that version 1.0.0 of
  the viewer shows it too.
- **The side window shows the rate as it is,** as a mode and not a measurement: averaged with the one before, a
  screen that goes from 60 to 144 Hz would seem to have 81.
- **The load comes in a notification of its own, `guestNumbers`,** once a second, as the state of the video
  would otherwise change each second.
- **Only a viewer that calls `guestNumbersSubscribe` gets it,** so nothing measures for one that does not show it.
  A thread that lives as long as this viewer is connected looks once a second.
- **It is what the system itself counts for all cores,** from `/proc/stat`, `GetSystemTimes` and
  `host_statistics64`, and no number where that fails.
  `sysinfo` has the same number, but says 100% on Windows when that gives none, and there is no way to tell.
  The time that the host of a virtual machine gave to others does not count.
- **A load that is older than three seconds is a gap,** as with the numbers of the JetKVM, so that a computer
  that stops telling does not look busy for ever.

## Consequences

- `60 of 144 fps` is normal until OS Services takes more pictures, and the documentation says so.
- NVIDIA's X server does not tell when G-SYNC has the screen wait for the pictures, so that screen has the rate
  of its mode here.
- OS Services 1.0.0 tells neither number, and the side window leaves out both.

## References

- `crates/jetkvm-desktop-client/src/numbers.rs`, `crates/jetkvm-desktop/src/side/metrics.rs`
- `src/direct/video.rs` and `src/direct/load/` of [OS Services](https://github.com/romnn/os-services)
