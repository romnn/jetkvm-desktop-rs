# 9. Lowest latency, rock-solid reliability, on as many machines as possible

**Status:** proposed, extended by [ADR 55](0055-the-fastest-way-is-the-default.md) and [ADR 61](0061-releases-for-six-kinds-of-computer.md) · **Date:** 2026-12-19

## Context

The client stands in for sitting at the target machine.
Every millisecond between the target's screen and ours is felt, and so is every lost, repeated or stuck key.
It runs on machines nobody controls: old and new GPUs, many Linux distributions, several releases of macOS and Windows.

Every change is weighed against the goals below, so they are recorded once instead of argued per change.

## Decision

### The lowest latency

- Latency is measured from a frame's arrival to its presentation, per stage, and every claim that something is faster comes with a number.
- Nothing buffers for smoothness: the newest picture wins ([ADR 5](0005-the-newest-frame-wins.md)).
- Video is decoded in hardware, and stays in GPU memory where the platform allows it.
- Release builds take every free optimization: fat LTO with one codegen unit, and FFmpeg's hand-written SIMD.

### Rock-solid reliability

Reliability is never traded for latency.

- **Never crash, deadlock or hang.**
  Input from the network or the device cannot panic the client, and every wait ends: a deadline belongs to the operation it bounds.
- **No races.**
  Each piece of state has one owner; threads hand data over through bounded channels or slots, not shared mutable state.
- **Every queue is bounded and ordered.**
  Overload fails explicitly or recovers; it never grows a backlog that replays stale work later.
- **Input is never lost, reordered or stuck.**
  Every press gets its release, including when the window loses focus, the session closes or the connection drops.
- **No frame is lost.**
  Every received frame is decoded, and none is lost to a race or an overflowing queue in normal operation.
  When the screen cannot show a frame before a newer one is ready, it shows the newer one, and every frame skipped that way is counted.
- **Failures recover by themselves:** the session reconnects with backoff, and a decoder resumes at the next keyframe.
- **Tested:**
  - unit tests for every queue, state machine and parser;
  - CI on Linux, macOS and Windows;
  - an adversarial review of every change;
  - live runs against a device;
  - the Vulkan validation layers for GPU synchronization.

### As many machines as possible, with faster paths as options

- The default build runs on as many machines as possible.
  Linux releases need only glibc 2.30 ([ADR 6](0006-releases-link-everything-they-can-statically.md)), and older GPUs fall back to older decode paths.
- A path that is faster only on newer platforms is an option and never breaks the default build:
  - a Cargo feature, such as a macOS tier ([ADR 7](0007-macos-api-tiers-are-features.md));
  - or a decode backend tried before an older one.
- A backend stays once built, because drivers change which one is fastest; measurements set only the order in which they are tried.

### Concise, modular code

- Each platform and each backend lives in its own module, selected in one place, with few `cfg` gates.
- A defect is fixed by removing its cause, never by a guard, a fallback or a second code path around it.
- Nothing the problem does not need is added.

## Consequences

- On a lossy network the picture jumps rather than falls behind, unlike a browser's smoothed playback.
- Features, backends and macOS tiers multiply the configurations to build; CI checks every feature combination for every platform, while only the first backend in each platform's order is measured and tuned.
- Reviews reject changes that trade any of these goals away without saying so in an ADR.

## References

- [ADR 5](0005-the-newest-frame-wins.md) for the frame pipeline
- [ADR 6](0006-releases-link-everything-they-can-statically.md) for what releases link
