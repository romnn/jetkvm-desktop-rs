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

## Allow it

OS Services offers a shell only if [its settings]({{< ref "/docs/settings/os-services.md" >}}) on the other computer allow it.
Without that, the command ends with **OS Services on the computer offers no terminal**.

> [!WARNING]
> Every viewer that you [paired]({{< ref "/docs/direct/who-can-connect.md" >}}) with the computer can then open a shell as you, also while the screen is locked.
> So can anyone with access to the terminal of a JetKVM that you allowed there.
> On Linux this setting also allows [power requests over a direct connection]({{< ref "/docs/use/power.md" >}}).

1. On the other computer, write this line into the file, above `[viewers]` if that is there:

   ```toml {title="~/.config/ipkvm-os-services/config.toml"}
   allow-terminal = true
   ```

   On Windows, the file is `%APPDATA%\ipkvm-os-services\config.toml`.

2. [Start the service again]({{< ref "/docs/run/start.md#restart" >}}).
   For a direct connection, its log then says `direct: viewers can open a shell`.

To take that away, delete the line, and start the service again.

It needs no picture, so it works where the other computer cannot show its screen yet, and also while the screen is locked.

## Through a JetKVM

This needs [OS Services behind the JetKVM]({{< ref "/docs/behind-jetkvm" >}}), and two have to allow a shell:

- **The JetKVM,** in its own settings.
- **The other computer,** with the same line in [its settings]({{< ref "/docs/settings/os-services.md" >}}).
  It counts from the next connection of the two, and also for the terminal in the JetKVM's web page.
  Version 1.0.0 of this project's OS Services, and JetKVM's own, do not ask for the line there.

## Which connection it uses

- **With both addresses in the settings file,** the shell goes through the JetKVM, and a window with a direct connection stays open.
  To open it directly, name the computer itself, such as `office.example.ts.net`.
- **It takes the place of a window** of the same computer of yours, and the other way round.
  That window offers to reconnect.
- **If the computer has [a password for viewers]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}),** a direct connection asks for it in the terminal, each time.
  If this viewer has [a password of its own]({{< ref "/docs/direct/who-can-connect.md#a-password-for-the-viewer-itself" >}}) too, the command asks for that first.
- **If somebody else is connected directly,** the command names them, and ends.
  To take over, add `--take-over`:

  ```sh
  jetkvm-desktop machine terminal --take-over office
  ```

## When it ends

Over a direct connection, the shell ends when you close its terminal, when another viewer takes over, and with OS Services.

- **A program that ignores this,** such as one started with `nohup`, goes on, as with any terminal.
- **When OS Services itself ends,** a program that the shell runs in the background can go on too.
