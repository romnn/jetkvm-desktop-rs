# 43. `cipher` names the weakest encryption that a session takes

**Status:** proposed · **Date:** 2026-12-29

Supersedes the order of the SRTP profiles in [ADR 14](0014-str0m-and-dimpl-come-from-forks.md): that the client
offers all of them, so that no choice can fail the connection.

## Context

`cipher` was a preference: the client offered every SRTP profile, the chosen one first.
Whoever asked for `aes256-gcm` did not get it everywhere, and nothing said so.

- **On a direct connection, OS Services chooses,** as the DTLS server, and it took AES-128-GCM alone.
- **The data channels have a cipher of their own.**
  DTLS encrypts them itself, and whoever offers its suites puts AES-128-GCM first: str0m here, and pion in
  the firmware.
  These channels carry the input, the clipboard, files and the terminal, also through a JetKVM.

The default has to stay the cheapest (ADR 9), and no older release may lose its connection with it (ADR 33).

## Decision

**Nothing is encrypted with anything weaker than what `cipher` names.**

- The client offers the chosen SRTP profile first and only stronger ones after it.
  With the default, that is every profile, as before.
- With `aes256-gcm`, DTLS has one cipher suite, `TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384`.
  The others need nothing there, as no suite is weaker than AES-128.
- OS Services takes AES-128-GCM and then AES-256-GCM, in its own order.
  So it encrypts with the cheapest for a computer, unless the viewer offers only the other one.
  For DTLS, it needed no change, as it takes what the viewer puts first.
- The client makes the DTLS of str0m itself for that one suite, in `session/dtls.rs`.
  str0m passes no suites on to dimpl, and the provider that dimpl takes from the process would count for every
  session in it.
- The command line and the settings file are resolved in one place, `Config`, into the settings of a target.
  The window and the `machine` commands take the cipher of a session from there.
- Where a direct connection ends while DTLS is being set up, the viewer adds to the reason that `aes256-gcm` needs
  OS Services newer than 1.0.0 there.
  It does not say that this is the reason, and goes on trying, as a network that breaks off in that moment looks
  the same.

## What was left out

- **Comparing the version of OS Services,** as for another major version.
  It would refuse a build between two releases that has AES-256, and say nothing about a JetKVM.
- **A field in the first message** that lists the ciphers.
  The handshake finds out the same.
- **The suites as a setting of str0m,** in the fork.
  It would replace `session/dtls.rs` with one more change to carry in the fork, in each of its crypto providers.
- **A stronger key exchange.**
  It has about the strength of AES-128 with every cipher, so AES-256 is for whoever needs that key length, and
  the documentation does not promise more.

## Consequences

- A choice can fail the connection: OS Services 1.0.0 has no AES-256 for the media.
- The setting ends at the viewer: what goes on to a TV is encrypted as AirPlay, Google Cast or Moonlight do it.
- A JetKVM offers all three to the client, so each choice works there.
  Firmware 0.5.12 has used each for the media.
  AES-256 for DTLS was tried with pion 4.2.1, the library of the firmware, and not on a device.
- Between two computers, AES-256 costs too little to measure: 2,634 µs of CPU time per megabit in the viewer
  against 2,519 µs with AES-128-GCM, where single runs of either were between 2,222 µs and 2,835 µs, at 40 Mbit/s
  on an Intel Core i7-7820X.
  OpenSSL needs 62 µs for the cipher alone, against 54 µs.

## References

- `crates/jetkvm-desktop-client/src/session/cipher.rs` and `dtls.rs`
- `nothing_weaker_than_the_cipher_connects` in `crates/jetkvm-desktop-client/src/session/mod.rs`
- `fn peer` in `src/direct/viewer.rs` of [OS Services](https://github.com/romnn/os-services)
