# 14. str0m and dimpl come from forks, for the cheapest cipher and linear depacketizing

**Status:** proposed · **Date:** 2026-12-19

## Context

The device's small ARM CPU encodes the video and encrypts every packet it sends.
dimpl, str0m's DTLS crate, always asked for AES-256-GCM first, the most expensive SRTP profile
on that CPU, and str0m offered no way to choose another.

str0m also rebuilt an incomplete frame's segments on every new packet, so a 4K keyframe of 1,000
packets cost about 1.5 million entry visits on the session's network thread, and it copied every
H.265 fragment into a temporary buffer.

## Decision

- The workspace takes `str0m`, `str0m-proto`, `str0m-aws-lc-rs` and `dimpl` from the `jetkvm`
  branches of the forks `romnn/str0m` (from str0m 0.26.0) and `romnn/dimpl` (from dimpl 0.9.0),
  through `[patch.crates-io]`, each pinned to a commit.
- The forks add one ordered list of SRTP profiles to dimpl's and str0m's configuration. Both DTLS
  roles honor it: a client offers exactly that list, a server picks the first of its own list
  that the client offered, and a client refuses a server's choice outside its offer.
- The client offers every profile with the one `--cipher` names first, `aes128-cm`
  (`SRTP_AES128_CM_HMAC_SHA1_80`) by default, so no choice can fail the connection.
- The forks keep the open segment of a frame as state and extend it per packet, and append each
  H.265 fragment straight into the reused assembly buffer.

## Consequences

- With the default, the device spent about 12.7% less CPU per transmitted megabit: 6.99% instead
  of 8.00%, in three alternating 12-second runs of each at about 4.4 Mbit/s.
- Moving to a newer str0m means rebasing the `jetkvm` branches; once upstream offers the same,
  the patch goes away.
