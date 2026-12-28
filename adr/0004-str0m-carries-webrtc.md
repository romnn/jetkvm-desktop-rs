# 4. str0m carries WebRTC, and each connection attempt is a session of its own

**Status:** proposed, partly superseded by [ADR 10](0010-recovery-and-input-have-one-owner-each.md) and [ADR 13](0013-audio-plays-only-where-it-cannot-loop.md) · **Date:** 2026-12-18

## Context

The device speaks WebRTC: the client sends an offer over a WebSocket, video arrives as RTP, and control runs over SCTP data channels.
The client needs H.265 receive with whole access units out, data channels, and RTCP feedback so a lost packet costs a keyframe request rather than seconds of broken picture.

str0m 0.26 depacketizes RFC 7798 H.265 into whole Annex-B access units, sends PLI and NACK, and is sans-IO.
webrtc-rs has H.265 only at the packet level, leaving frame assembly to the application.
libwebrtc bindings bring a large C++ build.

The device treats every offer as a new session and retires the previous one (firmware `cloud.go`, `session_input.go`).

## Decision

### Transport

- `jetkvm-desktop-client` uses str0m and drives it from one tokio task per session that owns the WebSocket, the UDP socket, the `Rtc`, the data channels and the pending RPC requests.
  Decoding and rendering never run on it, so a slow decoder cannot stall input.
- The offer has one recvonly video m-line with H.265 and H.264, the data channels, and no audio.
  The firmware picks H.265 whenever the offer mentions it, so the client offers H.265 only when its decoder can take it.
- The client gathers one host candidate, the local address the operating system routes to the device, before it creates the offer, so the candidate travels in the SDP.
  Remote candidates that arrive before the answer are queued until the answer is applied, because firmware 0.5.12 can send them first.

### Lifecycle

- A `Session` is one connection attempt: its WebSocket, peer connection, channels, pending requests and video stream live and die together.
- When it ends, its pending requests fail and its video channel closes; nothing of it carries over into the next attempt.
- The app reconnects after a network failure with bounded backoff and a fresh session.
  It does not reconnect after another client took over or logged in; it shows why instead.
  Where the device says that a login has timed out, it logs in again, with the password from the file of the connection or from the user.

### Input

- All HID reports travel on the reliable, ordered `hidrpc` channel.
  The web UI sends pointer moves on an unreliable channel, where a late move can carry a stale button mask past a click; one ordered stream makes that impossible.
- Consecutive pointer moves that have not been sent yet collapse into the newest one, so the channel's backlog stays small.
- Input waits only for the HID handshake, not for any settings call.
- The session sends the 50 ms key keep-alive while keys are held, on its own timer.

### Video recovery

The session owns the single recovery path: when a frame arrives incomplete, the decoder's queue is full, or the decoder reports a broken stream, the session drops frames until the next keyframe and requests one with PLI, at most every 300 ms, which is the firmware's own limit.

## Consequences

- Audio, the microphone and the camera channel are out of scope until someone needs them.
- If str0m does not interoperate with the device's pion stack, the session module is the only code to replace.
- A file drop shares the SCTP association with input, so its sending budget must leave room for key releases.

## References

- `crates/jetkvm-desktop-client/src/session.rs`.
- str0m: <https://github.com/algesten/str0m>
