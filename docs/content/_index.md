---
title: jetkvm-desktop
description: "Show and control another computer, with or without a JetKVM: a viewer for Linux, macOS and Windows, with its sound, clipboard and files."
intro:
  lead: Show and control another computer, with or without a JetKVM.
  about: >-
    A desktop app that reaches it directly over Tailscale, with a small program on the other
    computer, or through a JetKVM, a small device on its video port and USB.
  install:
    command: brew install romnn/tap/jetkvm-desktop
    systems: 'For Linux and macOS. [Windows and other ways to install]({{< ref "docs/getting-started/install.md" >}}). Next, [set up the other computer](#two-ways).'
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
      between: Tailscale
      choose: The fast way, for Linux, Windows 11 or macOS, once you have signed in there.
      more: The other computer runs OS Services, a small program.
      next: 'Set it up on [Linux]({{< ref "docs/direct/linux.md" >}}), [Windows]({{< ref "docs/direct/windows.md" >}}) or [a Mac]({{< ref "docs/direct/mac.md" >}})'
    - name: Through a JetKVM
      device: JetKVM
      choose: The way that always works, with any system and in the BIOS. It can also switch the computer on.
      more: 'OS Services [behind it]({{< ref "docs/behind-jetkvm" >}}) adds the clipboard and files.'
      next: 'Set it up with [a JetKVM]({{< ref "docs/jetkvm/connect.md" >}})'
---

With both, the JetKVM [takes over by itself]({{< ref "docs/jetkvm/both.md" >}}) when the direct way fails.

## What it is not for

- **Administering Windows directly.**
  You can use it, but its lock screen and [a few other things]({{< ref "docs/direct/windows.md#what-does-not-work" >}}) need a JetKVM.
- **Music through a JetKVM**, whose sound has speech quality.
- **Several viewers at once.**
  A new one takes the place of the last.

[The viewer](https://github.com/romnn/jetkvm-desktop-rs) and [OS Services](https://github.com/romnn/os-services) are open source.
