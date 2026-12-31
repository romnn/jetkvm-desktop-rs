---
title: Settings of OS Services
weight: 4
description: "The settings file of OS Services on the other computer: file transfers, shell access, local network access, audio and viewers that need no code."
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

# Viewers may get files and folders from the clipboard
allow-file-copy = true

# The local network reaches this computer too
reachable-from-local-network = true

# What the output and the microphone of jetkvm-desktop use on Linux
[audio]
speakers = "desk-output"
microphone = "desk-input"

# Largest resolution, frame rate and bitrate this computer sends directly
[video.direct]
resolution = "3840x2160"
frame-rate = 60
bitrate = 100 # Mbit/s

# These viewers need no code
[viewers]
laptop = "pair_u7Xc…"
```

| Key | Default | What it does |
|---|---|---|
| {{< def "allow-terminal" >}}allow-terminal{{< /def >}} | `false` | lets every paired viewer [open a shell]({{< ref "/docs/use/terminal.md" >}}) as you, and a JetKVM whose own settings allow it |
| {{< def "allow-file-copy" >}}allow-file-copy{{< /def >}} | `false` | lets every paired viewer [get files and folders from the clipboard]({{< ref "/docs/use/clipboard-and-files.md#get-files-and-folders" >}}), even those copied before it connected |
| {{< def "reachable-from-local-network" >}}reachable-from-local-network{{< /def >}} | `false` | lets paired viewers connect [from the local network]({{< ref "/docs/direct/local-network.md" >}}) too, in every network that the computer joins |
| {{< def "allow-sound" >}}allow-sound{{< /def >}} | `true` | lets directly connected viewers hear what this computer plays |
| {{< def "allow-microphone" >}}allow-microphone{{< /def >}} | `true` | lets programs on Linux and macOS hear a directly connected viewer's microphone when the viewer turns it on |
| {{< def "keep-awake" >}}keep-awake{{< /def >}} | `true` | keeps this computer awake and its display on while a viewer is connected directly; with `false`, both sleep as the computer's own settings say. Needs OS Services newer than 1.1.0 |
| {{< def "low-bandwidth-video" >}}low-bandwidth-video{{< /def >}} | `false` | on a Mac, keeps the video of a direct connection closer to the bitrate, for a slow or metered line; each picture takes longer to encode |
| {{< def "audio" >}}[audio]{{< /def >}} | the original PipeWire defaults | the speakers and the microphone behind [the two devices on Linux]({{< ref "/docs/use/sound-and-microphone.md#directly-to-linux" >}}), each by its `node.name` in `pw-dump` |
| {{< def "video.direct" >}}[video.direct]{{< /def >}} | uncapped | caps `resolution` (`"WIDTHxHEIGHT"`), `frame-rate` (pictures a second) and `bitrate` (Mbit/s) on a direct connection; omit a key to leave it uncapped so viewers may ask above 60 pictures a second or 50 Mbit/s |
| {{< def "viewers" >}}[viewers]{{< /def >}} | none | a name and [the public key]({{< ref "/docs/direct/without-codes.md" >}}) of each viewer that needs no code |

On Linux, `allow-terminal` also allows [power requests over a direct connection]({{< ref "/docs/use/power.md" >}}).
It leaves file transfers unchanged.

The [viewer settings]({{< ref "/docs/settings/file.md#sound-and-microphone" >}}) can also rule out sound or the microphone.
Either computer can say no.

Put the other settings above `[audio]`, `[video.direct]` and `[viewers]`, and [restart the service]({{< ref "/docs/run/start.md#restart" >}}) after changing any of them.
A viewer counts at once, and one that you delete is disconnected.
For a JetKVM, `allow-terminal` counts from its next connection with the computer.

No program writes into this file.
Whom a code paired is in [a file of its own]({{< ref "/docs/direct/who-can-connect.md#keys-and-files" >}}).
[A password for viewers]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}) is no setting either: a command on that computer sets it.

OS Services ignores a key that it does not know, such as one of a newer version, and names it in its log when it starts.
Version 1.0.0 takes such a key for a mistake.

## A mistake in the file

Nobody from the file can connect until the mistake is gone, so that a viewer that you wanted to remove is out in any case.

- Whom a code paired can still connect, and `--forget-viewer` still removes them.
- Whoever is connected at the moment stays.
- After the next restart, viewers cannot get files from the clipboard or open a shell.
- A JetKVM loses shell access on its next connection.

This names the line:

```sh
ipkvm-os-services --list-viewers
```
