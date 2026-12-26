# 28. Machines are found by asking them

**Status:** proposed · **Date:** 2026-12-26

## Context

Started without an address, the app shows the machines there are to connect to.
A JetKVM does not announce itself on the network, over mDNS or otherwise, and nothing announces itself
across a tailnet, which carries no multicast.

## Decision

- **The app asks each candidate for `/device/status`**, which a JetKVM answers without a login and
  without disturbing whoever is connected to it.
  OS Services answers it too, with `"source": "guest"`, which tells a computer from a JetKVM.
- **On the local network, the candidates are the 254 addresses around this computer's own.**
  A larger network is not searched as a whole: that takes minutes and looks like an attack.
- **On a tailnet, they are the computers that `tailscale status --json` lists as online**, at port 80
  and at 8080, where the instructions of OS Services put it.
  The command needs no key and no rights, unlike Tailscale's web API.
- **The search runs only while its window is open**, and again every 30 seconds.
- **The window ends before the viewer's opens**, on the same event loop.
  The viewer and everything behind it still start with one known target.

## Consequences

- A connection whose settings name it by a host name appears a second time under the address it was
  found at: before a login, a JetKVM says nothing that tells which one it is.
- A JetKVM in another subnet, or a computer at another port, needs its address typed in or a
  connection in the settings file.
- macOS asks for the Local Network permission as soon as the search starts.

## References

- `crates/jetkvm-desktop-client/src/discovery.rs`, `crates/jetkvm-desktop/src/picker.rs`
