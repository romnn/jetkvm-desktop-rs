---
title: The settings file
weight: 1
description: "Where the settings file is, how to name your connections in it, which setting counts when several places have one, and what the side window saves."
---

# The settings file

This is the file of the viewer, on this computer.
OS Services on the other computer has [one of its own]({{< ref "/docs/settings/os-services.md" >}}).

The viewer works without one, and keeps the computers that you paired by itself.
You need the file to use a JetKVM beside a direct connection, or for a setting that the side window does not save.

| Your system | The file |
|---|---|
| Linux and macOS | `~/.config/jetkvm-desktop/config.toml` |
| Windows | `%APPDATA%\jetkvm-desktop\config.toml` |

Where `XDG_CONFIG_HOME` is set, it takes the place of `~/.config`, on macOS too.

## An example

```toml {title="~/.config/jetkvm-desktop/config.toml"}
# For every connection
scaling = "bicubic"
always-on-top = true

# For this one, which `jetkvm-desktop office` starts
[connections.office]
# A JetKVM
address = "jetkvm"

# The computer that it is plugged into, for a direct connection
direct = "office"

# Only here
scaling = "bilinear"

# A computer without a JetKVM
[connections.laptop]
direct = "laptop"
```

So `office` is scaled with `bilinear`, and `laptop` and every other address with `bicubic`.

- **`address`** is that of a JetKVM.
- **`direct`** is that of a computer with OS Services.
- **`key`** is the public key of that computer, and [saves you the code]({{< ref "/docs/direct/without-codes.md" >}}).

[All settings and options]({{< ref "/docs/settings/reference.md" >}}) lists every key.

## Names for your connections

- **A name** has only letters, digits, `-` and `_`.
  It wins over everything else that is called the same, such as a computer in your network or one that you paired.
  It counts as you wrote it: `Office` is not the connection `office`, while an address is the same in capitals.
- **An address** finds its connection too: `jetkvm-desktop jetkvm` starts with the settings of `office`.
  The address in `direct` of a connection with a JetKVM opens the direct connection alone, with the same settings.
- **A computer that you paired** starts with the settings of its connection too, by its own name and by the address where you paired it.
  Its connection is the one with its `key`, or the one without a `key` that has its address in `direct`.
  The viewer also looks for it where you paired it, after the addresses in `direct`.
- **An ambiguous name or address** starts nothing.
  For example, the address of one connection may also be the name of another computer.
  The viewer then [says what starts each]({{< ref "/docs/help/troubleshooting.md#-is-ambiguous" >}}).
  The exact name of a connection always means that connection.
  A direct connection still needs a computer that the viewer can know: one that you paired, or its `key`.
- **The `machine` commands,** for [power]({{< ref "/docs/jetkvm/power.md#from-a-terminal-or-a-script" >}}) and [a shell]({{< ref "/docs/use/terminal.md" >}}), take a name as well.

## Which setting counts

The first of these that has it:

1. The command line, and [the environment variables]({{< ref "/docs/settings/reference.md#environment-variables" >}})
2. The connection
3. The settings for every connection

## Sound and microphone

Both are allowed by default.
To rule out your microphone everywhere and also leave out sound for one connection, use these settings.

```toml {title="~/.config/jetkvm-desktop/config.toml"}
allow-microphone = false

[connections.office]
direct = "office"
allow-sound = false
```

- **`allow-microphone = false`** keeps the viewer from offering your microphone to the other computer, and from asking for permission or recording for that.
  [`--include-microphone`]({{< ref "/docs/use/record.md#with-your-voice" >}}) still records it into your own file.
- **`allow-sound = false`** keeps the viewer from asking for sound or opening an output, even when streaming to a TV.

Both settings apply directly and through a JetKVM.
Put either one above the first connection for all computers, or under a connection to override it there.
For one run, `--no-audio` sets both to `false` even if the file says `true`.

To start muted and still be able to turn on **Audio**, use `audio = false`.
[Muting]({{< ref "/docs/use/sound-and-microphone.md#directly" >}}) still lets the viewer receive sound.

## What the side window saves

**Settings** saves your choices for this connection, or for every connection if this one is missing from the file.
The mute setting (`audio`), scaling, **Full screen bars**, **Always on top** and **Send all keys** change right away.

These choices take effect the next time you open the viewer.

- **Stream → Software decoding** uses [the processor to decode the video]({{< ref "/docs/settings/picture.md#a-broken-decoder" >}}).
  **Decoder** still shows what is decoding now.
- **Window → Open at launch** opens Controls alongside the viewer.
  You can always [bring it back]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}).
- **Connection → Address** changes the address of a saved JetKVM.
  Check the new address carefully if the connection has a `password-file`.
  The viewer will use that password there.
  Direct connections and unsaved addresses are read-only.
- **Connection → MQTT broker** sets the host and optional port for [the JetKVM's readings]({{< ref "/docs/use/metrics.md#numbers-of-the-jetkvm" >}}).
  For IPv6, use the address alone for port 1883 or put it in brackets to specify a port, as in `[2001:db8::1]:1884`.
  Clear the field to use the broker for every connection, or the JetKVM's own if there is none.

Press <kbd>Enter</kbd> to save a field or <kbd>Escape</kbd> to cancel.
The software decoding switch and broker field are hidden when the command line or environment sets them.

Everything else in the file, including `allow-sound` and `allow-microphone`, stays as you wrote it.
A file that is read-only is not changed, and the settings say so.

## Another file

The viewer reads only one file, the first of these:

1. The one that you name with `-c`:

   ```sh
   jetkvm-desktop -c work.toml office
   ```

2. A `jetkvm-desktop.toml` in the folder that you start the viewer in
3. Your own file, as above

A `jetkvm-desktop.toml` in a folder may be someone else's.
Unless you name it with `-c`:

- a `key` in it does not count
- a broker in it does not get your MQTT login
- it cannot turn on `share-clipboard-passwords` or name a `password-file`

> [!WARNING]
> Do not put a password in the file.
> The viewer asks for that of a JetKVM or reads it from [a file of its own]({{< ref "/docs/jetkvm/connect.md#without-typing-it" >}}), and takes [the login of a broker]({{< ref "/docs/use/metrics.md#numbers-of-the-jetkvm" >}}) from the environment.
