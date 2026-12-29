# 52. An encoder proves itself at the real size

**Status:** proposed · **Date:** 2026-12-29

This is about OS Services on Windows and macOS, directly and behind a JetKVM.

## Context

A hardware encoder can work at 1280×720 and refuse the size of the desktop.
Picking one with a small test picture could leave the viewer without video even when the processor could encode it
([os-services#145](https://github.com/romnn/os-services/issues/145)).
Opening the encoder again for the stream also delayed the first picture.

## Decision

- **Try hardware encoders at the size of the pictures to send.**
  Each encodes a blank picture when it opens.
  The same open encoder then encodes the stream, starting with a fresh request for a keyframe.
- **Move a failed hardware encoder to the end of the list, behind OpenH264 on the processor.**
  This applies when opening fails, when the test fails and when encoding a real picture returns an error.
  Otherwise an encoder that opens but fails on real pictures could be picked on every retry.
- **On Windows, the test must return a picture.**
  On a Mac, VideoToolbox can drop a picture without an error while the Mac is busy.
  A dropped picture alone leaves that encoder in use.
- **Give failed encoders another chance for a new viewer or a new size.**
  They come after the other hardware encoders and before OpenH264.
  The driver may have recovered, or the new size may work.
- **Only hardware encodes H.265.**
  When falling back to H.264, OS Services tries the card before the processor.
- **A JetKVM needs to know whether it can offer H.265 before streaming.**
  OS Services tests that separately at the capture size and the display's frame rate when it registers video.

## Other ways

- Keeping the small test and adding a retry at the real size would still cost an extra opening.
- Trying the first real picture would tie the test to a capture.
  On Windows the capture already writes that picture in the layout the encoder needs.
- Retrying failed encoders on a timer would interrupt a working stream each time.

## Consequences

Each hardware encoder costs one test picture when it opens.
A transient failure can leave the processor encoding for the rest of a session at that size.
