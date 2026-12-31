# 91. A password can stand before the viewer, and encrypts its key

**Status:** accepted · **Date:** 2026-12-31

Extends [ADR 38](0038-each-side-knows-the-other-by-its-key.md).

## Context

Whoever gets at an unlocked laptop can start its viewer, and use all the access that it has.
Whoever copies its key file can prove from elsewhere that they are that viewer.
A computer that asks for a password still asks for it.

A window that asks for a password and compares it would stop the first alone, and leave the key readable on the disk.

## Decision

**A password of the viewer encrypts its private key, and to open the key is what unlocks the viewer.**
There is none until the user sets it:

```text
jetkvm-desktop --set-password
jetkvm-desktop --remove-password
```

When a password is set, both ask for it first.
`--set-password` then asks twice for the new one, and shows nothing of it.
The key stays the same, so nobody has to pair again.
When the viewer has no key yet, `--set-password` makes one and writes it encrypted from the outset.
A change of the file is one step for all processes, as in [ADR 90](0090-a-password-besides-the-key.md), and when it
fails, the earlier file stays.

- **The viewer asks once, when it starts,** before it looks for computers or connects to anything, a JetKVM included.
  It stays unlocked until it is closed.
  The viewer reads its key only then, and makes it at its first start, so a password that is set meanwhile locks no open
  viewer out.
  What connects or looks for computers takes the open key, so none of it can run before.
- **With a password set, the commands under `jetkvm-desktop machine` ask in the terminal,** and `--print-key` too.
  Without a terminal they fail and say why.
  `--yes` answers for the power action alone.
- **The file `key` is then an [age](https://age-encryption.org/v1) file** with a passphrase, in ASCII armor, and what is
  in it is the one line of ADR 38.
  The crate `age` reads and writes it, and slows down guessing with scrypt, at a cost of 2^18 on every machine.
  Left to itself, it would measure the machine, and a busy moment would give a weaker file.
  The viewer opens no file of a higher cost, as the memory for it doubles with each step, and says so.
  A file that does not open stays as it is, and the viewer stays locked: the password is wrong, or the file is damaged,
  which age cannot always tell apart.
- **A key file that is there and cannot be used keeps the viewer from starting,** also for a JetKVM, whether it is
  damaged, open to other users or a link to nothing.
  Nobody can tell whether such a file had a password, and a broken file must not take it away.
  Where there is none and it cannot be made, the viewer starts and reaches a JetKVM.
- **A `key` that is a link gets no password,** as the file that it leads to would stay as it is.
- **A viewer from before this cannot read that file** and does not replace it.
  It still connects to a JetKVM, which needs no key.
- **The viewer never saves the password,** and drops the one that opened the key at once.
  A text that was copied for the question stays local
  ([ADR 49](0049-one-clipboard-in-which-the-last-copy-counts.md)).
- **A forgotten password is lost.**
  To start over, the user removes the viewer from every computer that knows it, from the settings and from the paired
  ones, deletes the file `key`, and pairs or declares the new key.

It is off at first, as it protects only who wants to type it at each start.
It is not the password that a computer asks for ([ADR 90](0090-a-password-besides-the-key.md)), and either works
without the other.

## What it does not protect

- **A viewer that is open.**
  Whoever sits down at it can use it.
- **A copy of the key from before the password was set.**
  Whoever fears one starts over, as after a forgotten password.
- **A JetKVM, from another program.**
  Its web page and the file with its password, `password-file`, are not locked by this.
- **The lists beside the key,** with names, addresses and public keys.
- **Against somebody who controls the user's account,** and can wait for the password.

## What was left out

- **Locking again after a while or with the screen.**
  To lock the desktop is up to the system, though under X11 a viewer that holds the keyboard can prevent it
  ([ADR 62](0062-in-full-screen-the-keyboard-belongs-to-the-other-computer.md)).
- **The system's keychain.**
  It would open the key with the desktop's login, which is what this is there to add to.
- **A format of our own** for the encrypted file.

## References

- `crates/jetkvm-desktop/src/pairing/folder.rs`
