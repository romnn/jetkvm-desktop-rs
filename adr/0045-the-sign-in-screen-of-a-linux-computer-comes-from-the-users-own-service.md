# 45. The sign-in screen of a Linux computer comes from the user's own service

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 38](0038-each-side-knows-the-other-by-its-key.md) with whose list of viewers counts before sign-in.

## Context

OS Services normally starts with the desktop.
After a restart, somebody has to sign in at the computer before a viewer can reach it.
On Linux, OS Services can read the graphics card and use a virtual keyboard and mouse without a desktop
([os-services#126](https://github.com/romnn/os-services/issues/126)).

## Decision

- **An administrator can give one account access to the sign-in screen.**
  This is off by default and requires systemd.
  The command names the other accounts it finds and asks for confirmation.
- **The same user service starts at boot.**
  Enabling linger lets systemd start the account's services at boot and keep them running after sign-out.
  The direct service runs as that user, with the same port, key and list of viewers throughout.
- **The service starts again when the foreground session or its desktop changes.**
  Each run belongs to one desktop or to the sign-in screen.
  With a direct connection alone, the viewer reconnects by itself.
- **The account needs three rights.**
  It needs `ipkvm-capture` to read the screen and `ipkvm-input` to type and click.
  At sign-in, logind gives the graphics card to the greeter.
  A udev rule also lets the sole member of `ipkvm-sign-in` open the graphics cards of the first seat at any time.
- **Only viewers the account already knows can connect.**
  Before sign-in they get the picture and keyboard, and the mouse only when the service can verify that
  exactly one display is active.
  They cannot pair there or use desktop services.
  While another user remains signed in on that seat, the service withholds the picture and input.
- **With a JetKVM configured too, the viewer needs both keyboard and mouse for the direct connection.**
  With several active displays, OS Services shows the sign-in screen but cannot accept mouse input.
  After two seconds the viewer stops the direct connection until the user chooses **Reconnect**
  ([ADR 26](0026-one-way-to-the-target-is-in-use.md)).

## Other ways

- Running the network service as root would give a mistake in it the rights of root.
- A separate account for the sign-in screen would need a way to hand the port and viewer over to the desktop.
- Keeping the connection across sign-in would require each part that uses the desktop to follow it as it changes.

## Consequences

- Every program of the chosen account can read the screen even while another user is signed in.
  A program can also take the graphics card before the greeter does.
- Restoring desktop startup leaves the rights in place.
  Removing sign-in access restores the previous linger setting and removes the graphics rule, access list
  entries and `ipkvm-sign-in` group.
  Membership in `ipkvm-capture` and `ipkvm-input` remains.
  A program with the card already open can keep reading it until the computer restarts.
- The disk, home folder and network must be available before sign-in.
  A sleeping computer is out of reach, and Xorg with NVIDIA's own driver gives no picture at sign-in.
