# 37. An address without a port stays open until a device answers

**Status:** proposed · **Date:** 2026-12-28

## Context

A JetKVM listens at port 80 and OS Services at port 8080.
People know the name of a computer, such as `office` in their tailnet, but not which of the two runs
there or at which port.
Taking port 80 whenever none is named finds only a JetKVM.

## Decision

- **An address says only what it names.**
  Without a port it is shown, saved and compared without one, so `office` and `office:80` are two
  addresses.
- **Whatever connects to an address without a port first asks for the device,** with the question of the
  search ([ADR 28](0028-machines-are-found-by-asking.md)), at port 80 and at port 8080 at once.
  A connection to a port is not enough: another web server may be at port 80 of a computer that runs OS
  Services.
- **The first device that answers is taken.**
  The other port may be one that a firewall keeps silent, for which every connection would wait in vain.
  Two devices under one name would need a port, but on a tailnet each has a name of its own.
- **The answer holds for one connection.**
  Every attempt asks again, so a computer that is off, or runs OS Services later, is found once it is
  there.
- **A port that is named is taken as it is,** without the question.
- **The address of a direct connection means port 8080,** as only OS Services is behind it.

## Consequences

- A connection without a port takes two more round trips, for the question.
- A machine that the search found is in the list only as the connection that names it, with or without a
  port, by its IP address, its full name on the tailnet or its short one.
- A device at any other port needs that port in its address.

## References

- `crates/jetkvm-desktop-client/src/address.rs`, `crates/jetkvm-desktop-client/src/discovery.rs`
