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
- **Found** has what answered since the window opened, in your local network and in Tailscale:
  - **Pair** stands beside a computer with OS Services that does not know this viewer yet.
    A click asks for [the code]({{< ref "/docs/direct/who-can-connect.md#pair-a-viewer" >}}) that the other computer shows.
  - **JetKVM** stands beside a JetKVM.
- **The field at the bottom** takes any other address, such as one in another network or with another port.

The viewer looks again every 30 seconds.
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

## Addresses

An address in the command skips the list.
The name of the other computer or of its JetKVM in Tailscale is enough:

```sh
jetkvm-desktop office
```

The viewer finds out by itself whether OS Services answers there, at port 8080, or a JetKVM, at port 80.
It asks each time it connects, so the computer may still be off when you start the viewer.
When a connection fails, **Choose Another Computer** below the reason leads to the list.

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
