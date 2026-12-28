---
title: Troubleshooting
weight: 1
description: "What to do about what you see in the viewer: no connection, no picture, a broken or late picture, no input, no sound, a clipboard or a file that does not arrive."
---

# Troubleshooting

Find what you see, or what the viewer says.
**Settings** in [the side window]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}) also says why something does not work.

If you have a message from the log of OS Services, go to [the messages of a direct connection]({{< ref "/docs/help/direct-messages.md" >}}) or [those behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md" >}}).
The second page is also for a JetKVM that you use in a browser.

## The viewer does not connect

The viewer tries again by itself, after at most 10 seconds, except where it shows <kbd>Reconnect</kbd>.

### The computer is not in the list

Give its address instead of choosing it:

- **Directly,** that is its name in Tailscale, such as `office`.
- **Through a JetKVM,** it is the address at which its web page opens in a browser.

[The list]({{< ref "/docs/use/choose.md#the-list" >}}) says where the viewer looks.

### "Neither a JetKVM nor OS Services answers"

Nothing at that address is a computer that the viewer can show.
With a port in the address, or with both addresses, it says "Failed to reach the device" or "Failed to resolve" instead.

- **With "failed to lookup address information",** or "No such host is known" on Windows, the system does not know [the name]({{< ref "/docs/use/choose.md#names" >}}).
- **Directly,** check that the other computer is on, and that someone has signed in there.
  Then go on with [The viewer does not get through]({{< ref "/docs/help/direct-messages.md#the-viewer-does-not-get-through" >}}).
- **Through a JetKVM,** check that its web page opens in a browser on your computer.
- **With "No route to host" on a Mac,** the viewer lacks [the Local Network permission]({{< ref "/docs/jetkvm/connect.md#local-network-on-macos" >}}).

### "Another client took over the device"

Another viewer or a browser connected, and the last one wins.
<kbd>Reconnect</kbd> takes the computer back.

### "OS Services on the target is version …"

The two programs have different major versions.
[Update]({{< ref "/docs/run/update.md#versions" >}}) the one that the message names, and press <kbd>Reconnect</kbd>.

### "What answers there asks for a password"

The address after `--direct` is that of a JetKVM.
It has to be that of the computer itself, such as `office`.

### The password is refused

- **"Wrong password"** is about the one of the JetKVM's web page, not that of the other computer.
- **"The password file did not work"** means that the JetKVM refused what [the file]({{< ref "/docs/jetkvm/connect.md#without-typing-it" >}}) says.
  Correct it, and start the viewer again.
- **"Reading the password in … failed"** says why the viewer could not use that file, such as that other users may read it.
- **"Too many failed attempts"** means that the JetKVM takes no password for a while.
  The viewer says for how many seconds, if the JetKVM does.

## There is no picture

### "No signal"

The other computer sends no video.
Press a key or move the mouse, which may wake its screen.
Through a JetKVM, also check the HDMI cable.

### "No picture"

The line below says why:

- **The computer is locked,** or Windows asks whether an app may make changes.
  Someone has to unlock it or answer [at that computer]({{< ref "/docs/direct/windows.md#what-does-not-work" >}}), or through a JetKVM.
  With [both ways]({{< ref "/docs/jetkvm/both.md" >}}), the viewer changes to the JetKVM.
- **Another user has the screen.**
  The picture comes back with your desktop.
- **"Choose a lower resolution on the target":** the picture is larger than your graphics card can draw.
- **Anything else** has its fix in the messages [of a direct connection]({{< ref "/docs/help/direct-messages.md#what-the-log-says" >}}) or [behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md" >}}).

### "Waiting for a picture"

The viewer is connected, but no picture has come yet.
Over a direct connection, [the log of the other computer]({{< ref "/docs/help/direct-messages.md#what-the-log-says" >}}) says why.

## The picture is broken or late

### Broken, or the viewer ends by itself

Try it without [the graphics card's decoder]({{< ref "/docs/settings/picture.md#a-broken-decoder" >}}):

```sh
jetkvm-desktop --software-decoding office
```

### Late or jerky

**Metrics** in the side window says which part of the way is slow, and [Latency and metrics]({{< ref "/docs/use/metrics.md" >}}) what helps.

### Jagged, shimmering text

Choose [another scaling]({{< ref "/docs/settings/picture.md#scaling" >}}), such as `area`.

### The wrong monitor

[Several monitors]({{< ref "/docs/use/keyboard-and-mouse.md#several-monitors" >}}) says which one you see.

## The keyboard or the mouse does not work

- **"The target takes no keyboard or mouse yet":** OS Services lacks a right there.
  The page of the system says how to give it, for [Linux]({{< ref "/docs/direct/linux.md" >}}) and for [a Mac]({{< ref "/docs/direct/mac.md" >}}).
- **"The mouse does not work on this display":** on Linux, OS Services cannot move it on a display that is rotated.
- **One window on Windows takes nothing:** its program [runs as an administrator]({{< ref "/docs/direct/windows.md#what-does-not-work" >}}).
- **A shortcut stays on your computer:** [your own system takes it]({{< ref "/docs/use/keyboard-and-mouse.md#keyboard-and-mouse" >}}).
- **The wrong letters appear:** the viewer sends keys, so [the keyboard layout of the other computer]({{< ref "/docs/use/keyboard-and-mouse.md#keyboard-and-mouse" >}}) counts.

## There is no sound

- **"The target sends no audio":** turn the audio on under **Audio & Camera** on the JetKVM's web page.
- **"Audio is silent" or "Audio is off for this connection":** the message goes on with the reason.
  Through a JetKVM, the sound plays [only on some outputs]({{< ref "/docs/help/jetkvm-sound.md" >}}).
- **It plays on the wrong output:** choose the right one as the default of your system, and connect again.
- **It is only quiet:** [turn your computer up]({{< ref "/docs/use/sound-and-microphone.md#sound" >}}).

For a microphone without a switch, see [where there is one]({{< ref "/docs/use/sound-and-microphone.md#where-there-is-a-switch" >}}).

## The clipboard or a file does not arrive

- **"Copied text not shared":** it is longer than about 64 KB.
- **"Copied password not shared":** your password manager marked it as secret, and [a setting]({{< ref "/docs/use/clipboard-and-files.md#what-is-not-shared" >}}) sends it too.
- **"File not sent":** **Files** in the settings of the side window says why.

Through a JetKVM, both need OS Services behind it.
**OS Services** in the settings says [how far that is]({{< ref "/docs/behind-jetkvm#turn-it-on" >}}).

## The settings

- **"Reading the settings in … failed":** the message shows the line.
  A key that the viewer does not know is one reason, and it lists [those that it knows]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}):

  ```text
  TOML parse error at line 1, column 1
    |
  1 | volume = 50
    | ^^^^^^
  unknown field `volume`, expected one of `scaling`, `audio`, …
  ```

- **"Your changes are not saved in …":** the file is read-only, or something else keeps the viewer from writing it, as the message says.
  The settings count until you close the viewer.

## The TV

- **No TV appears, or a PIN is refused:** see [Moonlight]({{< ref "/docs/use/tv.md#when-moonlight-does-not-find-or-pair" >}}).
- **"The TV requires FairPlay, which this build does not have":** [build the viewer with it]({{< ref "/docs/use/tv.md#a-tv-that-insists-on-fairplay" >}}).

## Report a problem

Start the viewer in a terminal with its log:

```sh
RUST_LOG=info,jetkvm_desktop=debug jetkvm-desktop office
```

Then [open an issue](https://github.com/romnn/jetkvm-desktop-rs/issues) with what you did, what you saw, the output of `jetkvm-desktop --version`, and the log.
For a direct connection, [the log of the other computer]({{< ref "/docs/run/logs.md" >}}) helps too.
A log can name your computers and their addresses, so remove what you do not want to publish.
