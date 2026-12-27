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

`task --exit-code e2e` ends with 2 for failed and 3 for inconclusive.
To look for a rare failure, let it run until it does not pass: `while task e2e; do :; done`.

## What explains a run

Each run leaves a folder in `target/e2e`, which the workflow keeps as an artifact:

| File | What it is |
| --- | --- |
| `screen.png` | the screen at the end, as QEMU has it, without OS Services in between |
| `viewer.png`, `viewer.log` | the last picture that the viewer decoded, and its log with all that the scene reported |
| `service.log`, `scene.log` | what the two programs in the desktop said |
| `journal.log`, `console.log`, `qemu.log` | the system, its start, and QEMU itself |

## The parts

- `run.py` checks what the run needs, starts the guest, and tells the outcome.
- `guest.py` is the guest: QEMU, the commands in it, and the desktop.
- `scene.py` is the window that the check watches, and describes how the two talk.
- `sway.conf` is the desktop, which also starts OS Services.
- `crates/jetkvm-desktop/examples/session.rs` is the check, which runs in the guest.
- `image.sh` makes the image, and `image.digest` is the checksum of the one in use.

## A new image

`image.sh` downloads Ubuntu's cloud image, installs the desktop in it, starts the result once more without
a network, and then puts it in `~/.cache/jetkvm-desktop-e2e` and its checksum in `image.digest`.
Everybody else gets it from a public package, where the checksum is its address:

```sh
e2e/image.sh
gh auth refresh --scopes write:packages
gh auth token | mise x oras -- oras login ghcr.io --username romnn --password-stdin
(digest=$(cat e2e/image.digest); cd ~/.cache/jetkvm-desktop-e2e &&
    mise x oras -- oras push ghcr.io/romnn/jetkvm-desktop-e2e:latest "$digest")
```

Make the package public in its settings on GitHub the first time, and commit `image.digest`.

## Rules for a check

1. Act only after the scene is `ready`, and read its reports in order: what comes before the answer to
   your own request is old.
1. A picture counts only when it shows the number that you just asked for.
   Older ones come first, and a busy computer loses some even on its way to itself.
1. Judge the brightness in the middle of a cell, never a color, an edge or the cell under the pointer.
1. The picture has the size that the scene reports for its monitor, whatever QEMU was asked for.
1. Say `inconclusive` for all that the check needs and `failed` only for what the programs should do.
1. Give each wait its own limit, above those of the programs, and say in the verdict what it waited for.
1. Press named keys in the layout `us`, and wait until the desktop has the keyboard before the first.
1. Click instead of moving the pointer, and ask for a point inside; the last pixel is the viewer's own
   arithmetic and belongs in its unit tests.
1. To see that a held key is released, kill the viewer, since closing it releases the key by itself.
1. Give the clipboard, a file and a command in the terminal a text made for this run, and let the command
   compute the text, since a terminal repeats what is typed.
1. Never read a clipboard right after writing it: wait until it changed.
1. Before you cut a transfer, see that a part of the file arrived.
1. Judge sound in intervals fixed beforehand, by the energy of each channel at the expected frequency.
1. After a restart, see that the old process is gone and the new one listens before you go on.
1. To check sleep, turn the output off with the desktop's own command, see elsewhere that it is off, and
   wake it with a key over the same connection.
1. To check an installation over SSH, compare the display variables of the service with those of the
   desktop.
