---
title: Picture quality
weight: 3
description: "How the picture is scaled to the window, how to get rid of a tear in fast motion, what decodes it on each system, the way around a broken decoder, and its size and rate."
---

# Picture quality

## Scaling

This is how a picture is fitted to a window of another size, from the cheapest to the sharpest.
In a window much smaller than the picture, `area` is smoother than the default, and costs little more.

| Algorithm | A 4K picture in a small window | GPU time at 1920x1080 |
|---|---|---|
| `bilinear` (default) | jagged, shimmering text | 0.1 ms |
| `area` | smooth, without a halo | 0.2 to 0.3 ms |
| `bicubic` | sharper, a faint halo along hard edges | 0.7 ms |
| `lanczos` | sharpest, a stronger halo | 0.9 to 1 ms |

The times are those of [an NVIDIA GTX 1080](https://github.com/romnn/jetkvm-desktop-rs/blob/main/adr/0012-scaling-algorithms-chosen-by-the-user.md#measurements), a card from 2016.
A larger window takes more: 1.6 to 1.7 ms with `lanczos` at 3464x1948.
Where the CPU draws the windows, `bicubic` and `lanczos` take so long that each picture is late.

Choose one under **Scaling** in the settings of the side window, which saves it, or for one start:

```sh
jetkvm-desktop --scaling area office
```

## A tear in fast motion

Where the system allows it, the viewer shows each picture at once, also while the display draws the one before.
So a picture can come up to a refresh earlier, which is 17 ms at 60 Hz.
Fast motion can show a tear then: for a moment, the upper part of the window has the old picture and the lower one the new.
Most desktops hide that, except in full screen.

If you see it and do not like it, let the viewer wait for the display:

```toml {title="~/.config/jetkvm-desktop/config.toml"}
tearing = false
```

It counts from the next start on.
Where the system does not allow a tear at all, the setting changes nothing.

## Decoders

The viewer decodes the video with the first of these that works.
**Settings** in the side window names the one in use.

**On Linux:**

1. Vulkan video
2. NVDEC, on NVIDIA graphics
3. VAAPI, on Intel and AMD graphics, with the libva of your system
4. The processor, which needs [a fast core](https://github.com/romnn/jetkvm-desktop-rs/blob/main/adr/0011-software-decoding-is-the-last-backend.md#measurements) for 4K at 60 pictures a second

**On Windows:**

1. Vulkan video, except on Intel graphics
2. Direct3D 11
3. The processor

**On a Mac:**

1. The hardware decoder of macOS
2. The software decoder of macOS, such as for H.265 on an Intel processor older than the 6th generation, which most Macs have since 2016

### A broken decoder

If the picture is broken, or the viewer ends by itself, try the address that you used before without the graphics card's decoder:

```sh
jetkvm-desktop --software-decoding office
```

The windows still need Vulkan or OpenGL then.
This works on every system.

## The size and the rate of the picture

They come from the other computer, and **Video** in the settings says what arrives, such as `3840 × 2160, 60 Hz, H.265`:

- **Directly,** OS Services captures [the display there]({{< ref "/docs/use/keyboard-and-mouse.md#several-monitors" >}}), and [its graphics card]({{< ref "/docs/getting-started/encoders.md" >}}) encodes the video.
- **Through a JetKVM,** the picture is the one from HDMI, or [the one from OS Services]({{< ref "/docs/behind-jetkvm" >}}).

### On a direct connection

Under **Settings → Direct connection**, you can ask OS Services for a largest **Resolution** (**Automatic**, **4K**, **1440p**, **1080p**), **Frame rate** (**Automatic**, **120**, **60**, **30** pictures a second) and **Bitrate** (**Automatic**, **100**, **50**, **20**, **5** Mbit/s).
Each choice is saved in `[video.direct]` (or `[connections.NAME.video.direct]`) in [the settings file]({{< ref "/docs/settings/reference.md" >}}), where you can also write other values.

For a saved connection, **Use global setting** removes that connection's choice.
Without any choice (**Automatic**), OS Services sends up to 3840x2160, up to 60 pictures a second and up to 50 Mbit/s as the network allows.
Asking for more than 60 pictures a second or more than 50 Mbit/s requires setting it in the viewer, and OS Services allows it by default unless `[video.direct]` in [its own settings]({{< ref "/docs/settings/os-services.md" >}}) sets a lower cap.
OS Services sends at most what the viewer asks for, what its own settings allow, and what its display, its encoder and the network can do.
A smaller resolution keeps the picture's shape and never enlarges a smaller display.
The menu greys out **4K** or **1440p** where it would look the same as a smaller one, as both do on a 1080p display.
This needs OS Services 1.1.0 or newer.
After a change, a small circle turns until the picture has another size, for about five seconds at most.
The [pictures a second in Metrics]({{< ref "/docs/use/metrics.md#to-the-right-of-the-latency" >}}) show what your viewer actually drew.

### Through a JetKVM

Under **Settings → JetKVM**, choose the **Frame rate** and **Bitrate** to ask for when OS Services sends video through a JetKVM.
The viewer saves each choice in `[video.jetkvm]` or `[connections.NAME.video.jetkvm]` in [the settings file]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}).
**Use global setting** removes the connection's choice, and **Use device setting** removes a global choice.
**Automatic** lets the JetKVM choose the rate. Selecting it for both rates restores automatic adaptation on the device.
A JetKVM shows the picture at the size the computer sends.

On a slow path, **30 fps** and **2.5 Mbit/s** can keep the picture and your input from falling behind.
The viewer sends the chosen rates when it connects to the JetKVM and when they change.
The JetKVM keeps those rates for everyone who uses it, including its web page.
