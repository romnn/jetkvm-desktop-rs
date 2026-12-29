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
The two sides know each other by their keys from the start, as if a script had written those into their
settings.

`DESKTOP=xorg` or `DESKTOP=gnome` runs it under another desktop than sway.

`CHECK=pairing` lets viewers in as people do instead.
The setup installs OS Services and shows a code, and `pairing.py` types it with `jetkvm-desktop machine`.
It checks that a wrong code lets nobody in, that a second viewer takes over only when it says so, and that
one that was forgotten goes and stays out, also after OS Services started anew.
Then it allows the local network, from which nobody gets in before that, and has a connection find its computer
although another one has the first of its addresses.
`task --exit-code e2e` ends with 2 for failed and 3 for inconclusive.
To look for a rare failure, let it run until it does not pass: `while task e2e; do :; done`.

## What explains a run

Each run leaves a folder in `target/e2e`, which the workflow keeps as an artifact.
After `kill -9` a folder `tmp…` stays in it, or beside the image, which can go.

| File | What it is |
| --- | --- |
| `screen-1.png`, `screen-2.png` | the two outputs of the graphics card at the end, as QEMU has them; one without a monitor is black |
| `viewer.png` | the last picture that the viewer decoded in the last session, if it got one |
| `viewer.log` | the viewer's log of all sessions, with all that the scene reported, or each command of `pairing.py` with what it said |
| `service.log`, `scene.log` | what the two programs in the desktop said; an installed OS Services writes to the journal |
| `journal.log`, `console.log`, `qemu.log` | the system, its start, and QEMU itself |

## The image

`image.sh` makes the image of a machine from Ubuntu's cloud image and packages, both as they were on one
day.
`run.py` calls it when `~/.cache/jetkvm-desktop-e2e` has none yet for this `image.sh` and the desktop's
`.packages`, which takes some minutes.
Older images can go.

## A further desktop

It is two files in `desktops` and an entry in the workflow's list.
The `.packages` go into its image.
The `.sh` names the type of its session, starts the desktop with `programs.sh` in it, and runs
`session <monitor>` for each arrangement of monitors.
A step of the desktop that goes wrong there says what and ends with 3, and what `session` ends with stays as
it is.

## Stand-ins for TVs, a tailnet and Windows

What the viewer meets outside a virtual machine has a stand-in of its own in `stand-ins`:

```sh
task stand-in -- moonlight
```

This builds the programs and a container for each computer, says `ready` once the other side runs, and then
`passed` or `failed`, where the task ends with an error.
Nothing of it stays but the images of the containers, for the next time, and what explains the run in
`target/stand-ins/<name>`: `screen.png` is the screen at the end, `program.log` what the program on it said, and
`others.log` what the other computers did.

| Name | What it stands in for | What a good result shows |
| --- | --- | --- |
| `moonlight` | a TV with the Moonlight app, which is Moonlight for Linux | the test clip on the TV after pairing with a PIN, with no frame dropped by the network connection |
| `airplay` | a TV with AirPlay that insists on FairPlay, which is [UxPlay](https://github.com/FDH2/UxPlay) | the test clip on the TV, which the search found |
| `tailnet` | Tailscale's server, which is [Headscale](https://headscale.net), and a computer named `office` in its tailnet | the viewer with the picture of `office`, and `Tailscale · local` above the way there |
| `windows` | a computer with Windows Server 2025, on which OS Services is installed as people do it | the viewer with the picture that covers the screen of Windows |

- **They need Docker** with Compose, on an x86-64 Linux whose glibc is not newer than that of Ubuntu 26.04.
  Rootless Docker does.
  `windows` needs KVM and 4 GB of memory too.
- **They reach nothing** while they run: their network has no way out, their screens and sound are their own, and
  the tailnet needs no account.
  Only the first run fetches something, by its checksum, and Windows from Microsoft.
- **`airplay` tries only the way with FairPlay,** for which it builds the viewer's crate with the `fairplay`
  feature that no release has.
  Unlike an Apple TV, UxPlay takes no stream without it.
- **Google Cast has none yet,** as Chromium's own receiver has to be compiled first.
- **`windows` takes the setup of OS Services** in `SERVICE`:

  ```sh
  SERVICE=~/Downloads/os-services_1.0.0_windows_amd64_setup.exe task stand-in -- windows
  ```

  The first time, it gets Windows, 8 GB, and installs it into `~/.cache/jetkvm-desktop-e2e/windows-2025`,
  which takes another 10 GB and half an hour.
  Each run begins with that and forgets what it changed.
  It is an evaluation copy, which nobody may pass on.
  Once it has expired, delete the folder.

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
1. Wait until the window has the focus of a keyboard and a mouse.
   Those of OS Services come with each viewer and go with it; only Xorg always has a pair, which OS Services
   uses there.
1. Wait for each press and each release before the next, as a desktop takes a quick click after another for a
   button that bounces.
   Only a modifier shows that the release of a key arrives.
1. Take texts and files that no session before used, so that what one left passes for nothing.
