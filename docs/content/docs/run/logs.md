---
title: Logs
description: "Where each of the two services of OS Services writes its log on Linux, Windows and a Mac, what a good log looks like, and what to collect for a report."
weight: 3
---

# Logs

This page is about the logs of OS Services on the other computer.
The viewer has [one of its own]({{< ref "/docs/help/troubleshooting.md#report-a-problem" >}}).

OS Services has two services, the one for a direct connection and the one for a JetKVM.
Each has its log.
One that you started in a terminal writes there.

## On Linux

```sh
# For a direct connection
journalctl --user -u ipkvm-os-services-direct

# For a JetKVM
journalctl --user -u ipkvm-os-services
```

Without systemd, the one for a JetKVM is the file `~/.local/state/ipkvm-os-services/service.log`.

## On Windows

The logs are in the folder `%LOCALAPPDATA%\IP-KVM OS Services\logs`:

- `direct.log` for a direct connection
- `service.log` for a JetKVM

## On a Mac

The logs are in the folder `~/Library/Logs/IP-KVM OS Services`:

- `direct.log` for a direct connection
- `service.log` for a JetKVM

## What is in them

The service writes a line when a session opens or closes, when video starts or stops, and when an error occurs.
Behind a JetKVM, it also writes a line with frame counts and timings every 5 seconds during video.

For a direct connection, a good log goes like this:

```text
direct: waiting for a viewer at 100.64.0.7:8080
direct: 100.64.0.9 connected
direct: capturing card0-DP-1 at 2560x1440 with h264_vaapi
```

These pages have the fix for each message:

- [Messages of a direct connection]({{< ref "/docs/help/direct-messages.md#what-the-log-says" >}})
- [Messages behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md" >}})

## Collect diagnostics on Linux

To find the cause of a problem, or to report it, run these commands and keep their output.

**The last 300 lines of the log** since the computer started.
For a direct connection, write `ipkvm-os-services-direct`:

```sh
journalctl --user -u ipkvm-os-services -b --no-pager | tail -n 300
```

**The same without systemd,** for a JetKVM:

```sh
tail -n 300 ~/.local/state/ipkvm-os-services/service.log
```

**The session type** (Wayland or X11, but `tty` over SSH), the groups of your account, and the access rights of the GPU device files:

```sh
echo $XDG_SESSION_TYPE; id; ls -l /dev/dri
```

**The VAAPI driver that loads,** and whether it has H.264 and video processing functions.
It also shows each error of `vainfo`, and a line with `not found` if `vainfo` is not installed:

```sh
vainfo 2>&1 | grep -iE 'driver|h264|VideoProc|error|not found'
```

To install it, take the package `vainfo` on Debian and Ubuntu, or `libva-utils` on Fedora and Arch Linux.

**The variables of the desktop** that the service gets from the user session, also over SSH.
This needs systemd:

```sh
systemctl --user show-environment | grep -E 'DISPLAY|WAYLAND|SESSION_TYPE'
```
