---
title: Not tried yet
weight: 5
description: "The computers and devices on which nobody has used the viewer or OS Services yet, and what was tried instead."
---

# Not tried yet

Nobody has tried these on the real thing yet.
If you do, say how it went, also when it works: in an issue [of the viewer](https://github.com/romnn/jetkvm-desktop-rs/issues) or [of OS Services](https://github.com/romnn/os-services/issues).

## This computer

- **A Mac with an Intel processor**, or with macOS 11.
  The tests run on a virtual Intel Mac with macOS 26.
- **Windows with a graphics card.**
  The tests run on Windows without one.
  If the picture is broken, try it [without the graphics card's decoder]({{< ref "/docs/settings/picture.md#a-broken-decoder" >}}).
- **An ARM computer with Linux or Windows.**
  The tests run on x86-64 there.
- **OpenGL with a graphics card.**
  It was tried with Mesa's software OpenGL.
- **Sound and microphone in the viewer on macOS and Windows.**
  `--no-audio` leaves both out.
- **[A recording]({{< ref "/docs/use/record.md" >}}) with the sound of a real computer,** and any on macOS or Windows.
  On Linux, one of a minute through a JetKVM with a microphone is whole.

## The other computer

- **A real Mac whose [sound moves to the viewer]({{< ref "/docs/use/sound-and-microphone.md#directly" >}}).**
- **A real Mac whose [login window]({{< ref "/docs/direct/mac.md#before-you-sign-in" >}}) a viewer uses.**
  It works in a virtual machine with macOS 26.
- **A real Windows computer, shown directly.**
  It works in virtual machines with one display, where the processor encodes the picture.
  Nobody has tried a graphics card that encodes it, or several displays.
- **A Mac or a real Windows computer [in the home network]({{< ref "/docs/direct/local-network.md" >}}),** without Tailscale.
  That was tried with Linux in a virtual machine, and the rules for the firewall of Windows on Windows Server 2025.
- **A Mac with an Intel processor,** directly or behind a JetKVM.
  The tests of OS Services pass on GitHub's.
- **An ARM computer with Linux or Windows.**
  The tests of OS Services pass on GitHub's.
- **Boards such as a Raspberry Pi,** and other ARM computers with a graphics chip of their own.
  Their drivers may keep the picture in a layout that only that chip can read, and [nobody knows yet]({{< ref "/docs/getting-started/encoders.md" >}}) where it works.
- **A plug that stands in for a monitor,** on a [computer without one]({{< ref "/docs/direct/no-monitor.md" >}}).
- **Other displays of a virtual machine with Linux** than virtio, QXL and standard VGA of QEMU.

## Your microphone

- **Through a real JetKVM.**
- **Directly to a real Linux computer.**
  It was tried in virtual machines only.
- **[Directly to a Mac]({{< ref "/docs/use/sound-and-microphone.md#directly-to-a-mac" >}}).**
  Nobody knows yet whether a normal Mac loads the driver for it.
- **With older sound servers** on the other computer than PipeWire 1.0 and PulseAudio 16.

## A TV

- **The viewer's own picture in the Moonlight app of a TV.**
  A test clip has played there on an Apple TV.
- **AirPlay with another TV than one from LG,** and Google Cast with any.
  [Stream to a TV]({{< ref "/docs/use/tv.md" >}}) says what they were tried with.
