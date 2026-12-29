---
title: Settings of OS Services
weight: 4
description: "The settings file of OS Services on the other computer: shell access, local network access, speakers and viewers that need no code."
---

# Settings of OS Services

This file is on the other computer, the one that you want to see.
It is for [a direct connection]({{< ref "/docs/direct" >}}), which works without the file too.
[Behind a JetKVM]({{< ref "/docs/behind-jetkvm" >}}), it is only for `allow-terminal`.

| The other computer | The file |
|---|---|
| Linux and macOS | `~/.config/ipkvm-os-services/config.toml` |
| Windows | `%APPDATA%\ipkvm-os-services\config.toml` |

On Linux, `XDG_CONFIG_HOME` takes the place of `~/.config`, but not where only your shell sets it, as the service does not see that.

```toml {title="~/.config/ipkvm-os-services/config.toml"}
# Viewers may open a shell
allow-terminal = true

# The local network reaches this computer too
reachable-from-local-network = true

# Keep the speakers on while a viewer plays the sound
keep-speakers-on = true

# These viewers need no code
[viewers]
laptop = "pair_u7Xc…"
```

| Key | Default | What it does |
|---|---|---|
| {{< def "allow-terminal" >}}allow-terminal{{< /def >}} | `false` | lets every paired viewer [open a shell]({{< ref "/docs/use/terminal.md" >}}) as you, and a JetKVM whose own settings allow it |
| {{< def "reachable-from-local-network" >}}reachable-from-local-network{{< /def >}} | `false` | lets paired viewers connect [from the local network]({{< ref "/docs/direct/local-network.md" >}}) too, in every network that the computer joins |
| {{< def "keep-speakers-on" >}}keep-speakers-on{{< /def >}} | `false` | keeps this computer's speakers on [while the viewer plays its sound]({{< ref "/docs/use/sound-and-microphone.md#directly" >}}) |
| {{< def "viewers" >}}[viewers]{{< /def >}} | none | a name and [the public key]({{< ref "/docs/direct/without-codes.md" >}}) of each viewer that needs no code |

The first three stand above `[viewers]`, and count from the next start of the service.
[Restart it]({{< ref "/docs/run/start.md#restart" >}}) after you changed one.
A viewer counts at once, and one that you delete is disconnected.
For a JetKVM, `allow-terminal` counts from its next connection with the computer.

No program writes into this file.
Whom a code paired is in [a file of its own]({{< ref "/docs/direct/who-can-connect.md#keys-and-files" >}}).

## A mistake in the file

A key that OS Services does not know is a mistake too.
Nobody from the file can connect until it is gone, so that a viewer that you wanted to remove is out in any case.

- Whom a code paired can still connect, and `--forget-viewer` still removes them.
- Whoever is connected at the moment stays.
- Nobody gets a shell once the service reads the file again: at its next start, or for a JetKVM at the next connection.

This names the line:

```sh
ipkvm-os-services --list-viewers
```
