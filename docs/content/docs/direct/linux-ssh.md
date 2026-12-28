---
title: Linux without a desktop environment, or over SSH
description: "What differs when you set up a direct connection to a Linux computer over SSH, with a window manager alone, or without systemd."
weight: 3
---

# Linux without a desktop environment, or over SSH

[Connect directly to a Linux computer]({{< ref "/docs/direct/linux.md" >}}) has the steps for a desktop with systemd, done at that computer.
This page says what to do otherwise.
The numbers of the steps are those of that page.

> [!WARNING]
> Once OS Services runs with `--serve`, every computer in your Tailscale network can see and control this computer, without a password.
> To allow only your own devices, change [who can connect]({{< ref "/docs/direct/who-can-connect.md#allow-only-your-own-devices" >}}) first.

## Over SSH

Do the steps as the user of the desktop.
This user also has to be signed in at the computer, again after the restart in step 4, unless [the desktop does that by itself]({{< ref "/docs/direct/no-monitor.md#sign-in-by-itself" >}}).

In GNOME and KDE, this command then says `active`, and the service starts at once.
Otherwise it starts at the next sign-in there.

```sh
systemctl --user is-active graphical-session.target
```

Over SSH, `echo "$XDG_SESSION_TYPE"` says `tty`.
In GNOME and KDE, this one says whether the desktop is Wayland or X11:

```sh
systemctl --user show-environment | grep SESSION_TYPE
```

## With a window manager alone

A window manager without a desktop environment, such as sway or i3, may not start the service.
Some of them run no autostart entries.

Then put the command of step 5 into its configuration, with the full path of the program.
For sway and i3, that is this line:

```text
exec ~/.local/share/ipkvm-os-services/app/AppRun --install-service --serve
```

With Homebrew, the path is the one that `command -v ipkvm-os-services` prints.

## Without systemd

The service cannot start by itself.
Start it by hand, in a terminal of the desktop:

```sh
ipkvm-os-services --serve
```

It runs until you press Ctrl+C.
