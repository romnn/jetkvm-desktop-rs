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
`task e2e:build` builds the viewer and the check in `crates/jetkvm-desktop/examples/session.rs`.
`task e2e:run` runs them in the guest.
On GitHub each desktop gets the same two programs and the same build of OS Services.
The two sides know each other by their keys from the start, as if a script had written those into their
settings.

`DESKTOP=xorg` or `DESKTOP=gnome` runs it under another desktop than sway.

`CHECK=pairing` lets viewers in as people do instead.
The setup installs OS Services and shows a code, and `pairing.py` types it with `jetkvm-desktop machine`.
It checks that a wrong code lets nobody in, that a second viewer takes over only when it says so, and that
one that was forgotten goes and stays out, also after OS Services started anew.
Then it allows the local network, from which nobody gets in before that, and has a connection find its computer
although another one has the first of its addresses.
At the end somebody sets a password at the computer: the viewer that is connected goes, a wrong one lets nobody in,
and once it is removed the key is enough again.
Then the viewer gets a password of its own, which it asks for before that of the computer.

`CHECK=window` uses the viewer as people do, with its window and its keys, and `window.py` says how.
The viewer is on a computer of its own in the same machine, with a network and a screen that is only in memory, so
it has a clipboard of its own too.
Another scene stands beside it for the program in which people copy.
It checks that the window shows the picture and takes the mouse and the keys, and that Ctrl+V pastes what was copied
last here, also right after the copy and while a long text is still on its way.
It checks that a text and a picture from the computer are here once the viewer loses the focus, and that no copy
goes back to where it came from.
The viewer and the computer each have a password, which the window has to ask for, also after a wrong one.
Under sway, the monitor sleeps before the viewer connects, which has to say so, and a key has to wake it.
At the end another user takes the screen for a while: the viewer has to say so, and its keys must arrive nowhere.

`task --exit-code e2e` ends with 2 for failed and 3 for inconclusive.
To look for a rare failure, let it run until it does not pass: `while task e2e; do :; done`.

## What explains a run

Each run leaves a folder in `target/e2e`, which the workflow keeps as an artifact.
After `kill -9` a folder `tmp…` stays in it, or beside the image, which can go.

| File | What it is |
| --- | --- |
| `screen-1.png`, `screen-2.png` | the two outputs of the graphics card at the end, as QEMU has them; one without a monitor is black |
| `viewer.png` | the last picture that the viewer decoded in the last session, if it got one, or the screen of `window.py` at the end |
| `viewer.log` | the viewer's log of all sessions, with all that the scene reported, or each command of `pairing.py` or `window.py` with what it said |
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
The `.sh` names the type of its session and its sound server, starts the desktop with `programs.sh` in it, and
runs `session <monitor>` for each arrangement of monitors.
The viewer hears a tone under each, and speaks one only where `SOUND` is `pipewire`, as OS Services has a
microphone only there.
Where the viewer has no picture of a monitor that sleeps, the `.sh` sets `SLEEPS` and has `fall_asleep` put it to
sleep as a user's own settings do.
Under Xorg the viewer has a picture even then, and GNOME leaves that to its settings daemon, which its image
does not have.
A step of the desktop that goes wrong there says what and ends with 3, and what `session` ends with stays as
it is.

## Stand-ins for TVs and a tailnet

What the viewer meets outside a virtual machine has a stand-in of its own in `stand-ins`:

```sh
task stand-in -- moonlight
```

This builds the programs and a container for each computer, says `ready` once the screen is there, and ends with
`passed` or `failed`, and with an error if it failed.
It passes once the screen shows the three pictures of a clip one after the other, each in its place.
Each run has a folder of its own in `target/stand-ins`: `screen.png` is the screen at the end, `program.log` what
the program on it said, and `others.log` what the other computers said.

| Name | What it stands in for | What you can look at in `screen.png` too |
| --- | --- | --- |
| `moonlight` | a TV with the Moonlight app, which is Moonlight for Linux | |
| `airplay` | a TV with AirPlay that insists on FairPlay, which is [UxPlay](https://github.com/FDH2/UxPlay) | |
| [`google-cast`](#google-cast) | a TV with Google Cast running Chromium's [Open Screen receiver](https://chromium.googlesource.com/openscreen/+/HEAD/cast/docs/USING.md) | |
| `tailnet` | Tailscale's server, which is [Headscale](https://headscale.net), and a computer named `office` in its tailnet | `Tailscale · local` above the way to `office` |

- **They need** an x86-64 Linux whose glibc is not newer than that of Ubuntu 26.04, [what the viewer is built
  with](../docs/content/docs/getting-started/install.md#build-from-source), and Docker 28 or newer with Compose.
  The TVs need its macvlan networks, which not every rootless Docker has, and `tailnet` needs `/dev/net/tun`.
- **While they run, they reach nothing:** neither the internet nor your network nor your computer.
  Their screens and sound are their own, and the tailnet needs no account.
  Only building them fetches something, each of a fixed version.
- **What stays** is the folder of the run, and what Docker and Cargo built.
- **One run of each at a time,** as a second one would take over the containers of the first.
- **`airplay` tries only the way with FairPlay,** for which it builds the viewer's crate with the `fairplay`
  feature that no release has.
  Unlike an Apple TV, UxPlay takes no stream without it.

### Google Cast

Build the receiver once with Docker Buildx.
This takes about 8 GB of disk space and can take over ten minutes.
For rootless Docker, select the daemon in the shell that runs both commands.
Docker does not read `DOCKER_HOST` from Cargo's configuration.

```sh
task stand-in:cast-receiver
task stand-in -- google-cast
```

The first command saves just `cast_receiver` and its licence notices in `target/stand-ins/cast-receiver`.
Run it again when the Open Screen revision in [the Dockerfile](stand-ins/Dockerfile) changes or after
removing `target`.
The second command builds the TV from that folder and plays the H.264 clip on the TV's own screen.
The TV generates a fresh key and certificate each time and announces itself through Avahi on the isolated network.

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
1. Give the window of the viewer the focus, and wait until it shows a new number before you press a key.
   A key that comes sooner than the viewer learns of the focus is lost.
