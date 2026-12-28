---
title: What the other computer needs
description: "The systems and processors that OS Services runs on, the JetKVMs that it works with, and what a Linux computer needs."
weight: 3
---

# What the other computer needs

[Through a JetKVM]({{< ref "/docs/jetkvm/connect.md" >}}) alone, the other computer needs no program.
This page is about OS Services, a small program on the other computer that sends its screen to yours, and takes your keyboard and mouse:

- A [direct connection]({{< ref "/docs/direct" >}}) needs it, and Tailscale on both computers or [the same home network]({{< ref "/docs/direct/local-network.md" >}}).
- [Behind a JetKVM]({{< ref "/docs/behind-jetkvm" >}}), it adds the clipboard, files, a terminal and a sharper picture.

## Systems

| System | Processor | Video encoder |
| --- | --- | --- |
| Linux | x64 or ARM | Intel, AMD or NVIDIA graphics, or else the processor |
| macOS 12.3 or later | Apple silicon or Intel | The Mac's own, or else the processor |
| Windows 11 | x64 or ARM | Intel, AMD or NVIDIA graphics, or else the processor |

- **On Linux with NVIDIA's own driver and X11,** only the encoder of the card, NVENC, can encode the picture.
  [Graphics cards and encoders]({{< ref "/docs/getting-started/encoders.md" >}}) has the details.
- **Nobody has tried some of these computers yet,** such as those with an ARM processor.
  [Not tried yet]({{< ref "/docs/help/not-tried.md" >}}) lists them.

The computer needs a display, or [something that stands in for one]({{< ref "/docs/direct/no-monitor.md" >}}).

## JetKVM

To use it behind a JetKVM, you need one of these:

- a [JetKVM](https://github.com/jetkvm/kvm) with firmware 0.5.11 or later
- a [JetKVM Mini](https://github.com/jetkvm/mini)

## Linux

If OS Services does not start, or shows an error, check that the computer has what it needs:

- **glibc 2.35 or newer,** for example Debian 12, Ubuntu 22.04 or Fedora 36 and newer.
  On an older system, the AppImage does not start.
- **The VAAPI, EGL and GLES libraries of the computer.**
  They must match the graphics drivers, so the AppImage does not include them.
  A desktop installation has them.
  On a minimal one, install them first, for example on Ubuntu:

  ```sh
  sudo apt install libva2 libva-drm2 libegl1 libgles2
  ```

- **For the video, Linux 5.7 or newer,** or an older kernel to which its maker added `DRM_IOCTL_MODE_GETFB2`.
  An X11 session on NVIDIA's own driver does not need this.
- **FUSE, only to open the AppImage.**
  If it reports a FUSE error, run it with `--appimage-extract-and-run` as the first option, or install the program `fusermount3` (the package `fuse3` on Debian and Ubuntu).
  The installed service does not use FUSE.
- **`zenity` for the dialogs,** only behind a JetKVM.
  [Without it]({{< ref "/docs/behind-jetkvm/linux.md#without-dialogs" >}}), you allow the JetKVM from a terminal.
