# 34. Whole sessions run in a virtual machine and end in one of three outcomes

**Status:** proposed · **Date:** 2026-12-27

## Context

The viewer and [OS Services](https://github.com/romnn/os-services) have bugs that show only when both
run on a real desktop: a pointer on the wrong monitor, a sleeping screen that shuts the viewer out.
They were found by hand, in virtual machines that nobody else had
([#124](https://github.com/romnn/jetkvm-desktop-rs/issues/124)).
A check of a whole session has many parts that can fail without either program being at fault, and one
that fails for no reason is worse than none: people learn to run it again.

## Decision

- **The viewer's repository owns these checks**, in `e2e/`, and takes OS Services as a finished
  program.
  They cover only what needs both programs or a real desktop; everything else stays a unit test or a
  session with `jetkvm-desktop-device`.
- **Each run gets a computer of its own**: a virtual machine that starts from the same image of its
  desktop, reaches no network, and is thrown away.
  The check runs inside it and connects over the loopback address, as OS Services allows, so no
  address is rewritten and no port of the two programs is forwarded.
- **Three checks share that computer.**
  `session` looks at the picture, the input, the sound and what the two sides exchange, on each desktop, with keys that
  each side knows from the start ([ADR 38](0038-each-side-knows-the-other-by-its-key.md)).
  `pairing` goes the way of people, from the code of the setup to a viewer that is forgotten.
  None of that depends on the desktop, so it runs on one.
  `window` uses the viewer with its window as people do, on each desktop: its focus, its keys, the clipboard of the
  desktop that it is on, and what it says while there is no picture.
- **The viewers of `pairing` and `window` have a network of their own in the same machine,** as OS Services takes
  nobody who comes from an address of its own computer.
  The window is on an X server without a screen, which has its own focus and its own clipboard, so one machine is
  enough for the two desktops.
  What the viewer says there is read from the picture of that screen, as people read it.
- **A run ends in one of three outcomes**, which the exit code of the check names.
  Any other code is inconclusive.
  - *Passed*: the behaviour was seen.
  - *Failed*: everything it needs was there, and the behaviour was not.
  - *Inconclusive*: something it needs was missing, such as KVM, the image, the desktop or the focus
    of the window under test, or it is not known which of the two it was.
- **A failure needs a sign that a program did wrong while the desktop worked.**
  A program that says no or breaks off is one.
  A wait that ran out is one only while the window under test still answers and never stood still, or without
  such a window, while the computer never did.
  Where it is about a picture, QEMU's own one of the screen has to show what the viewer should have shown.
- **An inconclusive run is red and counts against the check like a failed one.**
  Nothing is run again by itself, and nobody runs it again without a note of why.
- **Nothing runs by the clock.**
  A check runs when the code changes, or by hand.
  GitHub turns off the schedule of a repository in which nothing happens, and then nobody learns that a check
  runs no more.
- **Time is never a verdict.**
  Every wait is for a fact, and its limit only ends what would never end.
  Delay and pictures per second are measured elsewhere.
- **A check may block a merge** once the job it is part of has run at least 300 times, over at least
  two weeks and on different runners, without a failed or inconclusive run whose cause was not found
  and removed.
  The workflow's list of runs is the record.
  Until then the job blocks nothing.

## Consequences

- 300 clean runs say, with 95 % confidence, that fewer than 1 run in 100 is red without a reason.
  Only removed causes make it fewer.
- Nobody publishes an image.
  Who has none of the recipe makes one, from Ubuntu's cloud image by its checksum and packages as of one
  day, so that all have the same.
- A further desktop costs two files, an image and a job of its own.
- Linux is the only target that these checks control so far, and the window of the viewer runs only under X11.
