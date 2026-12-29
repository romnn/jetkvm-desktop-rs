# 54. A name or an address means one machine, or none

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 38](0038-each-side-knows-the-other-by-its-key.md), whose rule that nobody chooses between
several computers it carries over to everything that the user can name a machine with.

## Context

The user names a machine with one text: on the command line, in the field of the list, with `--direct`, and
for the `machine` commands.
That text can be any of these:

- the name of a connection in the settings file,
- an address of one, which is that of its JetKVM or that of its computer,
- the name under which a code paired a computer,
- an address where that computer proved its key,
- an address that nothing knows.

What it means decides more than where to connect: which computer gets a shell or loses its power, and which
settings count, `cipher` among them ([ADR 43](0043-the-cipher-is-the-weakest-one-that-counts.md)).

Version 1.0.0 looked in one place after the other, and the first that matched won.
Whatever the order was, some text went wrong in it, and nothing said so:

- The name of a paired computer hid the address of a connection, and the other way round.
- A computer that a connection has started without the settings of that connection, when it was named by the
  name it was paired under or by the address in `direct` beside a JetKVM.
- `--direct` took only the key of what it found, and lost that key when the address was a new one.

## Decision

**A text means one machine that the viewer knows, or an address that nothing knows.
Where it could mean two, nothing starts, and the viewer says what starts each of them.**

### The list

- **There is one list,** which `Config::machines` makes.
  Everything that asks what a name, an address or a key stands for reads it: the command line, the field and
  the rows of the window, `--direct`, `machine pair`, and what a code has just paired.
- **An entry is one machine:** a connection in the settings, or a paired computer that no connection has.
- **A connection has the paired computer with its `key`.**
  Without a `key` in the settings, it has the one that a code paired at an address in `direct`.
  That computer is no entry of its own then, and the connection is also at every address where the computer
  proved its key, after those in the settings.
- **Who belongs to whom is decided once,** as the list is made, and the entry keeps it.
  No question works it out again.
- **The lookup hands on the entry itself,** with its paired computers, and how the text named it: by the
  name of its connection, by the address of its JetKVM, by the name that its computer was paired under, or
  by these addresses of its computer.
  Whatever goes on from a text reads the rest there: nothing parses the text again, and nothing searches the
  pairings again.
- **A connection that could be two computers is unresolved** (ADR 38).
  It has both of them, neither is an entry of its own, and whatever names one of them gets the message that
  `key` decides.
  Its JetKVM goes on.
- **A JetKVM belongs to no pairing.**
  It has its own address and nothing else, also where a computer proved its key at that address once.

### What a text names

- **The exact name of a connection wins over everything else.**
  It is the one text that the user chose, and it is unique in the file, so it is the way out of every conflict.
  It does not make a computer known: a direct connection without a `key` still needs the list of the paired
  computers, and one computer there.
- **Without such a name, a text names every entry** that has it as an address, or whose computer was paired
  under that name.
  One entry is the answer, and none makes the text an address that nothing knows.
- **Two entries are a conflict,** also where they are the same computer, as two connections can have different
  settings for it.
  The error names each of them with a text that starts it alone, which the viewer has looked up before it says
  so.
- **The address of a JetKVM means the whole connection.**
  The address of the computer beside a JetKVM, or the name it was paired under, means the computer alone, with
  the settings of the connection and without the password of the JetKVM.
- **Space around a text does not count,** and it is taken off in one place.
  A name counts as it is written, while an address has no capitals: `Office` is neither the connection nor
  the paired computer `office`, but it is the host `office`.

### Without a key

A connection without a `key` and a paired computer are the same where that computer proved its key at an
address of the connection.
Where none did, the connection takes any computer that the viewer knows (ADR 38), and a paired computer
elsewhere is another machine: a text that names both is a conflict.
The first session by the name of the connection ends it, as the computer proves its key at that address then.

### The other ways in

Each of them gets a whole entry, with its settings and the place where they are saved, or an error.

- **`--direct` joins two entries.**
  It stands beside a JetKVM that the list has, or beside an address that nothing knows, which is a JetKVM
  from then on.
  Beside a text that names a computer itself it is refused, so that this computer keeps its key.
  The computer of the connection that it is given with comes first (ADR 38).
  Otherwise the address is looked up in the list:
  - An entry there gives its name, its settings and its key to an address of a JetKVM that nothing knows.
  - A paired computer there becomes the computer of a connection that has no key for one.
  - Two connections are a conflict, and so is another computer than the one whose key the connection has.
    A known key is never dropped because an address was given.
  - Where nothing is known there, the computer of the connection is expected at the new address, or else any
    that the viewer knows.
- **A code replaces only a pairing of the entry that the text named,** and only where the code goes.
  - With the name of a connection, or the name that a computer was paired under, the code goes to every
    address of that computer.
    A connection that is only a JetKVM has no computer and no pairing, whoever was paired at its address.
  - With an address, it goes to that one address of a computer.
    The address of a JetKVM says nothing of where its computer is, and a host at which the computer has
    two ports does not say which one, so both are refused with what to give instead.
- **A computer that the search found and a code has just paired** is the one entry that has its key.
  Where several connections have it, or the list does not have it any more, the window stays at the list
  and says so.
  A row that the user chose to pair stays that row.
- **What is wrong with a text scrolls with the list,** in as many lines as it takes, as it names every
  machine that the text could mean.
  The field for the text stays where it is.

## What was thought of

- **Another order of the places.**
  Each order has a text for which it is wrong, as above.
- **Comparing the matches of a text with each other,** by the key or else by an address, when it is looked up.
  Every question then decided anew who belongs to whom, and each did it a little differently: one gave a
  JetKVM the names of a computer that was paired at its address, and one listed the two computers of an
  unresolved connection as entries that a click started without its settings.
- **Only the address that was typed,** added to a connection that does not have it.
  The name of the paired computer then led to a connection that was not reachable where the computer was
  paired.
- **Names without upper and lower case.**
  The names of connections are keys of the settings file, and computers name themselves.
  To fold them would join entries that 1.0.0 keeps apart, so it would need a release of its own.
- **A setting that says which computer a connection is.**
  `key` says that already.

## What is open

- **An address that nothing knows, where a computer answers that the viewer knows.**
  The settings are chosen before the connection, and the key is known only in it, so such a session has the
  settings for every connection.
  A paired computer is remembered at that address then, and the next start finds its connection.
  A computer that only the settings know is never remembered.
  To close this, the settings would have to be chosen once the key is proven, in the client.
- **A list that cannot be read hides the names in it.**
  A text that is an address is taken as one then.
  A JetKVM answers there, and a computer is refused with the error of the file (ADR 38).
- **What the search finds** is matched with the entries in the window, by the key or else by the address.
  A computer of an unresolved connection that answers at a new address shows there as one that was found.

## Consequences

- A text that worked with 1.0.0 can be an error now: wherever it took the first of two.
- A connection tries more addresses than the settings have, each a moment after the one before (ADR 38).
- The paired computers of an unresolved connection are not in the list until `key` says which one it is.
- `--direct` with an address that is known to be another machine ends with an error, where the JetKVM went on
  alone before.
- `--direct` after the name or the address of a computer ends with an error too, where it took that address
  for a JetKVM before.
  Where a JetKVM and a computer share a host, the port of the JetKVM says which one is meant.

## References

- `Machine`, and `Config::machines`, `find`, `beside`, `partner` and `just_paired`, in
  `crates/jetkvm-desktop/src/config.rs`
- `a_text_stands_for_one_machine`, `a_direct_address_keeps_the_whole_machine`,
  `a_code_replaces_only_the_key_at_its_address` and `what_was_paired_is_a_machine_of_the_list` there
