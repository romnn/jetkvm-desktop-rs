---
title: Connect directly
description: "Show and control another computer straight over Tailscale or your home network, without a JetKVM in between, and what to expect there."
weight: 2
---

# Connect directly

The viewer shows and controls another computer straight over [Tailscale](https://tailscale.com) or your home network, and no JetKVM in between has to pass the picture on.
For that, the other computer runs [this fork of OS Services](https://github.com/romnn/os-services), which these pages also call the service.
The [original](https://github.com/jetkvm/os-services) takes no direct connections.

**The other computer** is the one that you want to see, and **this computer** is the one that you sit at.

## Set up the other computer

One page goes from nothing to the first picture, over Tailscale:

- **[Linux]({{< ref "/docs/direct/linux.md" >}})**, or [Linux without a desktop environment, or over SSH]({{< ref "/docs/direct/linux-ssh.md" >}})
- **[Windows]({{< ref "/docs/direct/windows.md" >}})** 11
- **[Mac]({{< ref "/docs/direct/mac.md" >}})** with macOS 12.3 or later

These two do it in another way:

- **[At home, without Tailscale]({{< ref "/docs/direct/local-network.md" >}}),** where both computers are in the same network
- **[Your own computers, without a code]({{< ref "/docs/direct/without-codes.md" >}}),** where a dotfile manager or a script has your settings

## What the other computer needs

- **For a picture it needs a display,** or [something that stands in for one]({{< ref "/docs/direct/no-monitor.md" >}}).
- **Normally, someone has signed in there.**
  [On Linux]({{< ref "/docs/direct/sign-in-screen.md" >}}) and [on a Mac]({{< ref "/docs/direct/mac.md#before-you-sign-in" >}}) you can also connect at the sign-in screen after a restart.
- **It is awake.**
  A computer that sleeps cannot be reached.

## What to expect

- **You pair the two computers once,** with a code that the other one shows.
  Nobody else [can connect]({{< ref "/docs/direct/who-can-connect.md" >}}).
  If you like, the other one also [asks for a password]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}) each time.
- **The keyboard and the mouse** need one more step on a Wayland desktop, and a permission on a Mac.
  Until then, the settings in [the side window]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}) say how to allow them.
- **Windows keeps some things to itself,** such as its lock screen.
  [What does not work]({{< ref "/docs/direct/windows.md#what-does-not-work" >}}) has the list.
- **Both programs need the same major version,** such as 1.0.3 and 1.2.0.
  Otherwise the viewer says [which of the two to update]({{< ref "/docs/run/update.md#versions" >}}).
- **After an update of OS Services,** [start it again]({{< ref "/docs/run/update.md#for-a-direct-connection" >}}).
  Until then, the old version goes on.

[Use it]({{< ref "/docs/use" >}}) says what works then, from the keyboard to the microphone.

## When somebody else is connected

OS Services serves one viewer at a time.
If `laptop` is connected to `office`, the next viewer says so, and asks:

{{< window "take-over" "The viewer says that laptop is connected to office, with the buttons Take Over and Cancel" >}}

- **Take Over** connects you, and `laptop` is disconnected.
- **Cancel** changes nothing.

On `laptop`, the picture then stops, and the viewer says who took over.
**Take Back** there connects again, and asks the same question if you are still connected.

A viewer that connects again by itself, as after a break in the network, never takes over from another one.
It says who is connected instead, and asks when you press <kbd>Reconnect</kbd>.

Someone at a JetKVM on that computer still sees and controls it while you are connected directly.
