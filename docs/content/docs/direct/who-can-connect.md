---
title: Who can connect
description: "The service asks for no password. Which computers can see and control yours, the Tailscale rule that allows only your own devices, and what the service refuses."
weight: 1
---

# Who can connect

> [!WARNING]
> As soon as OS Services runs for a direct connection, every computer in your Tailscale network can see and control the other computer, without a password.

Such a computer can also:

- read and replace the clipboard
- send files
- hear the sound
- on Linux, talk to programs
- with [`--terminal`]({{< ref "/docs/use/terminal.md" >}}), open a shell as you, also while the screen is locked

Nothing on the screen of the other computer tells that a viewer is connected.
The [log]({{< ref "/docs/run/logs.md" >}}) names each one.

## Allow only your own devices

Tailscale encrypts the connection, and its [access controls](https://tailscale.com/kb/1018/acls) decide who reaches the service.
This rule allows only your own devices:

```json
{
  "grants": [
    { "src": ["autogroup:member"], "dst": ["autogroup:self"], "ip": ["8080"] }
  ]
}
```

Rules only add to each other, so two things belong into the same edit:

- **Remove the default rule, which allows everything.**
  This one has no effect until then.
- **Add rules for the other connections that you need,** such as SSH and a JetKVM, or you lock yourself out.

A device with a [tag](https://tailscale.com/kb/1068/tags) belongs to no user, so the rule above leaves it out.

## Who shares an address

The service cannot tell apart who uses an address of the network.
So once a computer may connect, all of these can:

- every program and every user on it
- every container on it, which Docker by default lets out under the address of the computer
- every device in a network whose router passes connections on under its own address

Give a [tag](https://tailscale.com/kb/1068/tags) to a server whose programs or containers must not reach your desktop.

A JetKVM at the other computer is another way in: whoever connects to that sees and controls the computer at the same time.

## What the service refuses

Who in your Tailscale network can connect is up to Tailscale.
Besides that, the service refuses:

- to listen on any other address, such as one of the local network
- connections from other users of the same computer
- connections from web pages
- on Linux, everything that does not come in through Tailscale's network interface, `tailscale0`

Tailscale needs a network interface on the computer: with its [userspace networking](https://tailscale.com/docs/concepts/userspace-networking), the service only waits.
When you switch Tailscale to another network, its computers can connect, and those of the one before cannot.

While your service does not run, another user of the computer can listen at its port, and a viewer cannot tell the difference.

### On Windows

The service knows Tailscale's network interface by the ID that Tailscale gives it.
With its default network settings, Windows drops packets for its address that come in elsewhere.
No other program can listen at the same address and port while the service has them open.

If you turned on that Windows forwards packets for other computers, it takes them, and the service refuses every viewer that it would not answer through Tailscale.
As a subnet router or an exit node, Tailscale does not turn that on.

The service decides this when a viewer comes.
If on such a computer only the way to that viewer changes later, for example because you remove its computer from the network, the packets of the open connection can go to the local network until the service notices the loss.
The one time that we tried it, that took 13 seconds.

Nobody there can read the picture, the sound or the input, which are encrypted, or take control.
The packets that only check the connection are signed, but not encrypted.

### On a Mac

A Mac has no name for Tailscale's interface to go by.
There the service listens at the address of the first `utun` interface that has one in Tailscale's range `fd7a:115c:a1e0::/48`.

With its default network settings, macOS drops packets for that address that come in elsewhere, unless the Mac forwards packets for other computers.
