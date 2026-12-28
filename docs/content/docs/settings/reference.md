---
title: All settings and options
weight: 2
description: "Every key of the settings file with its default, every option of the command line, and the environment variables."
---

# All settings and options

## In the settings file

[The settings file]({{< ref "/docs/settings/file.md" >}}) takes these for every connection, and for one alone:

| Key | Default | What it does |
|---|---|---|
| `scaling` | `"bilinear"` | [how the picture is fitted to the window]({{< ref "/docs/settings/picture.md#scaling" >}}) |
| `audio` | `true` | `false` starts muted |
| `always-on-top` | `false` | keeps the side window on top, but not under Wayland |
| `side-window` | `true` | opens the side window at the start |
| `tv` | `false` | lets [a TV]({{< ref "/docs/use/tv.md" >}}) play the stream |
| `share-clipboard-passwords` | `false` | also sends [what is marked as secret]({{< ref "/docs/use/clipboard-and-files.md#what-is-not-shared" >}}) on your clipboard |
| `software-decoding` | `false` | [decodes the video on the CPU]({{< ref "/docs/settings/picture.md#a-broken-decoder" >}}) |
| `cipher` | `"aes128-cm"` | the cipher to prefer for the stream |
| `mqtt-broker` | the JetKVM's | [`host[:port]` of the broker]({{< ref "/docs/use/metrics.md#numbers-of-the-jetkvm" >}}) |

A connection, `[connections.NAME]`, also has:

| Key | What it is |
|---|---|
| `address` | the address of a JetKVM, or of a computer that runs OS Services; every connection needs it |
| `direct` | the address of OS Services on the computer behind that JetKVM, to [use both ways]({{< ref "/docs/jetkvm/both.md" >}}) |
| `password-file` | [a file with the password]({{< ref "/docs/jetkvm/connect.md#without-typing-it" >}}) of the JetKVM |

The viewer does not start with a key that it does not know, and names the line.

## On the command line

```sh
jetkvm-desktop [OPTIONS] [ADDRESS]
```

`ADDRESS` is [an address or the name of a connection]({{< ref "/docs/use/choose.md#addresses" >}}).

| Option | What it does |
|---|---|
| `-c`, `--config <FILE>` | reads the settings [from this file]({{< ref "/docs/settings/file.md#another-file" >}}) |
| `--direct <ADDRESS>` | [connects directly too]({{< ref "/docs/jetkvm/both.md" >}}) |
| `--scaling <SCALING>` | [fits the picture to the window]({{< ref "/docs/settings/picture.md#scaling" >}}) in this way |
| `--no-audio` | leaves out the sound and the microphone |
| `--software-decoding` | decodes the video on the CPU, [around a broken decoder]({{< ref "/docs/settings/picture.md#a-broken-decoder" >}}) |
| `--cipher <CIPHER>` | prefers `aes128-cm`, `aes128-gcm` or `aes256-gcm` |
| `--mqtt-broker <HOST[:PORT]>` | [reads the JetKVM's temperature]({{< ref "/docs/use/metrics.md#numbers-of-the-jetkvm" >}}) there |
| `--hud` | writes the stream's rates, latency and losses over the picture |

The default cipher, `aes128-cm`, takes [the least of a JetKVM's processor](https://github.com/romnn/jetkvm-desktop-rs/blob/main/adr/0014-str0m-and-dimpl-come-from-forks.md).

These print more:

- `jetkvm-desktop --help` has all options.
- `jetkvm-desktop --version` prints the version.
- `jetkvm-desktop machine --help` has the commands for [power]({{< ref "/docs/jetkvm/power.md#from-a-terminal-or-a-script" >}}) and [a shell]({{< ref "/docs/use/terminal.md" >}}).

## Environment variables

| Variable | What it does |
|---|---|
| `JETKVM_ADDRESS` | the address or the connection to start with |
| `JETKVM_MQTT_BROKER` | the same as `--mqtt-broker` |
| `JETKVM_MQTT_USERNAME`, `JETKVM_MQTT_PASSWORD` | the login for that broker |
| `RUST_LOG` | what the viewer logs in the terminal, such as `info,jetkvm_desktop=debug` |
