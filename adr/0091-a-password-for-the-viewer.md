# 91. A password can stand before the viewer, and encrypts its key

**Status:** accepted · **Date:** 2026-12-31

Extends [ADR 38](0038-each-side-knows-the-other-by-its-key.md).

## Context

Whoever gets at an unlocked laptop can start the viewer and control every computer and JetKVM in its list.
Whoever copies the viewer's key file can do so from elsewhere, as that file is the viewer.

A window that asks for a password and compares it would stop the first alone, and leave the key readable on the disk.

## Decision

**A password of the viewer encrypts its private key, and to open the key is what unlocks the viewer.**
There is none until the user sets it:

```text
jetkvm-desktop --set-password
jetkvm-desktop --remove-password
```

Both ask for the password that is set now, and the first then asks twice for the new one.
The key stays the same, so nobody has to pair again.
When the viewer has no key yet, `--set-password` makes one.

- **The viewer asks once, when it starts,** before it looks for computers or connects to anything, a JetKVM included.
  It stays unlocked until it is closed.
- **The commands under `jetkvm-desktop machine` ask in the terminal,** and `--print-key` too.
  Without a terminal they fail and say why.
  `--yes` answers for the power action alone.
- **The file `key` is then a file of [age](https://age-encryption.org/v1)** with a passphrase, in its text form, and
  what is in it is the one line of ADR 38.
  The crate `age` reads and writes it, and slows down guessing with scrypt.
  A viewer from before this refuses such a file and does not replace it.
- **The password itself is stored nowhere,** and forgotten as soon as the key is open.
- **A forgotten password is lost.**
  To start over, the user deletes the file `key`, and pairs the new key with each computer, where they remove the old
  viewer.

It is off at first, as it protects only who wants to type it at each start.
It is not the password that a computer asks for ([ADR 90](0090-a-password-besides-the-key.md)), and either works
without the other.

## What it does not protect

- **A viewer that is open.**
  Whoever sits down at it can use it.
- **A copy of the key from before the password was set.**
  Whoever fears one deletes the key and pairs again.
- **A JetKVM, from another program.**
  Its web page and the file with its password, `password-file`, are not locked by this.
- **The lists beside the key,** with names, addresses and public keys.
- **Against somebody who controls the user's account,** and can wait for the password.

## What was left out

- **Locking again after a while or with the screen.**
  The desktop's own lock does that for all programs.
- **The system's keychain.**
  It would open the key with the desktop's login, which is what this is there to add to.
- **A format of our own** for the encrypted file.

## References

- `crates/jetkvm-desktop/src/pairing/folder.rs`
