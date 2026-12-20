# 16. One keyframe request waits for its answer

**Status:** proposed · **Date:** 2026-12-20

Supersedes the sentence of [ADR 10](0010-recovery-and-input-have-one-owner-each.md) that has the
session send keyframe requests at most every 300 ms.

## Context

The decoder asks its session for a keyframe after every pass while it waits for one, and the
session sent a request at most every 300 ms, holding an ask that came sooner until the interval
ended.
A 4K keyframe takes about 300 ms to arrive on a good network and longer on a worse one, so the
held ask went out as a second request just before or after the first keyframe arrived.

Firmware 0.5.12 answers a request by dropping every picture until its next keyframe, and the
OS Services encoder holds a keyframe back for up to 700 ms after the last one
(`video_keyframe.go`, `os_services_video.go`, `internal/osservices/video.go`, and
`src/video/mod.rs` of `jetkvm/os-services`).
Each second request froze the picture for about 1.2 s after the first keyframe.
On a MacBook on Wi-Fi, which lost a packet every few seconds, the picture spent much of its time
frozen while the browser, which never asks again while a keyframe is on its way, stayed live.

## Decision

- The session sends a keyframe request at once when the decoder asks, and drops every ask for the
  next 2 s, the time the firmware's holdoff and a 4K keyframe's transfer take together on a slow
  link.
- The decoder keeps asking for as long as it waits, so a request whose keyframe was lost goes out
  again once the 2 s have passed; no request is held back to be sent later.

## Consequences

- One loss costs one keyframe, and the picture resumes as soon as that keyframe arrives.
- A lost request or keyframe costs up to 2 s before the next request goes out.

## References

- `crates/jetkvm-client/src/session/keyframe.rs`, `crates/jetkvm-desktop/src/pipeline.rs`.
- Firmware: <https://github.com/jetkvm/kvm/blob/release/0.5.12/video_keyframe.go>,
  <https://github.com/jetkvm/kvm/blob/release/0.5.12/internal/osservices/video.go>.
- libwebrtc's receiver, which does not ask again while a keyframe is on its way:
  <https://webrtc.googlesource.com/src/+/refs/heads/main/video/video_receive_stream2.cc>.
