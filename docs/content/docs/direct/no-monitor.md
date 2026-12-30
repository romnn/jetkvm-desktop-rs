---
title: A virtual machine, or no monitor
description: "What a virtual machine or a computer without a monitor needs, so that a viewer has a picture to show and someone is signed in."
weight: 8
---

# A virtual machine, or no monitor

A direct connection shows what is on a display.
A computer without one has no picture to show, but something can stand in for it.

## A real computer

It needs a plug that stands in for a monitor, sold as a dummy plug or display emulator.
Look for one that does 3840x2160 at 60 Hz: many that say 4K do only 30 Hz.
To use a real monitor again, pull the plug out.

We have not tried one yet.

## A virtual machine

It has the size of its display in its own settings.
The processor encodes the picture, as [most virtual machines have no encoder]({{< ref "/docs/getting-started/encoders.md#without-an-encoder" >}}).

### With Linux

The virtual machine is set up as [any other computer]({{< ref "/docs/direct/linux.md" >}}).
It needs a display that has a DRM driver, which you see in this folder:

```console
$ ls /sys/class/drm
card0  card0-Virtual-1  renderD128  version
```

- A name such as `card0-Virtual-1` is a display.
- `renderD128` alone is none.

Tested are the displays virtio, with and without 3D acceleration, QXL and standard VGA of QEMU.

## Sign in by itself

On Linux, you can [sign in from the viewer]({{< ref "/docs/direct/sign-in-screen.md" >}}) after a restart.
If you prefer automatic sign-in, in GNOME turn on **Settings → System → Users → Automatic Login**.

**Everyone who can switch the computer on is then signed in as you**, and can open your files with a keyboard and a monitor.
So do this only where you trust everyone who can reach the computer.

A disk that asks for a password when the computer starts still needs someone there.

## Stay awake

A computer that sleeps cannot be reached.
In GNOME, turn off **Settings → Power → Automatic Suspend**.

While a viewer is connected directly, OS Services [keeps the computer awake]({{< ref "/docs/settings/os-services.md#keep-awake" >}}).
