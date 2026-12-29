# 56. What lets somebody in or gives something away is off until its owner turns it on

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 38](0038-each-side-knows-the-other-by-its-key.md) to a JetKVM and to the clipboard.

## Context

A viewer that is known has all that the service offers, as there are no lesser rights (ADR 38).
So each thing that not everybody needs is one more that a stolen laptop can do.

- **A shell** needs no picture and works while the screen is locked.
  Behind a JetKVM, only the JetKVM's own setting decided on it, and the computer had no say.
- **The local network** is every network that the computer joins, also that of a hotel.
- **The clipboard** goes to the other computer by itself, so nobody decides for each text that they copy, and
  one of them can be a password.

## Decision

- **Without a line in the settings, the answer is no,** for each of these:

  | Setting | Of | Allows |
  |---|---|---|
  | `allow-terminal` | OS Services | a shell on this computer |
  | `reachable-from-local-network` | OS Services | viewers from the local network, which still have to be known |
  | `share-clipboard-passwords` | the viewer | to send a text that is marked as secret |

- **`allow-terminal` counts for every way,** directly and behind a JetKVM.
  There, the JetKVM's own setting has to allow it as well.
- **The line is on the computer that it opens,** or that has the secret.
  No message turns it on from the other side, and no program writes it.
- **A text that a password manager marks as secret stays where it was copied.**
  When the mark cannot be read, the text counts as secret.
  In the other direction, OS Services never gives such a text away, and no setting changes that.
- **What was refused is said, with what allows it.**
  A banner over the picture says that a password was not shared and that the settings file can allow it, as
  nobody looks at the side window while they work.
  A command for a shell says which setting is missing.
- **Settings that cannot be read allow nothing,** and a settings file that the viewer merely found, in the folder
  it was started in, cannot turn on `share-clipboard-passwords`.
  It may be someone else's.

## Consequences

- The terminal in a JetKVM's web page is off too until the computer allows it, also for those who used it before.
- Only the mark says that a text is a password.
  A manager that sets none, or a desktop that loses it, as wlroots does for a program under Xwayland, lets it
  through.
- Something new that opens a computer or gives something away starts like these.

## References

- `src/direct/pairing/settings.rs`, `src/session/mod.rs` and `src/services/clipboard.rs` of
  [OS Services](https://github.com/romnn/os-services)
- `crates/jetkvm-desktop/src/clipboard/`, `crates/jetkvm-desktop/src/guest.rs`, `Settings` in
  `crates/jetkvm-desktop/src/config.rs`
