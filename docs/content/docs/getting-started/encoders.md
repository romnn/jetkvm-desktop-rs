---
title: Graphics cards and encoders
description: "What encodes the video on each system, what happens without an encoder, and what NVIDIA cards, Fedora and ARM computers need."
weight: 4
---

# Graphics cards and encoders

This page is about OS Services on the other computer.
[Picture quality]({{< ref "/docs/settings/picture.md#decoders" >}}) has what decodes the video on yours.

The graphics card there encodes the video, both directly and behind a JetKVM:

| System | Encoder |
| --- | --- |
| Linux | VAAPI (Intel and AMD) or NVENC (NVIDIA) |
| Windows | Quick Sync (Intel), NVENC (NVIDIA) or AMF (AMD) |
| Mac | The Mac's own |

For a direct connection, the [log]({{< ref "/docs/run/logs.md" >}}) names the encoder, as in `direct: capturing card0-DP-1 at 2560x1440 with h264_vaapi`.

## Without an encoder

If none of them opens, as in most virtual machines, the processor encodes the video by itself, in H.264 and up to 3840x2160.

That takes about one core at 1920x1080 while the screen moves, and up to two on a larger screen.
When the processor is too slow for a direct connection, there are fewer pictures, and none waits in a queue.

On Windows and macOS, OS Services checks each hardware encoder at the size of the picture it has to send.
If an encoder fails while you are connected, it tries the others before switching to the processor.

## Intel and AMD on Linux

The encoder needs the VAAPI driver of the card.
If the log says `Failed to initialise VAAPI connection`, go through these steps:

1. Run `vainfo`, from the package `vainfo` on Debian and Ubuntu, or `libva-utils` on Fedora and Arch Linux.
   If it shows an error and no list of profiles, the driver did not load.

2. Install the driver of your card:

   | Graphics | Debian, Ubuntu | Fedora | Arch Linux |
   | --- | --- | --- | --- |
   | Intel | `intel-media-va-driver` or `intel-media-va-driver-non-free` | `libva-intel-media-driver` | `intel-media-driver` |
   | Intel before Broadwell, such as Haswell | `i965-va-driver` | `libva-intel-driver`, from RPM Fusion | `libva-intel-driver` |

   For AMD, install the Mesa VA drivers package of your distribution.

3. Make sure that `LIBVA_DRIVER_NAME` is not set to a wrong value.

4. [Restart the service]({{< ref "/docs/run/start.md#restart" >}}).

On Fedora, these help:

- **`openh264`** lets the graphics card do a part of the work.
- **`mesa-va-drivers-freeworld`** from RPM Fusion lets it do all of it, with AMD graphics.

## NVIDIA on Linux

With NVIDIA's own driver, the service sends video in Wayland and X11 sessions.

**In an X11 session,** it copies the picture from the X server and does not use the capture helper.
If NVENC is missing or busy, OS Services newer than 1.0.0 uses the processor to encode H.264 and tries NVENC again while you watch.

**In a Wayland session,** the graphics card that shows the display also encodes the video when it can.
If `CUDA_VISIBLE_DEVICES` is set and leaves out that card, start the service without the variable.

## ARM processors

**On Linux,** the service also runs on 64-bit ARM, such as servers and single-board computers.
Its tests pass there on one of GitHub's computers, but nobody has tried it on a real board yet.

- **An AMD card** encodes with VAAPI, and an NVIDIA card with NVENC, as on x64.
- **The encoders of boards,** such as that of a Jetson, are not used.
  There the processor encodes, if it can read the picture of the display.
- **Drivers such as those for Raspberry Pi, Rockchip and Apple computers** may keep the picture in a layout that only the graphics chip can turn into pixels.
  Nobody knows yet where that works.

**On Windows with an ARM processor,** the processor always encodes the video.
A session with a simulated JetKVM works on one of GitHub's computers, but nobody has tried it on a real one yet.
