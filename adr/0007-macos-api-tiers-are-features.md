# 7. Newer macOS APIs come in tiers that a feature selects, added when one is measurably faster

**Status:** proposed · **Date:** 2026-12-18

## Context

The client should run on as many Macs as possible, yet speed is its first goal.
Some macOS APIs that could make decoding or drawing faster exist only on newer releases, and a binary that calls one fails to start, or crashes, on an older macOS.
Choosing between them at runtime would keep two code paths in every build, and the newer one could still not be linked against the SDK the release builds with.

## Decision

The macOS code targets a minimum macOS release, chosen by one Cargo feature of `jetkvm-desktop-video` per tier, such as `macos-11` or `macos-14`:

- The tiers are mutually exclusive.
  A `compile_error!` refuses a build that enables more than one, and the cargo-fc metadata lists them as `mutually_exclusive_features`.
- The default feature is a tier recent enough for the releases, covering the macOS releases of roughly the last two years.
  Older Macs build from source with `--no-default-features` and their tier's feature.
- Code that differs between tiers lives in its own module per tier, selected once; shared code stays shared.
- A tier also sets the binary's minimum macOS version, so a binary never starts on a macOS older than its tier.

A tier is added only together with the first API that measurably beats what the older tiers use.
Until then the macOS code uses nothing newer than the oldest supported release and no tier feature exists.

## Consequences

- An API newer than macOS 11 cannot be linked by the release container, which ships the macOS 11.3 SDK.
  The first tier above it therefore needs a newer SDK, or macOS binaries built natively on a macOS runner.
- Every tier is a configuration of its own to lint and test.

## References

- [ADR 3](0003-hardware-decoding-per-platform.md) for the macOS decoder
