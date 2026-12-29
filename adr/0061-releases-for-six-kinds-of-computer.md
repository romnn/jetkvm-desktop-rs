# 61. A release is for six kinds of computer, and needs no account at Apple

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 9](0009-latency-first-reliable-on-every-machine.md) and
[ADR 6](0006-releases-link-everything-they-can-statically.md), for both programs.

## Context

A direct connection takes the viewer on one computer and OS Services on another, which can be of different kinds.
At first, OS Services had releases for Linux on x86-64 alone, and on a Mac one had to find an app and drag it into
place.

macOS gives an app the right to see the screen and to use the keyboard, and remembers it by who signed the app.
Signing with Apple's own certificates takes an account that is paid for each year.

## Decision

- **Every release of either program is for Linux, macOS and Windows, each on x86-64 and on ARM,** Macs with an
  Intel processor included.
  A release has all six or is not made.
- **One command installs it on Linux and macOS:** `brew install romnn/tap/jetkvm-desktop`, and
  `brew install romnn/tap/os-services`.
  Windows and everybody without Homebrew have the files of the release on GitHub.
- **Nobody handles an app on a Mac.**
  The viewer is a plain program.
  OS Services has to be inside an app, as macOS offers those permissions to nothing else.
  Homebrew puts it in place, and the user has the same command as on Linux.
- **OS Services is signed with a certificate that we made ourselves,** the same one for every release.
  macOS then takes a new version for the same app, and its permissions stay.
  A release without that certificate fails.
- **Without an encoder in hardware, the processor encodes,** on every system.
  It does that with OpenH264, in H.264.
  x264 and x265, which one would use with FFmpeg, are under the GPL, and H.265 takes the processor far longer.
- **What nobody could try on the real thing is built as well as possible and released,** and
  [a page of the documentation](../docs/content/docs/help/not-tried.md) says so.
  Waiting for each device would leave out most of them for good.

## What was left out

- **An account at Apple.**
  Everything that the programs need works without one.

## Consequences

- macOS refuses a program that was downloaded in a browser until the user allows it.
  Homebrew does that for them.
- If the certificate is lost, everybody has to allow the app once more.
  `docs/development.md` of OS Services says how to make one.
- A build of one's own has another signature, so macOS asks again after each.
- One case has no picture without the encoder of the graphics card yet: NVIDIA's own driver with X11
  ([os-services#146](https://github.com/romnn/os-services/issues/146)).

## References

- `.goreleaser.yaml`, and `packaging/` and `.github/workflows/build.yml` of
  [OS Services](https://github.com/romnn/os-services)
