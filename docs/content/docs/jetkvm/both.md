---
title: Use both ways
weight: 3
description: "Connect directly and let the JetKVM take over when that fails: when it does, when it gives way again, and how to choose by hand."
---

# Use both ways

With OS Services on the other computer and a JetKVM plugged into it, the viewer uses the direct way and changes to the JetKVM by itself when that fails.
First, get [the direct way]({{< ref "/docs/direct" >}}) and [the JetKVM]({{< ref "/docs/jetkvm/connect.md" >}}) to work, each by itself.

Then give both, as the viewer cannot tell which computer a JetKVM is plugged into:

```sh
jetkvm-desktop jetkvm --direct office
```

Here, `jetkvm` and `office` are the names of the JetKVM and of the computer in Tailscale.
For a JetKVM that is not in your Tailscale network, give the address that you open in the browser.

To keep both, name the connection in [the settings file]({{< ref "/docs/settings/file.md" >}}):

```toml {title="~/.config/jetkvm-desktop/config.toml"}
[connections.office]
# The JetKVM
address = "jetkvm"

# The computer that it is plugged into
direct = "office"
```

Then choose **office** in the window, or start it by its name:

```sh
jetkvm-desktop office
```

If you did not pair the viewer with `office` before, the picture comes through the JetKVM, and the viewer says **Not paired with office** for a moment.
To pair them:

1. In the side window, open **Settings**, and press <kbd>Pair</kbd> beside **Direct**.
2. Type [the code]({{< ref "/docs/direct/who-can-connect.md#pair-a-viewer" >}}) that `office` shows.

The viewer then changes to the direct way.

If `office` has [a password for viewers]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}), the viewer asks for it when you start it.
If somebody else is connected directly, it asks whether to take over.
The JetKVM stays out of it until you answer, and **Cancel** shows you the computer through the JetKVM.

## When the JetKVM takes over

One of the two is in use at a time, and has the picture, the sound, your input, the clipboard and files.
Unless you choose, that is the direct one whenever it works, as it is the faster one.
The JetKVM only stands in.

The JetKVM takes over:

- when the direct connection breaks, or nothing has come over it for two seconds
- while OS Services is not running, as in the BIOS
- while Windows is locked or asks whether an app may make changes, or another user has the screen
- when OS Services shows a picture but cannot take your keyboard or mouse for two seconds, as when the foreground window on Windows [runs as an administrator]({{< ref "/docs/direct/windows.md#programs-that-run-as-an-administrator" >}})
- when another viewer takes over the direct connection

The direct connection comes back by itself as soon as it can, such as one to two seconds after somebody unlocks Windows or closes the administrator's program.
Until then the viewer tries it again at least every ten seconds.
It does not take the place of another viewer by itself: it comes back once that one has left, or when you press <kbd>Reconnect</kbd> and choose to take over.
With OS Services 1.0.0, it waits for <kbd>Reconnect</kbd> then.
If it needs [a password]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}) that you have not entered, it waits for <kbd>Enter Password</kbd>.

Each change cancels file transfers and turns the microphone off, and the viewer says briefly which connection it is.

## Choose by hand

**Settings** in the side window has the rest under **Connection**:

- **Preferred** chooses the JetKVM by hand.
  This lasts until you change it back or close the viewer.
  The viewer then forgets the password of the computer, and asks for it when you change it back.
- **Direct** and **JetKVM** say how each connection is doing, and what is wrong with it.
  If somebody else has the direct one, it says who, such as **Direct: laptop is connected**, and <kbd>Reconnect</kbd> asks whether to take over.

OS Services 1.0.0 on Windows cannot tell the viewer when an administrator's program is in front.
Choose **JetKVM** under **Preferred** to control it, then **Direct** to switch back.

## A JetKVM with a password

With [its password in a file]({{< ref "/docs/jetkvm/connect.md#without-typing-it" >}}), the JetKVM can take over from the start, and still can when it has ended the login after a time without use.

Otherwise, it is **Locked** under **Connection** at first.
Until you enter the password, the [power controls of the JetKVM]({{< ref "/docs/jetkvm/power.md" >}}) are unavailable, and the viewer asks for it when the JetKVM takes over.

To enter it before that:

1. Choose **JetKVM** under **Preferred**.
2. Enter the password in the viewer.
3. Choose **Direct** again.

The JetKVM can then take over until it ends the login, as your keyboard and mouse do not count as use while you are connected directly.
