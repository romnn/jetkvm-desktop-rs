# 24. TVs that need no app get the stream through tvpipe

**Status:** proposed · **Date:** 2026-12-24

Extends [ADR 23](0023-a-tv-plays-the-stream-with-moonlight.md) with a second way to a TV.

## Context

Moonlight has the least delay, but somebody has to install it on the TV first, and Chromecasts without
Google TV have no such app.
Apple TVs take a live screen over AirPlay, and Chromecasts and Google TVs over Google Cast, without
installing anything.

There the direction is the other way round: this computer finds the TV and connects to it, so the user
picks the TV here instead of the computer there.

[tvpipe](https://github.com/mitsuhiko/tvpipe) is a library in Rust under the Apache License 2.0 that
speaks both protocols.
It was first released in November 2026, after ADR 23 had found no maintained one.

## Decision

**`jetkvm-desktop-cast` plays on such TVs through tvpipe**, in its `receivers` module, beside
`moonlight`.

- **One loop plays every stream**, whichever way it goes to its TV, so one TV plays at a time and the
  last one to start wins.
  It takes two kinds of orders: a stream that a TV launched with Moonlight, and a TV the user picked.
- **Both ways are there together, and neither depends on the other.**
  The search for TVs repeats every three seconds while the panel is open or a TV plays, as somebody may turn a
  TV on while they look at the list.
  A TV that has not answered for 30 seconds leaves the list.
  Moonlight needs fixed ports, which another program may have, or a connection the system happened to
  give one of them; it tries again until they are free, while the TVs that need none play.
- **This computer is silent while a TV plays the sound,** whichever way.
  Both are often in one room, and the TV plays the same sound some tenths of a second later.
  The user can turn that off, with a switch in the list of the TVs or `mute-this-computer-on-tv` in the settings
  file.
  Whether the user muted the viewer itself is kept apart, and counts alone again once the TV stops.
- **One copy of the app has the TVs at a time**, which a file lock settles; another window says so and
  gets them once the first lets go.
  They share the files that say who is paired, so a second one could bring back a TV the first has just
  forgotten.
  Moonlight's ports did this before, but a TV that needs no app needs none of them.
- **One attempt follows a TV from the user's choice to the end:** connect, pair if the TV asks for it,
  get H.264, send the first keyframe, play.
  It ends with the result tvpipe gives for the stream, which alone says whether it failed and why.
  Its events do not: a TV that refuses the connection ends the stream without an event for that.
- **What can block runs beside the thread that plays**, one call at a time: the pairing and the end of
  a stream wait for the TV for seconds.
  The next stream over tvpipe waits for that, so that no two write the pairings.
  A stream with Moonlight does not, as its TV gives up after five seconds: the earlier TV gets nothing
  more from then on, but may show its last picture until it has answered.
  Quitting the app waits for the thread for 0.3 seconds at most, whatever that waits for.
- **The JetKVM sends H.264 while such a TV plays**, as tvpipe takes no other live video.
  A session's codecs are settled when it starts, so the app connects to the JetKVM once more, with
  H.264 alone, once the TV has accepted the connection and turns out to be fed something else.
  Every connection after that has H.264 alone too, until the TV is done.
  Then nothing is connected to anew: the next connection offers both codecs again.
  Encoding the pictures again here would need no new connection, but costs delay and an encoder on
  every machine ([ADR 9](0009-latency-first-reliable-on-every-machine.md)).
- **A TV's keyframes are as few as with Moonlight**, by the same rule in `refresh.rs`, and none is asked
  for while the JetKVM still sends H.265.
- **Forgetting the TVs holds at once**, also when the app quits right after.
  tvpipe reads the pairings, works for up to minutes, and writes them back.
  It does so through a store of ours, in which every call gets an access of its own; forgetting ends all
  of them, so nothing that was underway brings a TV back.
  When the disk refuses, the panel says so, and nothing makes up for it later: by then another window
  may have paired a TV.
- **tvpipe alone says when the pictures need another stream**, as another size does: it ends the one
  that plays, and the next one begins at once.
  Nothing else compares their format.
  NVIDIA's encoder states its bitrate in every keyframe, so what only looks like another format comes
  with every change of the bitrate, and the TV is without a picture for 1.5 seconds while a stream begins.
- **The times that tvpipe gets stay close to when it gets them**, so that no hiccup on the network adds to the
  delay for good.
  tvpipe takes the times of the pictures and the sound for a steady clock, which it moves later for good once
  anything is more than 100 ms late.
  Sound that goes back in time can be late for good too, on a TV that only keeps to the order of the samples.
  So the times stay well within that, with room for what tvpipe itself takes:
    - **A picture has the time of its arrival**, but never one more than 50 ms before it is handed over.
    - **The sound follows on the sound before**, by its length, and never goes back.
      Once it falls more than 20 ms behind, it begins anew, at least 51 ms on, as tvpipe follows no smaller
      step.
    - **Sound whose time would be more than 51 ms after it is handed over is left out.**
      After a hiccup some sound may be missing, instead of all the sound after it being as late as the hiccup
      was long.
- **FairPlay is left to those who build from source.**
  Some receivers take a stream only with Apple's FairPlay.
  tvpipe has that as a feature under the LGPL, which our `fairplay` feature passes on.
  It is off by default, and `task lint:deps` fails when the build that is released has it: it stands in
  for a protection scheme of Apple's, which whoever wants it can decide on for themselves.

## Consequences

- An Apple TV 4K of the third generation with tvOS 27 played 1080p60 through tvpipe without FairPlay,
  although it announces it, and an LG TV with webOS plays the viewer's stream over AirPlay.
  Google Cast has not been tried on a device yet, only with Chromium's
  [standalone receiver](https://chromium.googlesource.com/openscreen).
- The delay is larger than with Moonlight: the picture and the sound are scheduled 170 ms ahead on an Apple TV
  and 300 ms ahead on any other TV.
  Both get the same, and both count from about when they are handed over: a picture from up to 50 ms before
  that, and the sound from up to 20 ms before to 51 ms after.
  By itself, tvpipe schedules the picture 100 ms and the sound 170 ms ahead with AirPlay, and both 300 ms on an
  LG TV, which its list of the TVs does not tell from others.
  With 100 ms its authors measured about a quarter of a second from screen to screen.
- Picking a TV interrupts the viewer for the moment the new connection takes, unless the JetKVM sends
  H.264 already.
  What runs in OS Services over the session, such as a transfer, ends with it.
- AirPlay receivers with a password are not supported.
- Two TVs with AirPlay cannot have the same name on one network, by which tvpipe finds them; those with
  Google Cast can, and are found by their address.
- Macs are on the list too, as they take AirPlay.
- tvpipe brings `ring` beside `aws-lc-rs`, each with its own `rustls` provider, and no other new crate.
- H.265 would need support in tvpipe, which has it for files only.
- tvpipe can still move its clock when the computer itself holds its threads up for longer than the room left.
  It would not with a clock that the program sets, which it does not offer.
- A clock that runs differently on the other computer costs a moment of sound every few minutes.

## References

- `crates/jetkvm-desktop-cast/src/`: `receivers/`, `playback.rs`, `refresh.rs`, `report.rs` and
  `worker.rs`.
- tvpipe's clock: `MediaClock::schedule` in `src/media/clock.rs`, and `AUDIO_RESYNC` in
  `src/media/input.rs`.
