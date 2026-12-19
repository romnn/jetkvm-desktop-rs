# 15. An established crate over our own implementation

**Status:** proposed · **Date:** 2026-12-20

## Context

The client leans on problems others have solved well: WebRTC, video and audio codecs, resampling,
lock-free queues, protocol parsing.
A short implementation of our own looks cheaper than a dependency at first, but it starts with
fewer of the edge cases found, fewer of the platforms tried and less of the tuning that a widely
used crate has had, and every fix to it is ours to find.
The audio work first wrote a linear resampler of its own, where rubato's asynchronous resampler
does the same job with better quality and no allocation while it runs.

## Decision

- A problem that a widely used, maintained crate solves is solved with that crate.
- Code of our own is for what is specific to this client, such as the playout buffer's policy or
  the session's recovery, and for a need where every established crate is overkill or measurably
  worse:
  - **Overkill:** a large dependency tree for a few lines, such as a 256-entry μ-law table.
  - **Worse:** slower, higher latency or less portable for this use, shown by a measurement or a
    concrete limit, such as a crate that hard-links symbols newer than the oldest macOS we support.
- Whoever writes their own says why in the module's documentation and in the pull request.
- A new crate still passes the dependency cooldown and `depfence.toml`, and a crate that lacks
  what we need is forked and patched in rather than rewritten, as the client does for str0m and
  dimpl.

## Consequences

- Reviews ask of any new algorithm or parser whether an established crate already does it.
- A few more dependencies, each pinned and held to the cooldown.
