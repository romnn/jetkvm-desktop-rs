# 55. The fastest way is the default, also where it sends more

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 9](0009-latency-first-reliable-on-every-machine.md), which puts the latency first and does not say
what it may cost, for both programs.

## Context

Again and again, there are two ways to do the same thing, and the faster one has a price: more data, a tear in
the picture, a library in C.
On a Mac, Apple's low-latency rate control keeps a stream of pictures of 3024x1964 at its bitrate, and takes
21.3 ms to encode one.
Without it, a picture takes 12.9 ms, and is 40 to 90 % larger than the bitrate allows
([os-services#128](https://github.com/romnn/os-services/issues/128)).

In a local network, and over a fast tailnet, bandwidth is not what runs out.
There, whoever works on the other computer should feel no difference to the one in front of them.

## Decision

- **The goal is 50 ms or less from an input to the picture that shows what it did,** in a local network.
  From far away, it is as little as the network allows.
- **Of two ways, the one with the lower latency is the default.**
  That it sends more data is no reason to hold it back.
- **What is sent has to fit through the network all the same.**
  The estimate of the network is compared with what the encoder really sends, and not with what it was asked
  for.
  Otherwise pictures queue up on a slow link, and the gain is lost there.
- **The other way is a setting where the network or taste can call for it,** as `tearing` is
  ([ADR 41](0041-a-picture-does-not-wait-for-the-display.md)).
  The Mac's encoder gets one too, for the way that sends less.
- **The library for the encryption is chosen by a measurement on each system,** by the latency that it adds.
  Pure Rust is no goal.
  It was one for the sake of cross-compiling, which works with OpenSSL too, linked into the program
  ([ADR 6](0006-releases-link-everything-they-can-statically.md)).
  A feature that builds with pure Rust is welcome, and never the default because of what it is written in.
- **A faster way has to be faster by a clear amount, measured,** to be worth the code that it takes.

## What was left out

- **The way that sends less as the default,** with the fast one as a setting.
  In the networks that this is for, data is not what is scarce.

## Consequences

- A connection that is paid by its volume, or shared with others, takes more than it would have to.
- On a Mac, OS Services still encodes with the slow rate control and has no setting for it
  ([os-services#128](https://github.com/romnn/os-services/issues/128)).
- **Each system keeps the encryption that it has:** Windows its own, Linux and macOS OpenSSL.
  Windows, and Linux on ARM, were compared on GitHub's computers in December 2026
  ([os-services#125](https://github.com/romnn/os-services/issues/125)), with a picture of 60,000 bytes and a keyframe
  of 1.1 MB in packets of 1,120 bytes, encrypted with AES-128-GCM and sent over the loopback.
  macOS and Linux on x86-64 were not measured again.
  Another one had to save 0.1 ms for a picture, 1 ms for a keyframe or 1 % of a processor core at 50 Mbit/s, and
  none came near that:

  | To encrypt and send | Picture | Keyframe |
  |---|---|---|
  | Windows on x86-64: its own | 0.358 ms | 7.25 ms |
  | Windows on x86-64: OpenSSL | 0.372 ms | 7.45 ms |
  | Windows on x86-64: AWS-LC | 0.353 ms | 7.13 ms |
  | Windows on ARM: its own | 0.331 ms | 6.17 ms |
  | Windows on ARM: AWS-LC | 0.329 ms | 6.16 ms |
  | Linux on ARM: OpenSSL | 0.410 ms | 8.10 ms |
  | Linux on ARM: AWS-LC | 0.395 ms | 7.92 ms |

  The encryption alone takes 0.02 ms of a picture.
- **A direct connection encrypts with AES-128-GCM by default, on every processor.**
  One without instructions for AES, such as that of a Raspberry Pi 4, has no such fast way.
  With these instructions switched off, a fast server processor took 0.36 ms for a picture and not 0.02, and a small
  board takes longer, which nobody has measured.
  Of the ciphers that str0m has for SRTP, AES-128-CM would take about a fifth less there, by calculation.
  That is not worth a second choice until somebody has tried such a board.
- There is no feature for pure Rust today.
