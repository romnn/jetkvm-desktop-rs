---
title: Restart, sleep and wake
weight: 8
description: "Restart a Linux computer, put it to sleep or shut it down over a direct connection, and wake it on the local network."
---

# Restart, sleep and wake

Open **Power** in [the side window]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}), or in the menu bar on a Mac.
On macOS, click the viewer's icon beside its latency in the system menu bar to see the computer's name and power actions.
Turn it off in **Settings → Window → Menu bar icon** or set `menu-bar-icon = false` in the settings file.
On a direct connection to Linux, choose **Restart**, **Sleep** or **Shut Down**.
The viewer asks once and names the computer.
Pressing <kbd>Enter</kbd> cancels.

## Allow power requests

On the other computer, [allow a terminal]({{< ref "/docs/use/terminal.md#allow-it" >}}) and restart OS Services.
This gives every paired viewer both a shell as you and the power controls.
Linux can still refuse a request, for example when another user is signed in.

If the controls are missing, check that Linux uses systemd and [update both programs]({{< ref "/docs/run/update.md" >}}).
Older versions work together as before.
A [JetKVM has its own controls]({{< ref "/docs/jetkvm/power.md" >}}), also when you use both ways.

## After a restart

Leave the viewer open.
It connects again as soon as OS Services is back, usually after someone signs in.
[On Linux]({{< ref "/docs/direct/sign-in-screen.md" >}}) and [on a Mac]({{< ref "/docs/direct/mac.md#before-you-sign-in" >}}) you can set up the sign-in screen so you can sign in yourself.
With a JetKVM you can also see the computer start.

**Sent** means that the computer accepted the request.
The connection can end before the answer arrives.
If the outcome is unknown, check the computer before trying again.
The viewer never repeats the request.

## Wake on the local network

1. Enable Wake-on-LAN on the other computer, in its firmware and for its network adapter.
2. While it is awake, connect over the [local network]({{< ref "/docs/direct/local-network.md" >}}) using its local IPv4 address.
3. After **Sleep**, leave that computer selected in the viewer.
   When the connection drops, choose **Wake** in **Power** and confirm.

The viewer sends one packet on the local network.
There is no reply to the packet.
The viewer forgets the address for waking when you leave that computer, pair a replacement or quit.

**Over Tailscale**, an awake computer on the other computer's local network has to send the packet.
The viewer cannot forward it there.
A JetKVM on that network can send it if you set up Wake-on-LAN on the JetKVM.
