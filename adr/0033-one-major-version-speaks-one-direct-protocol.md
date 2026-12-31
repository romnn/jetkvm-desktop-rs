# 33. One major version speaks one direct protocol

**Status:** accepted, partly superseded by [ADR 38](0038-each-side-knows-the-other-by-its-key.md) · **Date:** 2026-12-27

Extends [ADR 26](0026-one-way-to-the-target-is-in-use.md) with a computer that the direct way does not
work with.

## Context

The viewer connects straight to [OS Services](https://github.com/romnn/os-services) on the target.
The two are installed on different computers and updated at different times, so an old one of either
meets a new one of the other.
Users have to know which versions work together, and whether an update asks something of them.

- **One version for both programs** would answer the first question, but each fix in one of them would
  force an empty release of the other.
- **A number of its own in the protocol** would be one more to move and to forget, and no user knows
  it: to say what to update, the viewer needs the versions anyway.
  OS Services already names its version in its first message.

## Decision

The three numbers of the viewer's version each say one thing:

- **Major: the protocol of a direct connection.**
  The viewer and OS Services have the same major version, and any two releases with the same one work
  together.
  It moves only for a change that an older release of either cannot take part in, and then in both.
  What an owner turns on can still keep older releases out, such as a password
  ([ADR 90](0090-a-password-besides-the-key.md)), if they are told to update.
- **Minor: a change that breaks something for users.**
  That is the command line, the environment variables, the settings file, or a behaviour or default
  that they rely on.
- **Patch: every other change**, new features included.

Both start at 1.0.0, so the first major version is the first protocol; the viewer's 0.1.0 was never
released.
The major version is all that the two share.
Each releases at its own pace, and [the record of OS Services][service] says the same for its side.

**The viewer checks, and OS Services does not.**
The viewer reads the version of OS Services before it says anything itself, so it knows both numbers,
whichever of the two is the older one.

- `Session::connect` compares them, after the first message and before the offer.
  Every direct connection passes there, those of the window and those of `jetkvm-desktop machine`, and
  nothing of the protocol that may have changed has been used by then.
- The version of a JetKVM is that of its firmware and is never compared.
- A version that cannot be read is no reason to refuse.
- The refusal names both versions and the program to update, such as "OS Services on the target is
  version 2.1.0 and this viewer is 1.0.3. Update the viewer."
  The JetKVM stands in as for any direct way that does not work, and the direct one comes back by itself after the update
  ([ADR 26](0026-one-way-to-the-target-is-in-use.md)).

## Consequences

- A change that keeps an older release out without anybody having turned something on costs a new major version of both
  programs.
  Whatever can be added so that an older one ignores it should be.
- The first message, with the version and the source in it, has to stay readable in every major version.
- After an update of OS Services, the direct way comes back by itself beside a JetKVM.
  Without one, the user presses <kbd>Reconnect</kbd> or starts the viewer again.
- OS Services gives its one place away only for an offer, so a viewer that refuses sends nobody away.

## References

- `check_protocol` in `crates/jetkvm-desktop-client/src/session/mod.rs`
- `another_major_version_is_not_used` in `crates/jetkvm-desktop/src/connection.rs`
- "Releases and the changelog" in [AGENTS.md](../AGENTS.md)

[service]: https://github.com/romnn/os-services/blob/main/adr/0001-versions-of-our-own.md
