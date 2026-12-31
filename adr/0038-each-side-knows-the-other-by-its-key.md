# 38. Each side knows the other by its key, and a code or a settings file makes the key known

**Status:** proposed, extended by [ADR 45](0045-the-sign-in-screen-of-a-linux-computer-comes-from-the-users-own-service.md),
[ADR 54](0054-a-name-or-an-address-means-one-machine-or-none.md),
[ADR 56](0056-what-lets-somebody-in-is-off-at-first.md),
[ADR 90](0090-a-password-besides-the-key.md) and [ADR 91](0091-a-password-for-the-viewer.md) · **Date:** 2026-12-28

Extends [ADR 26](0026-one-way-to-the-target-is-in-use.md) with asking before one viewer replaces another,
[ADR 28](0028-machines-are-found-by-asking.md) with what a computer says about itself, and
[ADR 33](0033-one-major-version-speaks-one-direct-protocol.md), whose first major version this is.

This is also the specification of the exchange.
Somebody who has only this text can write either side.

## Context

[OS Services](https://github.com/romnn/os-services), below *the service*, shows a computer straight to a
viewer.
It lets in whoever reaches it, and a newcomer replaces the viewer that is there with its first message.
In a tailnet that is every program and container on every computer; in a local network it would be every
guest and every hacked camera.
The WebSocket that sets a session up is not encrypted, so whoever sits in between can also exchange the
certificates that protect the session.

It has to be in 1.0.0.
Asking for a proof later would need 2.0.0, or a way in without one for older viewers.

## Decision

**Each side has a lasting key, and connects only with a key that it knows.**
That holds in a tailnet as well, and no setting turns it off.

A key becomes known in one of two ways, and nothing after that depends on which it was:

- **The user declares it** in the settings, by hand, with a script or with a dotfile manager.
- **A code pairs the two:** the computer shows it, and a person types it into the viewer.

### What each side stores

| | The viewer | The service |
|---|---|---|
| **Its own folder** | `jetkvm-desktop` in the user's data folder | `ipkvm-os-services` in the user's local data folder |
| `key` there | its key pair | its key pair |
| `paired.toml` there | the computers that a code paired | the viewers that a code paired |
| `code` there | | the last code that was shown |
| **The user's settings** | `jetkvm-desktop/config.toml` | `ipkvm-os-services/config.toml` |
| Declared there | `key` of a connection | `[viewers]` |

```toml
# The viewer's settings
[connections.office]
direct = ["office.example.ts.net:8080", "office.lan:8080"]
key = "pair_QHk2…"
```

```toml
# The service's settings
allow-terminal = true
reachable-from-local-network = true

[viewers]
laptop = "pair_u7Xc…"
```

- **Each file has one writer.**
  Neither program writes these lines of the settings, and nobody edits the files of the programs, so a
  dotfile manager never throws out what a code paired.
- **Known is what stands in either list.**
  The two are joined by the key, and a name in the settings counts before the one in `paired.toml`.
  To remove an entry from one leaves the other: a declared key is removed in the settings, a paired one
  with a command, which says so when the key is still declared.
- **The key pair is made for this alone.**
  Neither program reads, uses or changes anything in `~/.ssh`, and neither asks an SSH agent.
  Each makes its own Ed25519 pair when it first needs one and there is no file.
  Being asked to print the public key is such a need, so a script can collect it before the first start.
  A file that is there is used as it is, and a broken one is an error and never replaced.
- **Each program's folder is for its user alone,** and so are the files in it.
  On Linux and macOS, the programs create them so, close a folder that is open to others, and refuse a key or
  a list that others can get at.
  On Windows, the user's profile grants them to the user, the system and administrators.
  Nobody checks the rights of the settings: whoever can write there can write the user's other settings too.
- **A key stands for an account on a computer.**
  Two programs with the same key are one viewer, and so are a computer and its copy.
- **A change of `paired.toml` is one step for all processes:** a lock is held from reading it until the new
  file has taken its place as a whole.
  A missing one is empty, and a broken one is an error and never replaced.
  In the viewer, it keeps nobody from a JetKVM or a declared computer.
  Every other connection to a computer stops with that error, as "nobody is known" and "nobody can tell who is
  known" are two things: no other known computer passes for the one that the list may have.
- **An address of a computer is where to look, and never who it is.**
  The viewer resolves what the user typed or chose once, to a JetKVM or a computer with its key, and every
  later attempt and question is about that one.
- **An address in the viewer's `paired.toml` belongs to one computer, the last that proved its key there.**
  Only such addresses are saved, each as one host and port, and what was typed or found beside them is not.
  Any signed answer counts, in a pairing, for a session, and also when somebody else has the place.
  Where a computer proves its key at an address that another entry has, the address moves.
  The other entry stays, also without any, and the search finds that computer by its key.
  Each keeps its four latest.
- **Nobody chooses between several computers.**
  Where the addresses of a connection belong to two paired ones, it stops with their names, and its `key` in
  the settings decides.
  What a name or an address that is typed means, also with `--direct`, is in
  [ADR 54](0054-a-name-or-an-address-means-one-machine-or-none.md).
  A JetKVM beside the computer goes on.
  Which paired computer a connection meant once is not saved, as `key` says that already.
- **The service looks at both lists** for each offer, and about once a second while a viewer is connected.
  It then disconnects one that is in neither.
- **Missing settings are empty ones.**
  Settings that cannot be read or have a mistake, such as one key under two names, declare nobody.
  Whoever is connected then stays, so nobody who edits the file through the viewer shuts themselves out, and
  whom a code paired still gets in.
  Any other viewer is refused with 1011 and "The settings of OS Services on this computer have a mistake in
  line 4".
- **`allow-terminal` lets a viewer open a shell, and `reachable-from-local-network` lets one in from there,**
  at the private IPv4 address of each interface that has a default route.
  There it takes callers only from the subnet of the address that they reached, and never the computer itself.
  Both are `false` without a line, and count from the next start of the service.
- **In the viewer's settings, `direct` is a computer with OS Services,** as one text or as a list that is not
  empty, and `key` belongs to it.
  `address` is a JetKVM.
  A connection has at least one of the two, and a `key` only with `direct`.
  A `key` that is broken refuses the connection, and one that is declared counts before a paired one.
- **A settings file that the viewer merely found,** in the folder it was started in, declares no keys.
  It may be someone else's.

### A key as text

A public key is `pair_` and its 32 bytes in base64url without padding, 43 characters, in messages, in files
and on the screen.
The file `key` holds `private_pair_` and the 32-byte Ed25519 seed in the same way.
White space at its end does not count.
Each key has one text alone: the unused bits at the end are zero, and nothing else is read.
A program that makes a key pair tries until the text of the public key has no `-`, so that a double click
marks all of it.
A key with one is as good.
Neither text looks like an SSH key, so nobody pastes the wrong one, and a program refuses a private key where
a public one belongs.
A public key has to be the canonical encoding of a point that is not of small order.

### The messages

A connection is one WebSocket at `/webrtc/signaling/client`; the service refuses one whose request has an
`Origin`, which only web pages send.
Each message is one text message with a JSON object `{"type": …, "data": …}`.

```text
           the viewer                                    the service
 1                        <──  device-metadata
     only to pair:
 2   pair                 ──>
 3                        <──  pair
 4   pair                 ──>
     always:
 5   offer                ──>
 6                        <──  answer
```

A viewer that is known needs 1, 5 and 6, as many as without any keys.
One that pairs sends 5 right after 4.

- **Lengths are in bytes of UTF-8.**
  Messages 1 and 2 have 4096 at most, the others 65,536.
- **An unknown type or field is ignored** and changes nothing, so a minor version can add some.
- **These end the connection:** a known type at another place in this order, a field that is missing or
  malformed, and a known one that is there twice.
  `null` counts as missing.
  After the answer, nothing counts but the closing of the WebSocket.
- **Base64** is the standard alphabet with padding, and lengths are those of the bytes in it.

**1. `device-metadata`**

| Field | |
|---|---|
| `deviceVersion` | the version of the service, such as `1.0.0` |
| `source` | `guest` |
| `key` | the public key of the service |
| `name` | what the computer calls itself |
| `challenge` | 32 random bytes in base64, new for each connection |

A name, here and below, has 1 to 64 bytes and no control characters.

**2. `pair`** from the viewer

| Field | |
|---|---|
| `key` | the public key of the viewer |
| `name` | what the viewer calls itself |
| `message` | KE1, the first message of OPAQUE, 96 bytes in base64 |

**3. and 4. `pair`** have one field, `message`: KE2 from the service, 320 bytes in base64, then KE3 from the
viewer, 64 bytes in base64.

**5. `offer`** and **6. `answer`**

| Field | |
|---|---|
| `key` | the public key of the viewer, only in the offer; after a pairing the same as in message 2 |
| `signed` | a JSON object, *as text in a string* |
| `signature` | the Ed25519 signature in base64, 64 bytes |

What is signed is that text, byte for byte, so no two programs have to agree on how to write JSON.
In an offer, it holds:

- `sdp`: the session description, as text and not in base64.
- `takeOver`: the key of the viewer whose place this one takes, only when the user agreed to that.
- `ifFree`: `true` when the viewer comes only if nobody is there, not even another one with the same key.
  OS Services 1.0.0 does not know it.

In an answer, it holds exactly one of:

- `sdp`: the session description.
- `occupied`: an object with the `name` and the `key` of the viewer that is connected.
  The service then closes the connection.

An SDP already has the one address of each side, so no messages with candidates follow a direct offer, and
one that comes is ignored.

### What is signed

`E(a, b, …)` is each part after the other, each preceded by its length in bytes as an unsigned 64-bit
big-endian number.
Labels are ASCII, without a zero at the end.

- `M` and `P` are the messages 1 and 2 as they were sent, each the whole text with the outer object.
- `V` is the viewer's public key, its 32 bytes.
- `O` and `A` are the texts in `signed` of the offer and of the answer, after the outer JSON is decoded.

```text
the viewer signs   E("os-services-direct/1 offer",  M, V, O)
the service signs  E("os-services-direct/1 answer", M, V, O, A)
OPAQUE's context   E("os-services-direct/1 pair",   M, P)
```

Signatures are Ed25519 of RFC 8032 without a prehash or a context.
The check refuses an S that is not reduced and points of small order, as `verify_strict` of `ed25519-dalek`
does.

- **An offer counts for one connection to one computer,** as `M` holds the service's key and challenge.
- **An answer counts for one offer.**
  So each attempt to connect, also the one after `occupied`, makes a new offer with a new DTLS key and
  certificate, and no offer is sent twice.
  The viewer needs no challenge of its own then.
- **The keys protect the session through the certificates.**
  Each side takes the other's SHA-256 fingerprint from the signed SDP alone, and compares it with the
  certificate that DTLS shows before it takes or sends any application data.
  A fingerprint that is missing or another one ends the session.

### Pairing

It is OPAQUE-3DH of [RFC 9807](https://www.rfc-editor.org/rfc/rfc9807.html).

| | |
|---|---|
| OPRF and group | ristretto255 with SHA-512 |
| KDF, MAC, hash | HKDF, HMAC and SHA-512 |
| Key stretching | none, the identity function |
| Identities | none given, so OPAQUE uses its own keys |
| Credential identifier | `os-services-direct/1` |
| Password | the eight digits of the code, in ASCII |

What OPAQUE calls a registered client is here the code, whoever types it.
The service plays both parts of the registration by itself, once for each code, with a new key and a new
seed.
It keeps the result in memory, and every try of that code uses it.
The session key of OPAQUE is not used.

What pairing proves is that whoever sent `V` and whoever sent the key in `M` both know the code, as both
keys are in the context.
The two keys prove everything after it, so pairing needs to know nothing of certificates.

- **A code** is eight random digits from 0 to 9, valid for two minutes, three tries and one viewer.
  Spaces and dashes in what a person types are dropped.
- **A command shows it,** also over SSH, and the setup shows the first one with it.
  The command writes the file `code` as a whole, shows the code and its end, and is done.
  The file is one line, the code and its end in seconds of Unix time:

  ```text
  00427183 1861588920
  ```

- **The service only reads that file,** for messages 2 and 4.
  A code is valid while its end is ahead, by two minutes at most.
  Another content of the file is another code, and ends all tries of the one before.
  Which code has had its tries or its viewer, the service remembers in memory.
- **A try counts as soon as a valid KE1 has come,** before KE2 goes out, as KE2 already tells whether the
  code was right.
  After the third, nobody can begin; whoever has begun may finish while the code is valid.
- **The viewer has the code before it connects to pair,** so nobody types while a connection waits, and it
  never pairs again by itself.
- **The signed answer ends the pairing,** also one that says `occupied`.
  The service saves the viewer after the check of its offer and before the answer, and the viewer saves the
  computer after the check of the answer.
  A second viewer of the same name gets another one, and one that is known already keeps its entry.
  A key that the new one replaces stays until the new one is saved.

A pairing that stops halfway leaves this behind, and another code always mends it:

| What happened last | The code | The service | The viewer |
|---|---|---|---|
| KE3 was right, and no valid offer came | used | knows nobody | knows nothing |
| the service could not save; it answers with 1011 and replaces nobody | used | knows nobody | knows nothing |
| the answer got lost, or the viewer could not save and says so | used | knows the viewer | knows nothing |

### What each side checks

The viewer:

1. **Before any request, what it expects.**
   A connection with a known key is a computer with OS Services, for good.
   The viewer has no login for it and never sends one, or a cookie, whatever answers there.
2. **In message 1, first the major version** (ADR 33).
   The path, the form of the message, its limit of 4096 bytes, `deviceVersion` and `source` stay in every
   major version, and nothing else is looked at before.
   So an older viewer can still tell its user to update when a 2.0.0 answers.
   A computer whose version cannot be read is refused, unlike in ADR 33.
3. **Then the key.**
   When it expects one, another key does not count, and neither does an answer without a key: "This may not be
   office. Somebody else may answer in its place, or OS Services was installed anew there."
   The user can pair again, which replaces a paired key.
   When it expects none, as at an address that was typed, a key that it knows is that computer, and the one it
   expects until the user connects to something else.
   With any other it asks for a code.
   It tries the addresses of a computer 250 ms apart, so that the address at home holds up nothing in another
   network.
   Those that the search found come after the saved ones, as anybody there can claim a key.
   Only a signed answer ends this: where something else answers, or somebody who cannot prove the key, the
   next address has its turn, in a pairing too.
   Where any known computer would do, the first that names its key is the expected one from then on, for the
   other addresses and for the next attempts, and what a stranger answered before is over.
   The viewer says "This may not be office" only when the computer is at none.
   A router can give the address of a computer to another one.
   So once the computer has proved its key, the viewer does not look for it any more where something else
   answered, and it is only unreachable when its network goes.
4. **In pairing, KE2.**
   If it does not fit, the viewer sends nothing more and says that the code is wrong.
   Somebody in between would look the same.
   No other address gets that code, as one computer at two addresses would count two of its three tries.
   With the next one that the user types, this address comes last.
5. **In the answer, the signature,** and only then what is in it.

The service:

1. **For message 2, whether a code is valid,** and then counts the try.
2. **For message 4, whether that same code is still valid,** and whether KE3 fits.
   The code is then used, whatever comes after.
3. **For the offer, whether `V` is known,** or the key of message 2 on this connection, whose pairing
   succeeded, and then the signature.
   After a message 2, no other key counts, known or not.
   Until both hold, it does not read the SDP, makes no WebRTC peer and lets go of nobody.
4. **When it gives the place away, whose place it is.**
   It looks at its lists for the offer and not again here, as the thread that sends the picture opens no
   files, where a slow disk would stop it.
   A viewer that is removed in between has the place until the next look, about a second later.

All of this has to be done ten seconds after the connection came, up to the answer.
Those ten seconds are measured with a clock that nobody sets, unlike the end of a code.

When a check of the service fails, it closes the WebSocket with one of these codes.
Nothing signs them, so the viewer shows them, and one never changes what it has saved, replaces anybody or
begins a pairing.

| Code | Why | What the viewer does |
|---|---|---|
| 4401 | the viewer is not known, or its signature does not fit; also when it was removed | says that the computer does not know this viewer, and offers to pair |
| 4403 | no code is valid: none was shown, it is too old or used, or its tries are | says how to have one shown |
| 4409 | another viewer took the place | says so, and offers to connect again |
| 1011 | anything else, with a sentence for the user | shows that, and tries again later if it was not pairing |

After the first three, the viewer takes no place and asks no question by itself.
It tries again for a free place ([ADR 26](0026-one-way-to-the-target-is-in-use.md)).

### Asking before taking over

The service has one place, for all its networks together.

- **It is free, or the same key has it:** the newcomer gets it.
  A device that comes back after a break in the network finds its own place, without a question.
- **Somebody has it, and the newcomer said `ifFree`:** it gets `occupied`, also where the key is the same.
  So a viewer that comes back by itself after it was replaced leaves the place to whoever has it.
- **Another key has it, and `takeOver` names that key:** the newcomer gets it.
- **Another key has it otherwise:** the newcomer gets `occupied`, and nothing changes for the one before.

So only a known viewer learns that somebody is there and who, and the service lets it replace nobody else
than the one it names.
That a person was asked is up to the viewer:

- **Somebody who starts to connect,** or asks for the direct way, sees "tablet is connected to office" and can
  take over.
  The viewer then connects again, with `takeOver` in the first offer that it makes and in no other.
  An offer whose answer gets lost may have worked, and somebody else may be there by the next.
  The consent also ends when the user chooses the JetKVM meanwhile.
  Until there is an answer, and no longer, the JetKVM of that computer does not begin to stand in, as two
  people would then control it at once.
  Whoever says no has the JetKVM, or else the viewer stays open with the reason and a button that connects
  anew.
- **A viewer that connects by itself** never sends `takeOver` and asks nobody.
  When it hears `occupied`, the side window says who is there, and it asks again with `ifFree` until the place is free.
  A JetKVM that is in use stays so meanwhile.
- **Whoever was replaced and wants the place back** connects without `takeOver`, and is asked as above if
  somebody has it by then, whom the answer names.
- **A `machine` command** fails and names who is there.
  With `--take-over`, it connects again as a person's click does.

The one who is replaced learns by whom through its session, which is encrypted, on the channel for calls:

```json
{"jsonrpc": "2.0", "method": "otherSessionConnected", "params": {"by": "tablet"}}
```

Then the service closes the WebSocket with 4409, and waits for neither to arrive.
Whichever comes first ends the session, so the name can be missing.

### What a stranger can learn and cause

`GET /device/status` answers without a proof, so that the viewer finds computers, and so does message 1.

```json
{"isSetup": true, "source": "guest", "key": "pair_…", "name": "office"}
```

The service leaves out `key` and `name` when the `Host` of the request is not an IP address.
The viewer asks by address, and a web page that gets at the answer by pointing its own name here cannot.

- **A stranger learns** that this is OS Services, its version, its key and its name.
  The key and the name are there so that the list shows each computer once and by its name.
  They are hints: only a signature or a pairing proves the key, and nothing is saved because of a hint.
  The key lets somebody recognize a computer in another network.
- **By trying to pair, it learns** whether a code is valid.
- **It is not told** whether a certain viewer is known, nor whether somebody is connected.

It can cause:

- eight open connections of ten seconds each in every network, which keep new ones from there out for as long
  as somebody goes on with it;
- the three tries of each code to run out, in all networks together, which prevents pairing as long;
  declared keys need no pairing;
- three answers of OPAQUE for each code, and for each connection one check of a signature if it has
  overheard the public key of a known viewer.

It cannot make the service store anything but lines in its log, or show a dialog.

### Which attacks remain

- **Guessing:** 3 in 100 million for each code, and one guess for a fake service each time that somebody
  types a code for it.
- **Somebody in the network can listen to the messages above.**
  They hold public keys, names of devices, addresses and what ICE uses as a password.
  The code is not in them, nor anything to test it with, and the session itself is encrypted.
  In the local network, they can also end a connection with forged packets, as the WebSocket is not encrypted.
- **Somebody in between can end or prevent any connection,** and forge the closing codes and message 1.
  That can show a wrong reason to the user, and gives no access.
  Who only claims the key of a computer at an address of their own does not keep the viewer from it.
- **Whoever has a private key that is not encrypted is that device** until the key is removed.
  A password of the viewer encrypts its key file ([ADR 91](0091-a-password-for-the-viewer.md)), and one of the
  computer has to be proved besides the key of the viewer ([ADR 90](0090-a-password-besides-the-key.md)).
  A viewer that had the input or a terminal can have copied the service's own key.
  Whoever removes it for that reason replaces the service's key as well, and pairs the others anew.
  That file also holds what checks the password of the computer, so they set the password anew before they let viewers
  in again.
- **Whoever controls the user's account** on either computer has its keys, its lists and the code.
- **A known viewer has all that the service offers.**
  There are no lesser rights.

### One implementation for both sides

The crate `jetkvm-desktop-pairing` in this repository has both roles.
Text goes in and text comes out; it opens no connection and no file, and knows no str0m and no clock.
The service takes it as a git dependency at a fixed revision, as both programs take str0m.
Its tests have fixed examples, which another program made from this text alone, and which say whether a later
revision still speaks the same.
The order is in its types, as each step gives the next: the service gets an offer that it can answer only from
a check of its lists or a pairing, and of the signature, and the viewer can make one only to a computer whose
key was compared or that knows the code, and take over only from somebody it was told about.

`opaque-ke` does OPAQUE and `ed25519-dalek` the signatures, with random bytes from the system.

## What was left out

- **A setting that trusts a tailnet.**
  Its wrong position is one that nobody notices: everything works, for the container as well.
- **Stretching the code** with Argon2, as RFC 9807 recommends for passwords.
  It slows down whoever has got hold of the service's record.
  Here that is in the memory of a process of the user, for two minutes, beside a file with the code itself.
- **The certificates' fingerprints in the pairing.**
  The keys that it introduces sign the SDP that has them, right after it, as in every later session.
- **A message that the pairing worked.**
  The signed answer says it.
- **A lasting DTLS certificate as the key.**
  It would prove itself only after the service had made room for the newcomer.
- **Hiding names from listeners.**
  It would take a second encrypted channel, for what a computer's DHCP request tells the same network.
- **Accounts, certificates of an authority, and rights for single viewers.**
- **A password in place of a key,** and a field for other ways to pair.
  Declared keys do the same without a secret, and nobody can go on guessing at them.
  Another way would be a message of its own.
  Besides the key, a computer can ask for a password ([ADR 90](0090-a-password-besides-the-key.md)).
- **Another algorithm to choose from.**
  A new one is a new major version.

## Consequences

- With each other's public keys in their settings, two computers never pair, and those files hold no secret.
- A computer that was installed anew has to pair again, unless its key file was kept.
- `--terminal` is no longer an option of the service.
- A restart of the service forgets the tries of a code, which nobody from outside can bring about.
- The stand-in for a device, `jetkvm-desktop-device`, has to speak this as well.

## References

- `crates/jetkvm-desktop-pairing`, and `examples.json` and `examples.py` in its `tests`
- `src/direct/newcomer.rs` and `src/direct/viewer.rs` of OS Services
- [RFC 9807](https://www.rfc-editor.org/rfc/rfc9807.html), OPAQUE,
  [RFC 8032](https://www.rfc-editor.org/rfc/rfc8032.html), Ed25519, and
  [RFC 8122](https://www.rfc-editor.org/rfc/rfc8122.html), fingerprints in SDP
