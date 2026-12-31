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
It is no argument and stands in no settings file, and the exchange has no message that sets or removes it.
It has 1 to 1024 bytes of UTF-8, taken as they are.

**The viewer asks for it each time that somebody connects,** and only after the computer has proved its key.
It keeps it in memory for as long as that person goes on using this computer:

| Keeps it | Forgets it |
|---|---|
| a break in the network, a restart of the service, a change from the sign-in screen to the desktop | the person disconnects, or changes to another computer or to the list |
| the JetKVM stands in meanwhile | the person chooses the JetKVM |
| the question whether to take over from somebody | the password turned out to be wrong, or the person pairs with another key in place of this computer |
| | the viewer or the command ends |

A viewer that connects by itself opens no question.
It says that the computer wants its password, and the person asks for the direct way again.
A command under `jetkvm-desktop machine` that needs the password asks in the terminal, and fails without one.

**It protects the direct connection, all of it:** picture, input, clipboard, files, the shell and the sign-in screen.
A JetKVM at that computer is another way in with settings of its own, and `--set-password` says so.

### What the service stores

OPAQUE's registration of the password stands in the file `key`, beside the private key of the service:

```toml
key = "private_pair_…"
password = "…"
```

Without a password, the file is the one line of ADR 38.
The other form needs both fields.
`password` is base64 of 320 bytes, as `opaque-ke` 4.0.1 writes them: 128 of its `ServerSetup`, which are the seed of
the OPRF with 64, the private key with 32 and a public key that stands in for unknown users with 32, and then 192 of
its `ServerRegistration`, which are the public key with 32, the masking key with 64 and the envelope with 96.
Each `--set-password` makes both anew, plays both parts of the registration by itself, and keeps the private key.

A change of `key` is one step for all processes, as that of `paired.toml`: a lock is held from reading it until the
new file has taken its place as a whole, with the same rights.
When it fails, the earlier file stays.

The service reads the file for each connection, again before it checks a proof, and about once a second while a viewer
is connected.
An exchange belongs to what the file had when it began.
Once the service has read that the password was set or changed, also to the same one, no exchange that began before gets
an answer, and the viewer that came by one is disconnected.
So is whoever is connected when the file has another key.
Where the password was removed and the key is the same, all go on.
The service closes with 1011 and "This computer has a new password" or "This computer has a new key".
**While the file is missing, broken or cannot be read, the service lets nobody in and keeps nobody connected,** also
strangers, whom it refuses before its first message.
What it says of the file has nothing of its content.
That holds for each run of the service, also for those that show the sign-in screen.

A service from before this cannot read the form with a password, and takes no connections when it starts with it.
One that already runs keeps its key in memory and knows nothing of the password, so it protects the computer only
once that service has ended.
On a Mac that also counts for the copy that shows the sign-in screen, which an administrator installs.
`--set-password` says that an older version has to be updated and restarted, and names it when it sees one run.
When there is no file yet, it makes the key and writes it together with the password.

### The messages

A viewer that is known, or that a code has just paired on this connection, sends its offer as before.
What it signs has one more field:

| `password` in the offer | |
|---|---|
| missing | a viewer from before this |
| `{}` | it can send one, and has none |
| `{"message": …}` | KE1 of OPAQUE, 96 bytes in base64 |

An older service ignores the field.
The signed text of an answer now holds exactly one of `sdp`, `occupied`, `passwordRequired`, which is `true`, and
`retryAfter`, a whole number of seconds from 1 to 300.
After the last two, the service closes the connection.

Without a password on the computer, the service answers as in ADR 38, also when the offer has KE1.
With one, it looks at the offer in this order, and uses nothing of it before the last step:

1. The key and the signature, as before.
   A stranger is refused as before and learns nothing of a password.
2. Without the field, it closes with 1011 and "This computer asks for a password. Update jetkvm-desktop to connect".
   With `{}`, it answers `passwordRequired`.
3. With KE1, it looks whether this viewer may try now, and answers `retryAfter` if not
   (see [Wrong passwords](#wrong-passwords)).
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
The answer after it says `sdp` or `occupied`.

`H` is the SHA-512 of `O` with 64 bytes, and `K` is KE2 with 320 bytes, after base64:

```text
OPAQUE's context   E("os-services-direct/1 password", M, V, H)
the service signs  E("os-services-direct/1 password", M, V, H, K)
```

So a proof counts for one offer alone, with its certificate, its `takeOver` and its `ifFree`.
Another offer needs a new KE1 and the password again, which the viewer has in memory.

**The viewer** checks the signature of 5a before it gives KE2 to OPAQUE, and sends 5b only when both fit.

- When the signature does not fit, the computer has not proved its key, and the next address has its turn.
- When the signature fits and OPAQUE refuses KE2, the viewer sends nothing more, forgets the password, says that it
  did not work, and tries it at no other address.
- `passwordRequired` and `retryAfter` end the search for the computer, as `occupied` does.
  After `retryAfter`, the viewer keeps the password, says how long to wait, and tries it again once that is over, unless
  the person cancels.
  A command says it and ends.
- After an offer with `{}`, it takes `passwordRequired`, `sdp` or `occupied`.
  After one with KE1, it takes 5a, `retryAfter`, `sdp` or `occupied`, and after 5b only `sdp` or `occupied`.
- A closing code alone never says that the password was wrong.
- 5a with a right signature proves the key of the computer as a signed answer does, so the viewer saves the address.
- `takeOver` counts for one offer, also when `passwordRequired` or `retryAfter` came back.
  The viewer asks the person again once it hears `occupied`.

**The service** checks KE3 against the exchange that made 5a.
Only then does it read the SDP, look at `takeOver` and `ifFree`, make a WebRTC peer, or say who has the place.
After a KE3 that does not fit, it closes with 1011, and whoever has the place keeps it.

OPAQUE is that of ADR 38, with the password of the computer in place of the eight digits and these two differences:

| | |
|---|---|
| Key stretching | Argon2id 1.3 with a salt of 16 zero bytes, 64 MiB, 3 passes and 4 lanes, 64 bytes, without a secret or other data |
| Credential identifier | `os-services-direct/1 password` |

The service stretches the password when it is set, and the viewer when it connects.
The ten seconds for the whole exchange stay.
Nobody types meanwhile, as the question comes between two connections.

**A code still pairs by itself.**
A code makes a viewer known, and with a password set, that alone gives it no access.
After message 4, the viewer sends its offer with `{}`, also when it has a password in memory, and the service takes
none with KE1 there, whether the computer has a password or not.
When the computer has a password, the service checks the key and the signature, saves the viewer, and answers
`passwordRequired`, and the viewer saves the computer after the check of that answer.
That ends the pairing, as `occupied` can.
`machine pair` is done then, and whoever goes on connects as a known viewer.
A viewer from before this gets its refusal before it is saved, and the code is used.

### Wrong passwords

KE2 already tells the viewer whether the password was right, so the service counts a try for the key of the viewer
before it sends KE2.
Nothing takes a try back when the connection ends without KE3.

- **The first five need no wait.**
  From the fifth on, the next one may begin after 5 seconds, then after 10, 20, 40, 80, 160 and at last 300, each
  measured from the try before.
- **A try that comes too early** gets `retryAfter`, with the seconds that are left, rounded up.
  It is not counted, and changes no wait.
- **A right KE3 ends the count** for that key.
  A new password does not.
- To look and to count are one step for all connections with that key.
  It is one count for all networks, in memory, by a clock that nobody sets.

So who has stolen one viewer's key slows down that key and no other.
The way to stop them is to remove the viewer.

## What remains

- **A copy of the service's `key` file** allows guessing the password without the computer, slowed down only by
  Argon2id.
  Whoever has that copy has the computer's private key as well.
- **A restart of the service** starts the count anew.
  No message of the exchange asks for one.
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
