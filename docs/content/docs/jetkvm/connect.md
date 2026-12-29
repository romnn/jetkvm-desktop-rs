---
title: Connect through a JetKVM
linkTitle: First connection
weight: 1
description: "Reach a computer through the JetKVM on its video port and USB: the address, the password, other networks, and the Local Network permission of macOS."
---

# Connect through a JetKVM

A [JetKVM](https://jetkvm.com) is a small device that you plug into the other computer.
It works with any system, before you sign in and in the BIOS too.

## The first connection

1. Plug the JetKVM into the other computer, and set it up in a browser, as [its guide](https://jetkvm.com/docs/getting-started/quick-start) says, until its web page shows the screen.

2. On your computer, start the viewer:

   ```sh
   jetkvm-desktop
   ```

   Choose the JetKVM under **Found**.

3. If it is not there, give the address that you opened in the browser, or the name of the JetKVM in Tailscale:

   ```sh
   jetkvm-desktop jetkvm
   ```

4. If the JetKVM has a password, enter it in the window.

If there is no picture, go on with [Troubleshooting]({{< ref "/docs/help/troubleshooting.md#the-viewer-does-not-connect" >}}).

## What to turn on in the JetKVM

- **For the sound,** turn on the audio under **Audio & Camera** on the JetKVM's web page.
  It has speech quality, and [does not play on Bluetooth]({{< ref "/docs/help/jetkvm-sound.md" >}}).
- **For the clipboard and files,** turn on [OS Services]({{< ref "/docs/behind-jetkvm" >}}), and install it on the other computer.
- **To switch the computer on and off,** the JetKVM needs [an extension or Wake-on-LAN]({{< ref "/docs/jetkvm/power.md" >}}).

## From another network

Put [the JetKVM into your Tailscale network](https://jetkvm.com/docs/networking/tailscale).
The viewer does not use JetKVM Cloud.

## The password

The window asks for it, and logs in once.
The viewer keeps the login until you close it, but the JetKVM can end it before that:

- **After a time without use,** if you set one on its web page under **Settings → Access**.
  The window then asks again.
- **When somebody else logs in,** also with a browser.
  The viewer then stops, and <kbd>Reconnect</kbd> asks again.

The password travels unencrypted, as it does from a browser over HTTP.
Where others may listen to the network, put [the JetKVM into your Tailscale network](#from-another-network), which encrypts it.
The picture, the sound and your input are encrypted.

### Without typing it

Write the password into a file of its own, and name that file in [the settings file]({{< ref "/docs/settings/file.md" >}}):

```toml {title="~/.config/jetkvm-desktop/config.toml"}
[connections.office]
address = "jetkvm"
password-file = "jetkvm-password"
```

The viewer then logs in by itself, also after the time without use, and so do the [`machine` commands]({{< ref "/docs/jetkvm/power.md#from-a-terminal-or-a-script" >}}).

- **The file** has the password and nothing else, on one line.
  Without a full path, it is in the folder of the settings file.
- **On Linux and a Mac, only you may read it,** else the viewer does not use it:

  ```sh
  chmod 600 ~/.config/jetkvm-desktop/jetkvm-password
  ```

- **A wrong password** is tried once, as a JetKVM takes none for a while after a few.
  The window then asks you, until you start the viewer again.
- **When somebody else logs in,** the viewer still waits for <kbd>Reconnect</kbd>, so that it does not throw them out.
  It can do so once when its own login had timed out before, such as while your laptop slept, as the JetKVM then does not say that somebody else is there.

## When somebody else connects

A JetKVM serves one viewer or browser at a time, and the last one to connect wins.
The picture then stops, and **Take Back** takes the computer back.
With [both ways]({{< ref "/docs/jetkvm/both.md" >}}), the viewer uses the direct one meanwhile, where a new viewer asks before it takes over.

## Local Network on macOS

From version 15 on, macOS lets an app reach your local network only with a permission.
Whether the viewer needs it depends on where you start it:

- **In Terminal, the one that comes with macOS, or over SSH,** it needs none.
- **In another app,** such as iTerm or an editor with a terminal, that app needs it.
  If macOS asks whether the app may find devices on your local network, allow it.
  You can change that under **System Settings → Privacy & Security → Local Network**.

Without the permission:

- **If connecting fails with "No route to host" in tmux,** start the viewer outside tmux.
  A tmux server that was started outside your terminal cannot get the permission.
- **If the picture is slow at the JetKVM's Tailscale address,** or one in another VPN, although you are in the same local network, the permission may be missing.
  The video then goes through the VPN, and **Metrics** in the side window says so.
  Allow the app, then connect again.
