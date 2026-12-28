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

- **Connections** are those of your [settings file]({{< ref "/docs/settings/file.md" >}}).
  One is **Not reachable** when neither of its addresses answers.
- **Found** has what answered since the window opened:
  - JetKVMs on your local network, at port 80.
    In a large network, the viewer asks only the 254 addresses around its own.
  - JetKVMs and computers in your Tailscale network, at the ports 80 and 8080.
    For that, `tailscale status --json` has to work on your computer.
- **The field at the bottom** takes any other address, such as one in another network or with another port.

The viewer looks again every 30 seconds.
What you turn off stays under **Found**, and the next search marks it **Not reachable**.
What is in both networks is there twice.

## Addresses

An address in the command skips the list.
The name of the other computer or of its JetKVM in Tailscale is enough:

```sh
jetkvm-desktop office
```

The viewer finds out by itself whether OS Services answers there, at port 8080, or a JetKVM, at port 80.
It asks each time it connects, so the computer may still be off when you start the viewer.

**A JetKVM that is not in your Tailscale network** goes by the address of its web page:

```sh
jetkvm-desktop http://jetkvm.local/
```

**Another port** belongs to the address, and the viewer then tries that one alone:

```sh
jetkvm-desktop office:9000
```

**A connection in the settings file** goes by [its own name]({{< ref "/docs/settings/file.md#names-for-your-connections" >}}), which wins over a computer that has the same one.

The viewer speaks plain HTTP only, which a JetKVM serves by default, and refuses an `https://` address.

## Names

Tailscale's app shows the name of a computer, and `tailscale status` lists those of all.
The short name is enough, and the full one, such as `office.example.ts.net`, works too.
For a computer that somebody [shares](https://tailscale.com/kb/1084/sharing) with you, you need the full one.

Names need [MagicDNS](https://tailscale.com/kb/1081/magicdns), which is on by default in newer Tailscale networks.
Where it is off, give the IP address, which `tailscale status` lists beside the name.
