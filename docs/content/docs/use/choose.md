---
title: Choose a computer
weight: 1
description: "The window that lists your connections and what it finds in your networks, and the addresses that the viewer takes."
---

# Choose a computer

Without an address, the viewer opens a window that lists the computers:

```sh
jetkvm-desktop
```

With `JETKVM_ADDRESS` set, it connects there and does not open this window.

## The list

- **Saved** has the computers that you paired, and the connections of your [settings file]({{< ref "/docs/settings/file.md" >}}).
  A click connects.
  One is **Not reachable** when nothing answers at its addresses.
  Two with the same name have their addresses beside it.
- **Found** has what answered since the window opened, in your local network and in Tailscale:
  - **Pair** stands beside a computer with OS Services that does not know this viewer yet.
    A click asks for [the code]({{< ref "/docs/direct/who-can-connect.md#pair-a-viewer" >}}) that the other computer shows.
  - **JetKVM** stands beside a JetKVM.
- **The field at the bottom** takes any other address, such as one in another network or with another port.

With the keyboard, the arrow keys choose a computer, and <kbd>Enter</kbd> connects there, or to the address when you typed that last.

The viewer looks again each time you come back to the window.
While it stays open, the viewer also looks after 30 seconds, and then less and less often, down to once an hour.
What you turn off stays under **Found**, and the next search marks it **Not reachable**.
A computer that is in both networks is there once.

- **In the local network,** a computer with OS Services answers only if [its owner allowed that]({{< ref "/docs/direct/local-network.md" >}}).
  In a large network, the viewer asks only the 254 addresses around its own.
- **In Tailscale,** the viewer finds something only if `tailscale status --json` works on your computer.

### Forget a computer

Move the pointer over a computer under **Saved**, click the cross, and then **Forget**.
To connect again, you need a new code.

This changes only your side.
[Remove the viewer]({{< ref "/docs/direct/who-can-connect.md#see-and-remove-viewers" >}}) on the other computer too, if it is not to connect any more.
A computer whose key is in your settings goes only from there, and the viewer names the file.

## Switch to another computer

The menu of the computers has all that you saved, and a check mark at the one that is connected:

- **On macOS,** it is **Computers** in the menu bar.
- **On Linux and Windows,** click the name of the computer at the top of [the side window]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}).

Choose another one, and both windows stay where they are and show that one instead.
**Add Computer…** opens a window with what the viewer finds in your networks, and a field for an address.

If you choose again while the viewer reads the list, only the last choice counts.
This includes opening **Pair** or **Forget**.
If the viewer cannot read the settings again, or the entry has disappeared or leads to another computer, the viewer returns to the list and says why.

The next window tells you about interrupted file transfers, power actions and settings changes, even while it connects.
If you switch before a warning about a failed or unconfirmed file transfer has fully faded in, the next window reports it too.
If you switch again before that report appears, it follows you to the next window.
If delivery is unconfirmed, check the Downloads folder on the computer you left before sending the file again.
The microphone is off until you turn it on again.

### Disconnect

**Disconnect** at the end of that menu ends the connection and leads back to the list, with the computer that you left chosen there.
<kbd>Enter</kbd> or a click connects again, faster than a new start.

So the viewer can stay open while you do not need it: no picture comes any more, and the list hardly uses the processor and the network.

## Addresses

An address in the command skips the list.
The name of the other computer or of its JetKVM in Tailscale is enough:

```sh
jetkvm-desktop office
```

The viewer finds out by itself whether OS Services answers there, at port 8080, or a JetKVM, at port 80.
It asks each time it connects, so the computer may still be off when you start the viewer.
When a connection fails, **Choose Another Computer** below the reason leads to the list.

The title of the window is the name that the list shows, or else the address you gave.
If two saved connections lead to the same computer, the viewer saves changes under the one you chose.
If you entered an unsaved address and the computer proves the key of a saved connection, the viewer saves changes under that connection from then on.

**A JetKVM that is not in your Tailscale network** goes by the address of its web page:

```sh
jetkvm-desktop http://jetkvm.local/
```

**Another port** belongs to the address, and the viewer then tries that one alone:

```sh
jetkvm-desktop office:9000
```

**A connection in the settings file** goes by [its own name]({{< ref "/docs/settings/file.md#names-for-your-connections" >}}), which wins over a computer that has the same one.

**A computer that you paired** goes by the name that the list shows under **Saved**.
The viewer then asks only at the addresses where it found that computer before.
At a new one, such as its address in Tailscale after you paired the two at home, choose it in the list once: the list recognizes it there, and a click saves that address too.

The viewer speaks plain HTTP only, which a JetKVM serves by default, so leave out `https://`.

## Names

Tailscale's app shows the name of a computer, and `tailscale status` lists those of all.
The short name is enough, and the full one, such as `office.example.ts.net`, works too.
For a computer that somebody [shares](https://tailscale.com/kb/1084/sharing) with you, you need the full one.

Names need [MagicDNS](https://tailscale.com/kb/1081/magicdns), which is on by default in newer Tailscale networks.
Where it is off, give the IP address, which `tailscale status` lists beside the name.
