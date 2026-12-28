---
title: jetkvm-desktop
description: "Show and control another computer, with or without a JetKVM: a viewer for Linux, macOS and Windows, with its sound, clipboard and files."
intro:
  lead: Show and control another computer, with or without a JetKVM.
  about: >-
    A desktop app for Linux, macOS and Windows. Connect directly over your network, or through a
    JetKVM, a small device that you plug into the other computer.
  install:
    command: brew install romnn/tap/jetkvm-desktop
    systems: 'Homebrew, on Linux and macOS. [Windows and other ways to install]({{< ref "docs/getting-started/install.md" >}}). Next, [set up the other computer](#two-ways).'
  picture:
    name: hero
    alt: >-
      Another computer's desktop in the viewer, and beside it the side window with the latency, the
      JetKVM, the network and this computer
  does: >-
    You see its screen, [hear its sound]({{< ref "docs/use/sound-and-microphone.md" >}}), and use your
    own keyboard and mouse there.
    You can also share [the clipboard]({{< ref "docs/use/clipboard-and-files.md" >}}), send files, open
    [a shell]({{< ref "docs/use/terminal.md" >}}), and play the picture [on a TV]({{< ref "docs/use/tv.md" >}}).
  choice: Two ways to reach it, and you need only one
  ways:
    - name: Directly
      between: Network
      why: It is the fast way, with no device in between, and lets in only viewers that you paired.
      facts:
        - name: Works with
          text: Linux, Windows 11 and macOS, once you have signed in there
        - name: Needs
          text: 'OS Services, a small program, on the other computer, and Tailscale on both, or [the same home network]({{< ref "docs/direct/local-network.md" >}})'
        - name: Set it up
          text: '[Linux]({{< ref "docs/direct/linux.md" >}}), [Windows]({{< ref "docs/direct/windows.md" >}}) or [Mac]({{< ref "docs/direct/mac.md" >}})'
    - name: Through a JetKVM
      device: JetKVM
      why: It works before the system starts, and can switch the computer on.
      facts:
        - name: Works with
          text: Any system, and the BIOS
        - name: Needs
          text: A JetKVM on the video port and USB of the other computer
        - name: Set it up
          text: '[First connection]({{< ref "docs/jetkvm/connect.md" >}})'
---

With both, the JetKVM [takes over by itself]({{< ref "docs/jetkvm/both.md" >}}) when the direct way fails.
A JetKVM alone has no clipboard and files, which [OS Services adds]({{< ref "docs/behind-jetkvm" >}}).

You pair the viewer with the other computer once, with a code, and [nobody else can connect]({{< ref "docs/direct/who-can-connect.md" >}}) directly.

## What it is not for

- **The lock screen of Windows, directly.**
  That and [a few other things]({{< ref "docs/direct/windows.md#what-does-not-work" >}}) need a JetKVM.
- **Music through a JetKVM**, whose sound has speech quality.
- **Several viewers at once.**
  A new one asks before it takes over, except at a JetKVM.

The source is on GitHub: [the viewer](https://github.com/romnn/jetkvm-desktop-rs) and [OS Services](https://github.com/romnn/os-services).
