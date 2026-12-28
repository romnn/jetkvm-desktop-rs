---
title: A shell in your terminal
weight: 6
description: "Open the other computer's shell in your own terminal, directly or through a JetKVM, and what it needs there."
---

# A shell in your terminal

This opens the other computer's shell in your own terminal, without a window:

```sh
jetkvm-desktop machine terminal office
```

It takes the name of a connection in [the settings file]({{< ref "/docs/settings/file.md" >}}), as here, or [an address]({{< ref "/docs/use/choose.md#addresses" >}}).

## Allow it for a direct connection

OS Services offers a shell only if you start it with `--terminal` on the other computer.
Without that, the command ends with **OS Services on the target offers no terminal**.

> [!WARNING]
> Every computer that [can connect]({{< ref "/docs/direct/who-can-connect.md" >}}) can then open a shell as you, without a password and also while the screen is locked.
> By default, that is every computer in your Tailscale network.

On the other computer:

```sh
ipkvm-os-services --install-service --serve --terminal
```

To take that away, run the same command without `--terminal`.
On Windows and with the AppImage, write [the full path of the program]({{< ref "/docs/run/start.md#where-the-program-is" >}}).

It needs no picture, so it works where the other computer cannot show its screen yet, and also while the screen is locked.

## Through a JetKVM

This needs [OS Services behind the JetKVM]({{< ref "/docs/behind-jetkvm" >}}).

## Which connection it uses

- **With both addresses in the settings file,** the shell goes through the JetKVM, and a window with a direct connection stays open.
  To open it directly, name the computer itself, such as `office.example.ts.net`.
- **It takes the place of a window** at the same address, and the other way round.
  That window offers to reconnect.

## When it ends

Over a direct connection, the shell ends when you close its terminal, when another viewer takes over, and with OS Services.

- **A program that ignores this,** such as one started with `nohup`, goes on, as with any terminal.
- **When OS Services itself ends,** a program that the shell runs in the background can go on too.
