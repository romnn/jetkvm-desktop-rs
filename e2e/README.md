# Whole sessions of the viewer and OS Services

```sh
SERVICE=~/Downloads/IP-KVM-OS-Services_0.4.8_amd64.AppImage task e2e
```

This starts a virtual machine, installs OS Services in it, connects the viewer's client, decoder and
renderer to it, and says `passed`, `failed` or `inconclusive`.
[ADR 34](../adr/0034-whole-sessions-run-in-a-virtual-machine.md) says what each means and what may block a
merge.
It needs KVM, QEMU (`qemu-system-x86`) and 3 GB of memory, on an x86-64 Linux whose glibc is not newer
than that of Ubuntu 24.04.
It opens no window and touches nothing of the desktop it is started from.
`run.py` starts it all, and the check itself is `crates/jetkvm-desktop/examples/session.rs`.

`task --exit-code e2e` ends with 2 for failed and 3 for inconclusive.
To look for a rare failure, let it run until it does not pass: `while task e2e; do :; done`.

## What explains a run

Each run leaves a folder in `target/e2e`, which the workflow keeps as an artifact.
After `kill -9` it also has a folder `tmp…` with what the guest needed, which can go.

| File | What it is |
| --- | --- |
| `screen.png` | the screen at the end, as QEMU has it, without OS Services in between |
| `viewer.png`, `viewer.log` | the last picture that the viewer decoded, and its log with all that the scene reported |
| `service.log`, `scene.log` | what the two programs in the desktop said |
| `journal.log`, `console.log`, `qemu.log` | the system, its start, and QEMU itself |

## A new image

`image.sh` installs the desktop in Ubuntu's cloud image, runs a whole session on the result, and only then
puts it in `~/.cache/jetkvm-desktop-e2e` and its checksum in `sway.digest`.
Everybody else gets it from a public package, where the checksum is its address and the tag is the name of
the desktop:

```sh
SERVICE=<AppImage> e2e/image.sh
gh auth refresh --scopes write:packages
gh auth token | mise x oras -- oras login ghcr.io --username romnn --password-stdin
(digest=$(cat e2e/sway.digest); cd ~/.cache/jetkvm-desktop-e2e &&
    mise x oras -- oras push ghcr.io/romnn/jetkvm-desktop-e2e:sway "$digest")
```

Make the package public in its settings on GitHub the first time, and commit `sway.digest`.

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
1. Wait until the desktop has the keyboard before the first key, and see a release with a modifier.
