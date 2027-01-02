---
title: Record a screencast
weight: 9
description: "Record the other computer's picture and sound into a file, with your voice in a track of its own, and bring it into a video editor."
---

# Record a screencast

```sh
jetkvm-desktop --record demo.mkv office
```

This records the picture and the sound of the other computer, from the first picture until you leave the viewer.
The video is stored as it arrives, so recording takes no quality and next to no processor time.

> [!NOTE]
> Recording is new. It was tried on Linux, through a JetKVM and with a microphone, but not yet with the sound of a
> real computer, on macOS or on Windows.

- **To end it,** close the viewer or press <kbd>Ctrl</kbd>+<kbd>C</kbd> in the terminal.
  The viewer then waits for the disk for up to two seconds, and ends with an error if that is not enough.
- **The file has to be new.**
  The viewer never writes over one, and its name has to end in `.mkv`.
- **It goes on while you reconnect or switch computers.**
  The last picture stays until the next one.
- **When the picture gets another size or codec,** the recording goes on in `demo-2.mkv`, and then in `demo-3.mkv`.
  Streaming to a TV that takes only H.264 does that too.
- **The mouse pointer is part of the picture,** so it follows your hand a little later than usual while you record.
- **The sound takes 1 GB an hour** with a microphone, and the video as much as the connection carries.
- **Muting the viewer** changes nothing in the file.
  Without [`allow-sound`]({{< ref "/docs/settings/file.md#sound-and-microphone" >}}) or with `--no-audio`, the other computer is silent in it.

> [!WARNING]
> The file shows whatever the other screen showed, also passwords and messages.
> On Linux and macOS only you can read it, and on Windows whoever can read its folder.

## With your voice

```sh
# The default microphone
jetkvm-desktop --record demo.mkv --include-microphone office

# Another one
jetkvm-desktop --record demo.mkv --include-microphone="Desk Mic" office
```

Your voice gets a track of its own, so that you can edit it apart from the other computer's sound.
A wrong name lists the microphones that there are.
If the microphone gives no sound, the viewer says so instead of starting.

- **The other computer does not hear it.**
  That is up to [the microphone button]({{< ref "/docs/use/sound-and-microphone.md#microphone" >}}), which you can use at the same time.
- **It is recorded from beginning to end,** also while that button is off and with `allow-microphone = false`.
- **Use headphones.**
  A microphone beside speakers records the other computer too.
- **On a Mac,** the system asks for the permission in the name of your terminal.

Most players start with the other computer's sound and play only one of the two tracks at a time.
In VLC, **Audio → Audio Track** switches to your voice.
To hear both, for example with [mpv](https://mpv.io):

```sh
mpv demo.mkv --lavfi-complex='[aid1][aid2]amix[ao]'
```

## In a video editor

Some editors do not open `.mkv` files.
These commands need [FFmpeg](https://ffmpeg.org), and keep both tracks of sound.

If the video is H.264, this takes seconds and changes nothing in it:

```sh
ffmpeg -i demo.mkv -map 0 -c copy demo.mov
```

If it is H.265, editors from Apple need one more option:

```sh
ffmpeg -i demo.mkv -map 0 -c copy -tag:v hvc1 demo.mov
```

A computer sends few pictures while nothing moves, and the file has a keyframe only about every five seconds, or ten through a JetKVM.
If the editor stutters or the sound drifts away there, turn it into an even 60 pictures a second:

```sh
ffmpeg -i demo.mkv -map 0 -vf fps=60 -c:v libx264 -crf 16 -g 60 -c:a copy demo.mov
```

## When something goes wrong

- **The recording stops and the viewer goes on** when the disk is full or the microphone is unplugged.
  The viewer says so over the picture, and the terminal says why.
  The file is good up to there, but after a full disk it needs the repair below.
- **After a crash of the viewer,** the file plays from its beginning, but has no length and you cannot jump in it.
  The last second can be missing.
  This repairs it:

  ```sh
  ffmpeg -i demo.mkv -map 0 -c copy fixed.mkv
  ```
- **When the disk is too slow,** pictures are missing from the recording, and the viewer itself does not wait for it.
  The terminal says so.
