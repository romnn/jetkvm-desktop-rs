---
title: All settings and options
weight: 2
description: "Every key of the settings file with its default, every option of the command line, and the environment variables."
---

# All settings and options

These are the ones of the viewer, on this computer.
OS Services on the other computer has [a few of its own]({{< ref "/docs/settings/os-services.md" >}}).
What the viewer writes itself, such as its key, is in [a folder of its own]({{< ref "/docs/direct/who-can-connect.md#keys-and-files" >}}).

## In the settings file

[The settings file]({{< ref "/docs/settings/file.md" >}}) takes these for every connection, and for one alone:

| Key | Default | What it does |
|---|---|---|
| `scaling` | `"bilinear"` | [how the picture is fitted to the window]({{< ref "/docs/settings/picture.md#scaling" >}}) |
| `audio` | `true` | `false` starts muted and you can unmute in the side window |
| `mute-this-computer-on-tv` | `true` | keeps this computer silent [while a TV plays]({{< ref "/docs/use/tv.md" >}}), and `false` plays the sound on both |
| `allow-sound` | `true` | `false` keeps the viewer from requesting sound, opening an output or sending sound to a TV |
| `allow-microphone` | `true` | `false` keeps the viewer from offering your microphone, asking permission to record or opening the microphone |
| `always-on-top` | `false` | keeps the side window on top, but not under Wayland, and not over a picture in full screen |
| `send-all-keys` | `false` | requests [desktop shortcuts]({{< ref "/docs/use/keyboard-and-mouse.md#send-all-keys" >}}) in a window too |
| `follow-mouse` | `true` | lets the keyboard and clipboard follow the mouse between [two full-screen viewers]({{< ref "/docs/use/keyboard-and-mouse.md#two-full-screen-viewers" >}}) |
| `keep-shortcuts` | `[]` | [shortcuts to keep here]({{< ref "/docs/use/keyboard-and-mouse.md#shortcuts-to-keep-here" >}}) in both window sizes, such as `["Alt+D"]` |
| `side-window` | `true` | opens the side window at the start |
| `menu-bar-icon` | `true` | shows the macOS menu bar icon for the open viewer, with latency and power actions |
| `full-screen-bars` | `"quiet"` | [what to show beside the picture in full screen]({{< ref "/docs/use/keyboard-and-mouse.md#the-bars-beside-the-picture" >}}) |
| `share-clipboard-passwords` | `false` | allows a paste shortcut to send [marked passwords]({{< ref "/docs/use/clipboard-and-files.md#what-is-not-shared" >}}) when the other computer reports its operating system |
| `software-decoding` | `false` | [decodes the video on the CPU]({{< ref "/docs/settings/picture.md#a-broken-decoder" >}}) |
| `tearing` | `true` | `false` waits for the display, [without a tear in fast motion]({{< ref "/docs/settings/picture.md#a-tear-in-fast-motion" >}}) |
| `cipher` | `"aes128-cm"` | the weakest [encryption](#encryption) that the viewer takes |
| `mqtt-broker` | the JetKVM's | [`host[:port]` of the broker]({{< ref "/docs/use/metrics.md#numbers-of-the-jetkvm" >}}) |
| `[video.direct]` | none | [largest resolution, frame rate and bitrate]({{< ref "/docs/settings/picture.md#on-a-direct-connection" >}}) to ask for on a direct connection (`resolution`, `frame-rate`, `bitrate`) |
| `[video.jetkvm]` | the JetKVM's settings | [frame rate and bitrate]({{< ref "/docs/settings/picture.md#through-a-jetkvm" >}}) to ask for when OS Services sends video through a JetKVM (`frame-rate`, `bitrate`) |

Each key in `[video.direct]` can be set for every connection or for one under `[connections.NAME.video.direct]`, value by value:

```toml {title="~/.config/jetkvm-desktop/config.toml"}
[video.direct]
resolution = "3840x2160"
frame-rate = 60
bitrate = 100 # Mbit/s
```

Any omitted key keeps the default (up to 3840x2160, 60 pictures a second and 50 Mbit/s).

Set `[video.jetkvm]` for every connection, or override either rate under `[connections.NAME.video.jetkvm]`.
An omitted rate uses the global value when set and otherwise keeps the JetKVM's setting.
Set a rate to `0` for **Automatic**. Set both to `0` to restore the JetKVM's automatic adaptation.

```toml {title="~/.config/jetkvm-desktop/config.toml"}
[video.jetkvm]
frame-rate = 30
bitrate = 2.5 # Mbit/s

[connections.office.video.jetkvm]
bitrate = 5 # Mbit/s, with the global frame rate
```

A TV that plays the stream [without an app]({{< ref "/docs/use/tv.md#without-an-app-on-the-tv" >}}) has a table with its name from the list:

| Key | Default | What it does |
|---|---|---|
| `sound-lag` | `0` | how many milliseconds [the TV plays the sound after the picture]({{< ref "/docs/use/tv.md#sound-that-does-not-match-the-picture" >}}), from `-500` to `500`, which the viewer makes up for |

```toml {title="~/.config/jetkvm-desktop/config.toml"}
[tvs."Living Room"]
sound-lag = 370 # milliseconds
```

A connection, `[connections.NAME]`, also has:

| Key | What it is |
|---|---|
| `address` | the address of a JetKVM |
| `direct` | the address of a computer that runs OS Services, or several in a list, of which the first that can be reached counts |
| `key` | the public key of that computer, with which it [needs no code]({{< ref "/docs/direct/without-codes.md" >}}); `ipkvm-os-services --print-key` prints it there |
| `password-file` | [a file with the password]({{< ref "/docs/jetkvm/connect.md#without-typing-it" >}}) of the JetKVM |

A connection needs `address` or `direct`, and with a JetKVM at the same computer it has [both]({{< ref "/docs/jetkvm/both.md" >}}):

```toml {title="~/.config/jetkvm-desktop/config.toml"}
[connections.office]
address = "jetkvm"
direct = ["office", "office.lan"]
key = "pair_QHk2…"
```

If the addresses in `direct` belong to two computers that you paired, `key` decides which one it is.

The viewer ignores a key that it does not know, such as one of a newer version, and names it in its log.
Version 1.0.0 does not start with such a key.
It does not start with a value that it cannot read, and names the line.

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
| `--no-audio` | sets [`allow-sound` and `allow-microphone`]({{< ref "/docs/settings/file.md#sound-and-microphone" >}}) to `false` for this run |
| `--record <FILE>` | [records the session]({{< ref "/docs/use/record.md" >}}) into this new `.mkv` file |
| `--include-microphone[=<NAME>]` | records [your microphone]({{< ref "/docs/use/record.md#with-your-voice" >}}) into that file too |
| `--software-decoding` | decodes the video on the CPU, [around a broken decoder]({{< ref "/docs/settings/picture.md#a-broken-decoder" >}}) |
| `--cipher <CIPHER>` | takes no weaker [encryption](#encryption) than `aes128-cm`, `aes128-gcm` or `aes256-gcm` |
| `--mqtt-broker <HOST[:PORT]>` | [reads the JetKVM's temperature]({{< ref "/docs/use/metrics.md#numbers-of-the-jetkvm" >}}) there |
| `--hud` | writes the stream's rates, latency and losses over the picture |

These do one thing and end:

- `jetkvm-desktop --help` has all options.
- `jetkvm-desktop --version` prints the version.
- `jetkvm-desktop --print-key` prints [the public key]({{< ref "/docs/direct/who-can-connect.md#keys-and-files" >}}) of the viewer.
- `jetkvm-desktop --set-password` and `--remove-password` set and remove [the password of the viewer itself]({{< ref "/docs/direct/who-can-connect.md#a-password-for-the-viewer-itself" >}}).
- `jetkvm-desktop measure-tv <VIDEO>` says from a video of a TV [how late its sound is]({{< ref "/docs/use/tv.md#measure-it-with-a-phone" >}}).
- `jetkvm-desktop machine --help` has the commands for [pairing]({{< ref "/docs/direct/who-can-connect.md#pair-a-viewer" >}}), [power]({{< ref "/docs/jetkvm/power.md#from-a-terminal-or-a-script" >}}) and [a shell]({{< ref "/docs/use/terminal.md" >}}).

## Encryption

The picture, the sound, your input, the clipboard, files and the shell are always encrypted, directly and through a JetKVM.
`cipher` says how strongly at least:

| `cipher` | What it is | What it costs |
|---|---|---|
| `"aes128-cm"` | AES-128, the default | the least that there is: a computer takes `aes128-gcm` by itself, which is cheaper there |
| `"aes128-gcm"` | AES-128, with a stronger protection against changes on the way | a JetKVM about 12% more of its processor for the same picture, a computer nothing |
| `"aes256-gcm"` | AES-256, **the strongest** | [a JetKVM about 14% more](https://github.com/romnn/jetkvm-desktop-rs/blob/main/adr/0014-str0m-and-dimpl-come-from-forks.md), a computer too little to measure |

AES-128 is secure today as well, and the two sides agree on their keys in the same way with all three.

For every connection, it stands at the top of [the settings file]({{< ref "/docs/settings/file.md" >}}):

```toml {title="~/.config/jetkvm-desktop/config.toml"}
cipher = "aes256-gcm"
```

Or only for one:

```toml {title="~/.config/jetkvm-desktop/config.toml"}
[connections.office]
direct = "office"
cipher = "aes256-gcm"
```

- **The viewer takes nothing weaker** than what you choose, and does not connect where the other side has nothing that strong.
- **OS Services needs no setting for it,** but for `aes256-gcm` a version after 1.0.0.
  When a direct connection ends while the encryption is set up, [the viewer reminds you of that]({{< ref "/docs/help/troubleshooting.md#aes256-gcm-needs-os-services-newer-than-100-there" >}}).
- **`--cipher`** counts before the settings file, also for [a shell]({{< ref "/docs/use/terminal.md" >}}) and [power]({{< ref "/docs/jetkvm/power.md#from-a-terminal-or-a-script" >}}), as in `jetkvm-desktop machine terminal office --cipher aes256-gcm`.
- **It ends at the viewer.**
  What goes on to [a TV]({{< ref "/docs/use/tv.md" >}}) is encrypted as AirPlay, Google Cast or Moonlight do it, whatever you choose here.
  The sound for an older AirPlay receiver may not be encrypted at all.

## Environment variables

| Variable | What it does |
|---|---|
| `JETKVM_ADDRESS` | the address or the connection to start with |
| `JETKVM_MQTT_BROKER` | the same as `--mqtt-broker` |
| `JETKVM_MQTT_USERNAME`, `JETKVM_MQTT_PASSWORD` | the login for that broker |
| `RUST_LOG` | what the viewer logs in the terminal, such as `info,jetkvm_desktop=debug` |
