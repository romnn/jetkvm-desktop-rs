---
title: Which way is yours
weight: 1
description: "Reach the other computer directly over the network, through a JetKVM, or both, and the page to go on with."
---

# Which way is yours

**The other computer** is the one that you want to see, and **this computer** is the one that you sit at.
`jetkvm-desktop`, the viewer on this computer, reaches the other one in two ways, and you need only one.

## Directly

You need no JetKVM.
The other computer runs OS Services, a small program, and the viewer reaches it over [Tailscale](https://tailscale.com), or without that [in the same home network]({{< ref "/docs/direct/local-network.md" >}}).

- **It is the fast way,** as no JetKVM in between has to pass the picture on.
- **The other computer** has Linux, macOS or Windows 11.
- **You pair the two once,** with a code, and nobody else gets in.
- **The service normally starts when you sign in.**
  [On Linux]({{< ref "/docs/direct/sign-in-screen.md" >}}) and [on a Mac]({{< ref "/docs/direct/mac.md#before-you-sign-in" >}}) you can also reach the sign-in screen after a restart.
  A direct connection cannot show the BIOS.

[Install the viewer]({{< ref "/docs/getting-started/install.md" >}}), then set up the other computer:

- [Linux]({{< ref "/docs/direct/linux.md" >}})
- [Windows]({{< ref "/docs/direct/windows.md" >}})
- [Mac]({{< ref "/docs/direct/mac.md" >}})

## Through a JetKVM

A [JetKVM](https://jetkvm.com) is a small device that you plug into the other computer.

- **It always works,** with any system and in the BIOS.
- **It can switch the computer on,** with a power extension or Wake-on-LAN.
- **The other computer needs no program.**
  With [OS Services]({{< ref "/docs/behind-jetkvm" >}}) on it, you also get the clipboard, files and a shell.

[Install the viewer]({{< ref "/docs/getting-started/install.md" >}}), then [connect]({{< ref "/docs/jetkvm/connect.md" >}}).

If you use the JetKVM in a browser, you do not need the viewer.
OS Services helps there too, and [has pages of its own]({{< ref "/docs/behind-jetkvm" >}}).

## Both

The viewer then uses the direct way, and changes to the JetKVM by itself when that fails.
Set up each by itself first, then [use both]({{< ref "/docs/jetkvm/both.md" >}}).

## What neither is for

- **Administering Windows without a JetKVM.**
  Windows keeps [some things]({{< ref "/docs/direct/windows.md#what-does-not-work" >}}) from the direct way: its lock screen, its questions whether an app may make changes, and input to programs that run as an administrator.
- **Music through a JetKVM**, whose sound has speech quality.
  The direct way does not have this limit.
- **Several viewers at once.**
  Each of the two ways has one.
  A new one asks before it takes over the direct way, and at a JetKVM the last one to connect wins.
