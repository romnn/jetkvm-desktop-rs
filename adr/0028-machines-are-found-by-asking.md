# 28. Machines are found by asking them

**Status:** proposed, partly superseded by [ADR 29](0029-opengl-where-there-is-no-vulkan.md), extended by [ADR 38](0038-each-side-knows-the-other-by-its-key.md) · **Date:** 2026-12-26

## Context

Started without an address, the app shows the machines there are to connect to.
A JetKVM does not announce itself on the network, over mDNS or otherwise, and nothing announces itself
across a tailnet, which carries no multicast.

## Decision

- **The app asks each candidate for `/device/status`**, which a JetKVM answers without a login and
  without disturbing whoever is connected to it.
  OS Services answers it too, with `"source": "guest"`, which tells a computer from a JetKVM.
- **On the local network, the candidates are the addresses of each private network this computer is
  in**, or the 254 around its own where the network is larger.
  To search such a network as a whole takes minutes and looks like an attack.
  The one that leads to the internet comes first, as each network of containers or virtual machines takes
  seconds and rarely has a machine to find.
- **On a tailnet, they are the computers that `tailscale status --json` lists as online**, at port 80
  and at 8080, where the instructions of OS Services put it.
  The command needs no key and no rights, unlike Tailscale's web API.
  They are reached by the IP address that Tailscale vouches for: a name could lead elsewhere where
  another DNS than the tailnet's answers.
- **What was found stays where it is** while the window is open, and new machines come last.
  A list in order would move a row away under the pointer.
  One that a whole search does not reach says so in its place.
- **The window and the viewer are two stages of one event loop.**
  The viewer starts with one known target, as it does when that is named on the command line.
- **All windows share one instance of the graphics driver.**
  On Wayland, NVIDIA's crashes when one instance goes while another begins.

## Consequences

- A JetKVM that is in both networks shows once for each, and one that a connection names by a host
  name of the local network shows a second time under its IP address: before a login, it says nothing
  that tells which one it is.
  A computer with OS Services says its key, and shows once.
- A JetKVM in another subnet, or a computer at another port, needs its address typed in or a
  connection in the settings file.
- macOS asks for the Local Network permission as soon as the search starts.

## References

- `crates/jetkvm-desktop-client/src/discovery.rs`, `crates/jetkvm-desktop/src/picker/`,
  `crates/jetkvm-desktop/src/stages.rs`
