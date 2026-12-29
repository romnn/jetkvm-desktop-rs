---
title: OS Services behind a JetKVM
description: "What OS Services on the other computer adds to a JetKVM, in the viewer and in the browser, how to turn it on, and how it runs."
weight: 4
collapsed: true
---

# OS Services behind a JetKVM

A JetKVM alone gives you the picture, the sound, the keyboard and the mouse.
With OS Services on the computer that it is plugged into, it also gives you:

- [the clipboard and files]({{< ref "/docs/use/clipboard-and-files.md" >}})
- [a shell]({{< ref "/docs/use/terminal.md" >}})
- a picture in up to 3840x2160 that OS Services captures there, instead of the one from HDMI
- a pointer that stays on the monitor that you see, [where there are several]({{< ref "/docs/use/keyboard-and-mouse.md#several-monitors" >}})
- [the screen as text]({{< ref "/docs/behind-jetkvm/screen-as-text.md" >}})

You do not need the viewer for this: it works on the JetKVM's web page in a browser too.

[JetKVM's own OS Services](https://github.com/jetkvm/os-services) does the same.
These pages are about [this fork](https://github.com/romnn/os-services), and also call it the service.

## Turn it on

On the JetKVM's web page, turn on **Settings → OS Services → Enable OS Services**.
Without that, the service finds no JetKVM.
Then go on with the system of the computer:

- **[Linux]({{< ref "/docs/behind-jetkvm/linux.md" >}})**
- **[Windows]({{< ref "/docs/behind-jetkvm/windows.md" >}})**
- **[Mac]({{< ref "/docs/behind-jetkvm/mac.md" >}})**

The service then asks there once whether to [allow the JetKVM]({{< ref "/docs/behind-jetkvm/allow.md" >}}).

In the viewer, **OS Services** in the settings of [the side window]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}) says how far it is:

| It says | What it means |
|---|---|
| **Off** | it is off in the JetKVM's settings |
| **Not connected** | OS Services on the other computer has not connected to the JetKVM; [its log]({{< ref "/docs/help/jetkvm-messages.md" >}}) says why |
| **Waiting for approval** | someone at the other computer has to allow the JetKVM |
| **Connected** | it works |

## How it runs

- **Who it runs for:** it runs in the desktop session of the user who is signed in.
  The operating system starts it when that user signs in, and again a few seconds after a failure.
- **Settings:** you change all of them on the JetKVM's web page.
  The service has none of its own.
- **A display:** for video, the computer needs the JetKVM's display over HDMI, or one of its own, such as a laptop panel or a monitor.
- **Without video from the service,** the JetKVM shows the video from its HDMI capture.
  When the picture changes from one to the other, the viewer says briefly where it comes from now.
  The clipboard, the terminal and file transfer still work.
