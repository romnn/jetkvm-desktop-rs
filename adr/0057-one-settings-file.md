# 57. One settings file, with names that say what they mean

**Status:** proposed · **Date:** 2026-12-29

## Context

The viewer had options on the command line and a few switches in its window, which it forgot when it was closed.
Different JetKVMs and computers need different settings, such as a cheaper scaling for one.
Many people keep such files with a dotfile manager, on several computers and sometimes in public.

## Decision

- **One TOML file has every setting of the viewer.**
  Nothing heavier, such as a database, is worth it for a handful of values.
  What only the programs write is elsewhere ([ADR 38](0038-each-side-knows-the-other-by-its-key.md)).
- **A setting counts for every connection, and one below `[connections.NAME]` for that one.**
  The command line counts before both.
- **One file is read, the first that is there:** the one named with `-c`, `jetkvm-desktop.toml` in the working
  directory, then the user's own, `~/.config/jetkvm-desktop/config.toml`.
  They are never merged, so it is clear where a setting comes from.
- **What the user changes in the side window is saved there,** for the connection if the file has it.
  Every comment and every other line stays as it was, so the file is written with `toml_edit`.
- **The name of a setting says what it does and for which computer,** to someone who has not read the
  documentation.
  So it is `reachable-from-local-network`, as `local-network` could also mean to show the others there.
  It is `share-clipboard-passwords`, as `share-passwords` could mean those of a login, and `allow-terminal`, as
  `terminal` does not say whose.
- **A key that this version does not know is ignored and named in the log,** so one file works across
  versions, as with dotfiles shared between computers.
  A value that cannot be read is an error, which names the line.
- **No secret is in the file,** so it can be public.
  `password-file` names another file, and a public key stands in the line itself, as it is short.
- **The settings of OS Services follow the same rules,** except that no program ever writes them.

## What was left out

- **A file that the app only reads.**
  A change in the side window would last only until the app is closed.
- **The folder that macOS has for settings, `Application Support`.**
  It is hidden from people, and the path would be another one than on Linux.
- **Paths to files with public keys.**
  Each computer would need one more file for each of the others.

## Consequences

- A file in the working directory replaces the user's own as a whole, also what it does not mention.
  It may be someone else's, so it cannot name keys, a password file or a broker that gets the login, nor turn on
  what [ADR 56](0056-what-lets-somebody-in-is-off-at-first.md) has off.
- To give a setting another name breaks the file of whoever uses it, which takes a minor version
  ([ADR 33](0033-one-major-version-speaks-one-direct-protocol.md)).

## References

- `crates/jetkvm-desktop/src/config.rs`
- `src/direct/pairing/settings.rs` of [OS Services](https://github.com/romnn/os-services)
