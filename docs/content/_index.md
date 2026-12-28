---
title: jetkvm-desktop
description: "Show and control another computer, with or without a JetKVM: a viewer for Linux, macOS and Windows, with its sound, clipboard and files."
intro:
  lead: Show and control another computer, with or without a JetKVM.
  about: >-
    A desktop app that reaches the other computer over Tailscale, or through a JetKVM, a small device
    on its video port and USB.
  install:
    command: brew install romnn/tap/jetkvm-desktop
    systems: 'On Linux and macOS, or [without Homebrew, on Windows too]({{< ref "docs/getting-started/install.md" >}}). Then [reach the other computer](#two-ways).'
  picture:
    name: hero
    alt: >-
      Another computer's desktop in the viewer, and beside it the side window with the latency, the
      JetKVM, the network and this computer
  does: >-
    You see its screen, [hear its sound]({{< ref "docs/use/sound-and-microphone.md" >}}), and use your
    own [keyboard and mouse]({{< ref "docs/use/keyboard-and-mouse.md" >}}) there.
    You can also share [the clipboard]({{< ref "docs/use/clipboard-and-files.md" >}}), send [files]({{< ref "docs/use/clipboard-and-files.md#files" >}}), open
    [a shell]({{< ref "docs/use/terminal.md" >}}), and play the picture [on a TV]({{< ref "docs/use/tv.md" >}}).
  choice: Two ways to reach it, and you need only one
  ways:
    - name: Directly
      between: Tailscale
      choose: For a computer with Linux, Windows 11 or macOS that is on, and where you are signed in.
      why: >-
        It is the fast way, as no device in between has to pass the picture on.
        The other computer runs OS Services, a small program.
      next: 'Set it up on [Linux]({{< ref "docs/direct/linux.md" >}}), [Windows]({{< ref "docs/direct/windows.md" >}}) or [a Mac]({{< ref "docs/direct/mac.md" >}})'
    - name: Through a JetKVM
      device: JetKVM
      choose: For any other system, for the BIOS, and to switch a computer on.
      why: >-
        It always works, even when the system does not start.
        With OS Services [behind it]({{< ref "docs/behind-jetkvm" >}}), you also get the clipboard and files.
      next: 'Set it up with [a JetKVM]({{< ref "docs/jetkvm/connect.md" >}})'
---

With both, the JetKVM [takes over by itself]({{< ref "docs/jetkvm/both.md" >}}) when the direct way fails.

## What it is not for

- **Administering Windows without a JetKVM.**
  Windows keeps its lock screen and [a few other things]({{< ref "docs/direct/windows.md#what-does-not-work" >}}) from the direct way.
- **Music through a JetKVM**, whose sound has speech quality.
- **Several viewers at once.**
  Each of the two ways has one, and the last one to connect takes its place.

[The viewer](https://github.com/romnn/jetkvm-desktop-rs) and [OS Services](https://github.com/romnn/os-services) are open source.
