# 85. OS Services chooses the direct video rate

**Status:** proposed · **Date:** 2026-12-29

## Context

A viewer that asks for 90 pictures a second and sees 80 cannot tell whether the connection fell behind or the screen stopped changing.
OS Services can measure the work of capture and encoding and see the network's feedback at the point where it can still skip work before encoding.
The viewer can measure its display and the work of decoding and drawing.

## Decision

- **OS Services alone chooses the rate.** It starts with the existing ceiling of 60 pictures a second and can raise it when both displays have known fixed refresh rates above 60 Hz.
  It lowers the rate when capture, encoding, delivery or submission falls behind.
  It skips capture opportunities before encoding to keep pictures from waiting.
- **The viewer reports what it sees.** With the `guestFrameStats` capability and two fast displays, it sends the local refresh rate, the RTP range and the total work of new submissions, and the session's cumulative misses every 100 ms.
  It reports monitor rate changes and withdrawals as they happen, and keeps only the newest report waiting to go out.
  The reports have no replies.
- **Each report describes pictures of the current capture.** OS Services can match the RTP timestamps to its own sends and expires evidence 300 ms after the last reported picture was captured.
  The rate falls back to the ordinary ceiling when evidence expires, the viewer withdraws it or RPC closes.
- **The protocol major stays.** Older peers and JetKVM connections use the existing behavior.
  The source refresh rate in `videoInputState.fps` still describes the other computer's display.

## Consequences

The viewer continues to submit the newest available picture as before ([ADR 5](0005-the-newest-frame-wins.md)).
Metrics can show how many pictures the viewer drew beside the refresh rate of the source.
There is no setting for the adaptive rate.
