# Whole sessions of the viewer and OS Services

```sh
SERVICE=~/Downloads/IP-KVM-OS-Services_0.4.8_amd64.AppImage task e2e
```

This starts a virtual machine, installs OS Services in it, connects the viewer's client, decoder and
renderer to it, and says `passed`, `failed` or `inconclusive`.
[ADR 34](../adr/0034-whole-sessions-run-in-a-virtual-machine.md) says what each means and what may block a
merge.
It needs KVM, QEMU (`qemu-system-x86` and `qemu-utils`) and 3 GB of memory, on an x86-64 Linux whose glibc
is not newer than that of Ubuntu 24.04.
It opens no window and touches nothing of the desktop it is started from.
`run.py` starts it all, and the check itself is `crates/jetkvm-desktop/examples/session.rs`.

`DESKTOP=xorg` or `DESKTOP=gnome` runs it under another desktop than sway.
`task --exit-code e2e` ends with 2 for failed and 3 for inconclusive.
To look for a rare failure, let it run until it does not pass: `while task e2e; do :; done`.

## What explains a run

Each run leaves a folder in `target/e2e`, which the workflow keeps as an artifact.
After `kill -9` a folder `tmp…` stays in it, or beside the image, which can go.

| File | What it is |
| --- | --- |
| `screen-1.png`, `screen-2.png` | the two monitors at the end, as QEMU has them, without OS Services in between |
| `viewer.png`, `viewer.log` | the last picture that the viewer decoded, and its log with all that the scene reported |
| `service.log`, `scene.log` | what the two programs in the desktop said |
| `journal.log`, `console.log`, `qemu.log` | the system, its start, and QEMU itself |

## The image

`image.sh` makes the image of a machine from Ubuntu's cloud image and packages, both as they were on one
day.
`run.py` calls it when `~/.cache/jetkvm-desktop-e2e` has no image of this recipe yet, which takes some minutes.
An image of a recipe from before can go.

## A further desktop

It is a recipe in `desktops`, which names its packages and the type of its session, starts the desktop with
`programs.sh` in it, and says what to check there: `session <monitor>` for each arrangement of monitors.
Add it to the workflow's list.

## Rules for a check

1. The exit code is the verdict: 0 for passed, 2 for failed, 3 for inconclusive.
   Say `failed` only where a program said no, did something else, or broke off.
1. A wait that ran out is `Expired`, wherever it is.
   One place in the check makes a failure of it, if the scene still answers and never stood still meanwhile.
1. Look at each thing that the check needs at the moment when it counts, not afterwards.
1. Leave what was wrong on the screen: `run.py` compares it with what QEMU has on the screen.
1. Read the scene's reports in order: what comes before the answer to your own request is old.
1. A picture counts only when it shows the number that you just asked for, in the size of the monitor.
   Older ones come first, and a busy computer loses some even on its way to itself.
1. Change every cell with each number, and judge the brightness in the middle of a cell.
   Start with a number that looks neither like itself nor like what was there before when it is turned or
   mirrored.
1. Give each wait a limit above those of the programs, and say what it waited for.
1. The keyboard and the mouse come with the viewer: wait until the window has their focus.
1. See the release of a key with a modifier, and wait for each click before the next, as a desktop takes two at
   once for one that bounced.
