# 90. A computer can ask for a password besides the key

**Status:** accepted · **Date:** 2026-12-31

Extends [ADR 38](0038-each-side-knows-the-other-by-its-key.md), whose words, labels and rules hold here too,
and [ADR 56](0056-what-lets-somebody-in-is-off-at-first.md).
This is also the specification of what it adds to the exchange.

## Context

A key says which viewer connects, and not who sits at it.
With ADR 38 alone, a stolen laptop with a paired viewer, or a copy of its key file, is enough to control the
computer until somebody removes that viewer there.

## Decision

**The owner of a computer can set a password there, and then every viewer needs it besides its key.**
That holds for a viewer from the settings and for one that a code paired.
There is none until a command on that computer sets it:

```text
ipkvm-os-services --set-password
ipkvm-os-services --remove-password
```

The first asks for it twice and shows nothing of it, and also replaces an earlier one.
It is no argument and stands in no settings file, and nothing sets or removes it from the other side.
It has 1 to 1024 bytes of UTF-8, taken as they are.

**The viewer asks for it each time that somebody connects,** and only after the computer has proved its key.
It keeps it in memory for as long as that person goes on using this computer:

| Keeps it | Forgets it |
|---|---|
| a break in the network, a restart of the service, a change from the sign-in screen to the desktop | the person disconnects, or changes to another computer or to the list |
| the JetKVM stands in meanwhile | the person chooses the JetKVM |
| the question whether to take over from somebody | the password turned out to be wrong, or the computer has another key |
| | the viewer or the command ends |

A viewer that connects by itself opens no question.
It says that the computer wants its password, and the person asks for the direct way again.
The commands under `jetkvm-desktop machine` ask in the terminal, and fail without one.

**It protects the direct connection, all of it:** picture, input, clipboard, files, the shell and the sign-in screen.
A JetKVM at that computer is another way in with a password of its own, and `--set-password` says so.

### What the service stores

OPAQUE's registration of the password stands in the file `key`, beside the private key of the service:

```toml
key = "private_pair_…"
password = "…"
```

Without a password, the file is the one line of ADR 38.
A service from before this cannot read the other form, and refuses to start instead of letting viewers in without
the password.
So does a service whose file is broken.
`password` is base64 of OPAQUE's server setup and then its password file.
Each `--set-password` makes both anew, plays both parts of the registration by itself, and keeps the private key.

A service that runs looks at the file as it looks at its lists, and disconnects whoever is connected when the
password was set or changed.

### The messages

A viewer that is known, or that a code has just paired on this connection, sends its offer as before.
What it signs has one more field:

| `password` in the offer | |
|---|---|
| missing | a viewer from before this |
| `{}` | it can send one, and has none |
| `{"message": …}` | KE1 of OPAQUE, 96 bytes in base64 |

Without a password on the computer, nothing else changes, and an older service ignores the field.
With one, the service looks at the offer in this order, and nothing of it is used before the last step:

1. The key and the signature, as before.
   A stranger is refused as before and learns nothing of a password.
2. Without the field, it closes with 1011 and "This computer asks for a password. Update jetkvm-desktop to connect".
   With `{}`, its signed answer has `passwordRequired: true` in place of `sdp` and `occupied`, and ends the
   connection.
3. With KE1, it counts a try, and refuses one that comes too early with a signed answer that has `retryAfter`, the
   seconds until the next one.
4. Otherwise it goes on:

```text
           the viewer                                    the service
 5   offer with KE1       ──>
 5a                       <──  password
 5b  password             ──>
 6                        <──  answer
```

**5a. `password`** has `message`, KE2 with 320 bytes, and `signature`, the service's, both in base64.
**5b. `password`** has `message`, KE3 with 64 bytes in base64.
The answer is as before, also with `occupied`: who is there is told only to somebody with the password.

`H` is the SHA-512 of the offer's `signed` text, as sent, and `K` the bytes of KE2:

```text
OPAQUE's context   E("os-services-direct/1 password", M, V, H)
the service signs  E("os-services-direct/1 password", M, V, H, K)
```

So a proof counts for one offer alone, with its certificate, its `takeOver` and its `ifFree`, and the viewer takes
KE2 only from the computer that it expects.
Another KE1 for another offer needs the password again, which the viewer has in memory.

OPAQUE is that of ADR 38 with these two differences:

| | |
|---|---|
| Key stretching | Argon2id 1.3 with 64 MiB, 3 passes and 4 lanes, 64 bytes, on the viewer |
| Credential identifier | `os-services-direct/1 password` |

The ten seconds for the whole exchange stay.
Nobody types meanwhile, as the question comes between two connections.

**A code still pairs by itself.**
When the computer has a password, the pairing ends with a signed answer that says `passwordRequired`, as it can end
with `occupied`, and the viewer asks as for any other connection.
Whoever can have a code shown on that computer could also set its password.

### Wrong passwords

The service counts a try for each key of a viewer, as it sends KE2, because KE2 already tells the viewer whether the
password was right.
Five are free.
Then the viewer has to wait 5 seconds, and twice as long after each further one, up to 5 minutes.
A right password ends the count.
It is one count for all networks, and in memory only.

So who has stolen one viewer's key slows down that key and no other.
The way to stop them is to remove the viewer.

## What remains

- **A copy of the service's `key` file** allows guessing the password without the computer, slowed down only by
  Argon2id.
  Whoever has that copy has the computer's private key as well.
- **A restart of the service** starts the count anew.
  Nothing in the exchange can cause one.
- **An open viewer** that is connected, or tries to connect again, has the password in memory.
  Whoever sits down at it can go on.
- **Somebody who listens in the local network** sees that a password was asked for, by the messages.

## What was left out

- **The password of the account.**
  The service would have to check it in another way on each system, and the password would have to reach the
  computer.
- **A flag in the first message.**
  Strangers would read it, and somebody in between could make a viewer ask.
- **A file of its own for the password.**
  Without that file, or for an older service, the computer would be open without a word.
- **Passwords or exceptions for single viewers,** and a password in place of a key.
- **Counts that last,** which would need a file that is written at each try, also at the sign-in screen.
- **A token that spares the password for some days.**

## References

- `crates/jetkvm-desktop-pairing`, and `examples.json` and `examples.py` in its `tests`
- `src/direct/pairing` and `src/direct/newcomer.rs` of OS Services
