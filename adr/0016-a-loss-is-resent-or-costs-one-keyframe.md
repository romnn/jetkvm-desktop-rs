# 16. A lost packet is resent, or costs one keyframe

**Status:** proposed · **Date:** 2026-12-20

Supersedes the sentence of [ADR 10](0010-recovery-and-input-have-one-owner-each.md) that has the
session send keyframe requests at most every 300 ms, and adds a change to the str0m fork of
[ADR 14](0014-str0m-and-dimpl-come-from-forks.md).

## Context

str0m asks for a missing packet again (NACK) until 100 newer ones arrived, then forgets it and
refuses its retransmission.
A 4K keyframe has several hundred packets, so on a network that delays packets, as Wi-Fi does, a
packet lost before or inside one was given up before its retransmission came back, although the
device keeps the last 1024 packets for that (pion's NACK responder).
The decoder then needed a new keyframe.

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

- The str0m fork remembers a missing packet, and accepts its retransmission, until 1024 newer
  ones arrived, the packets the device keeps for retransmission, and asks for it up to five
  times.
- A complete frame behind a gap waits for the repair at most three round trips after it
  arrived (300 ms until str0m has measured the round trip), and is then released after the
  gap, as it was when the gap left the old window.
- The decoder's thread owns the keyframe requests.
  It asks once when the decoder starts waiting for a picture it can start at, and again each
  time 2 s pass without one, also while no frame arrives; 2 s cover the firmware's holdoff and
  a 4K keyframe's transfer on a slow link.
  A decoder that recovered asks at once at its next loss.
- The session sends each request as PLI when it is asked, holding none back.

## Consequences

- A packet that is retransmitted in time costs a short wait instead of a keyframe.
- A loss that is not costs one keyframe request, and the picture resumes as soon as that
  keyframe arrives.
- A lost request or keyframe costs 2 s before the next request goes out.
- The firmware's delta suppression described above is that of the OS Services video path; the
  native encoder's own cooldown was not measured here.

## References

- `crates/jetkvm-desktop/src/pipeline.rs`, `crates/jetkvm-client/src/session/mod.rs`, and
  `src/streams/register_nack.rs` of the str0m fork.
- Firmware: <https://github.com/jetkvm/kvm/blob/release/0.5.12/video_keyframe.go>,
  <https://github.com/jetkvm/kvm/blob/release/0.5.12/internal/osservices/video.go>.
- libwebrtc's receiver, which does not ask again while a keyframe is on its way:
  <https://webrtc.googlesource.com/src/+/refs/heads/main/video/video_receive_stream2.cc>.
