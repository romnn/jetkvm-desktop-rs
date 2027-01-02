# 92. A recording is what arrived, in a file that plays without its end

**Status:** proposed · **Date:** 2027-01-01

Extends the tap of [ADR 23](0023-a-tv-plays-the-stream-with-moonlight.md) and the pointer of
[ADR 40](0040-one-pointer.md) to a recording.

**One real session was recorded so far,** of a minute through a JetKVM, with a microphone, on Linux.
What is measured here comes from generated pictures and sound
([#368](https://github.com/romnn/jetkvm-desktop-rs/issues/368)).

## Context

A screencast shows how somebody uses the other computer, with their voice in a track of its own.

- OS Services sends H.264 or H.265, a keyframe only when it is asked to, and as few as four pictures a second while
  nothing moves.
- Neither a JetKVM nor OS Services sends sound while it is silent there.
  The sound is Opus, G.722 or PCMU, and changes between them with the way to the computer.
- Every session has RTP times of its own, and a JetKVM leaves the pause out of them when its source changes.
- A recording ends with the window, with Ctrl+C, with a crash or with a full disk.

## Decision

`--record <FILE>` records from the first picture until the viewer ends, whichever computer it shows.
`--include-microphone[=<NAME>]` adds a microphone of this computer.

### The file

- **Matroska,** whose name has to end in `.mkv`.
  Each picture carries its own time there, so uneven ones need no more than that.
- **[`webm-iterable`](https://crates.io/crates/webm-iterable) writes its elements, and
  [`shiguredo_mp4`](https://crates.io/crates/shiguredo_mp4) reads the parameter sets** for the size and for what a
  decoder needs in front.
  Both are Rust alone, so the file is the same on every system.
  Which elements go where is ours, as no established crate does that for H.265.
- **What a player needs is in front, with a directory of it, and then comes a whole cluster every second.**
  A clean end adds the index of the keyframes behind them, and fills in the duration and the place of the index in
  front, where room of a fixed size was left.
  So a viewer that was killed costs the last second, the duration and the index, and the file still plays from its
  beginning.
  `ffmpeg -i demo.mkv -map 0 -c copy fixed.mkv` adds the two again.
- **Ctrl+C ends the viewer as closing its window does,** but only while it records: without a recording, the system
  ends the viewer at once, as before.
  A second Ctrl+C ends it at once.
- **The end of the viewer waits two seconds for the disk at most,** whichever way it ends.
  A file counts as complete once the system says that the disk has all of it.
  What the disk does not manage in time counts as a failure.
- **The video is written as it arrives.**
- **The sound is written as samples of 16 bits at 48 kHz,** the computer's in stereo and the microphone's in mono.
  A track has one codec, and the sound comes in three.
  Silence in samples is zeros, and they fit into a MOV file, which takes no Opus.
  Silence fills each track up to four seconds ago, as a session without a word for so long has ended.
  Both tracks take 1 GB an hour.
- **Another codec or another size begins another file,** `demo-2.mkv` after `demo.mkv`, as an editor takes both
  from the beginning of a file.
  It begins when its first picture is complete, and the sound goes on there from the sample at which the other file
  ends.
  A name that is taken is skipped.
- **A keyframe has its parameter sets in front,** also where they came apart from it.

### The time

**All three are placed by the clock of this computer: when they arrived here, or were recorded here.**

- A picture has the time at which its first packet was read.
- **A stream of sound has its place by when it began, and from there on by its own samples.**
  The sender's count of samples says how many of them are missing, in a lost packet or in a silence that was not sent,
  and the microphone says when each part was recorded.
  Silence of that length takes their place.
  So packets that the network held, and then delivered at once, stay where they belong.
- **The clock of a sound card is followed by playing a little faster or slower,** by a thousandth at most, as the
  playback of [ADR 13](0013-audio-plays-only-where-it-cannot-loop.md) does.
  No sample of a stream is left out or added for that.
- A stream begins anew with a session, with another codec, and after more than a second without sound.
  Before that, before each silence and before the next file, all that the resampler still holds goes into the file.
- A new session goes on in the same file.
  The last picture stands until the first new one, the computer is silent, and the microphone goes on.

### The live picture comes first

- **The tap hands everything to one queue that is never waited for,** and one thread writes the file.
  The queue holds three seconds and more.
  What a slower disk leaves no room for is lost to the recording alone.
- **After a picture is missing, the file goes on with the next keyframe,** and the last picture stands until then, as
  in the viewer.
  The start and a new session are the same case, and a new session also uses no parameter sets of the last one.
- **The recording asks for a keyframe when the session has sent none yet, and when the last one is old,** whoever asked
  for that.
  A player that jumps decodes everything from the keyframe before, which takes it 0.4 s for each second of a picture of
  3024x1964, in software on four threads.
  - **OS Services is asked five seconds after the last one.**
    Twelve keyframes of 119 to 378 KiB took 14 to 28 ms to arrive in a real session, where other pictures took about
    2 ms, and the pictures after them were no later than usual.
  - **A JetKVM is asked only after a minute, which does not happen,** as it sends one every ten seconds by itself.
    Asked for one, it holds up the live picture for some 300 ms
    ([ADR 16](0016-a-loss-is-resent-or-costs-one-keyframe.md)).

### The pointer

**A recording needs the pointer in the picture, as a TV does:** while either is there, the computer draws the
pointer into the picture, and the viewer shows none over it.
An OS Services that does not know the call, and a JetKVM, have it in the picture anyway.

### The microphone

- **The recording opens it for itself,** before the first picture, and closes it at the end.
  The button, its packets and its errors belong to the microphone of
  [ADR 31](0031-the-microphone-is-on-for-one-session.md), and neither knows of the other.
  The sound server of Linux, Core Audio and the shared mode of Windows let two readers have one microphone.
- **It is recorded also where `allow-microphone` is off,** which is about what the other computer may hear.
  `--no-audio` leaves out all sound of this run, and does not go with the option.
- **The window opens once the microphone has given its first samples,** as some systems only say then that it does
  not work.
- **It is recorded as it is,** without cancelling the echo of the speakers.
- macOS asks for its permission at the start, in the name of the terminal.

### What goes wrong

- **At the start, it is an error before a window opens:** a file that exists, a folder that does not, a microphone by
  a name that none has, with the names there are, or a permission that is refused.
  A recording without a picture leaves no file.
- **Later, the viewer goes on without the recording,** as on a full disk or when the microphone is unplugged.
  The terminal says so at once, a short notice over the picture too, and the program ends with an error.
  While the user is on the way to another computer, the next viewer says it.
  The file is good up to there, and after a full disk it is one without an end.
- **Only the user can read the file** on Linux and macOS, as it has whatever the screen showed.
  On Windows it has the permissions of its folder.

## Alternatives

- **Fragmented MP4** opens in more programs, but the muxer of `shiguredo_mp4` has one track of sound, `mp4-atom` has
  only the boxes, and a picture needs its duration, which only the next one tells.
  `ffmpeg -i demo.mkv -map 0 -c copy demo.mov` makes a file for these programs in seconds.
- **Whole muxers for Matroska:** `webm` wraps libwebm in C++ and takes neither H.264 nor H.265, and the crates in
  Rust that take both began in the second half of 2026 and still change every few days.
  `mkv-element` is as good as `webm-iterable`, with a hundredth of its users.
- **The muxer of FFmpeg** is C, and a build for macOS without the calibration of
  [ADR 93](0093-the-sound-of-a-tv-matches-its-picture-by-one-number.md) has no FFmpeg.
- **Opus as it arrives,** which takes a fifth of the space: the sound of a JetKVM would be encoded again, and
  silence and a moved clock would need packets of our own.
- **RTP times,** mapped to one clock: more even, but each session and each change of the source needs a new place on
  it, which only the arrival can tell.
- **A keyframe every few seconds through a JetKVM too:** easier to edit, for a live picture that stutters as often.

## Consequences

- The first packet of a stream places all of it.
  Where the network held that one, the sound is late by as much at first, and comes closer by a millisecond a second.
- A jump in the file decodes about five seconds of pictures at most, or ten through a JetKVM.
  An editor wants even pictures with more keyframes, which one command makes:
  `ffmpeg -i demo.mkv -map 0 -vf fps=60 -c:v libx264 -crf 16 -g 60 -c:a copy demo.mov`
- Players play one track of sound at a time, so the microphone is silent until somebody chooses it or mixes them.
- While it records, the pointer follows the hand with the delay of the video.
- A microphone beside speakers has the computer's sound in its track too; headphones prevent that.
- A TV that needs H.264 begins another file, as the computer is connected to anew.
- After a crash of the whole computer, what the system had not put on the disk yet is missing.

## References

- `crates/jetkvm-desktop/src/recording/`, and `Outlet` in `crates/jetkvm-desktop/src/tv.rs`
- [Matroska, RFC 9559](https://www.rfc-editor.org/rfc/rfc9559.html)
