---
title: Connect directly to a Mac
linkTitle: Mac
description: "From nothing to the first picture of a Mac in the viewer, over Tailscale, with the permissions that macOS asks for."
weight: 5
---

# Connect directly to a Mac

This page sets up OS Services, the service, on a Mac with macOS 12.3 or later, so that you see and control it from this computer.
**The Mac** is the computer that you want to see, and **this computer** is the one that you sit at.

The service starts when you sign in at the Mac.
[Before you sign in](#before-you-sign-in) says how to connect earlier.
The Mac has to be awake and needs a display for the picture.

## Before you start

1. Install [Tailscale](https://tailscale.com/download) on both computers, and sign in to the same network.
   Without Tailscale, two computers [in the same home network]({{< ref "/docs/direct/local-network.md" >}}) reach each other too.
2. On this computer, install the viewer with [Homebrew](https://brew.sh), or [without it]({{< ref "/docs/getting-started/install.md" >}}):

   ```sh
   brew install romnn/tap/jetkvm-desktop
   ```

3. If the Mac already has **IP-KVM OS Services** from JetKVM, [remove it]({{< ref "/docs/run/remove.md#on-a-mac" >}}) first, because Homebrew does not replace it.

## Set it up

Do steps 1 to 4 on the Mac.

1. Install the service with [Homebrew](https://brew.sh):

   ```sh
   brew install romnn/tap/os-services
   ```

   This also puts **IP-KVM OS Services** into **Applications**, since macOS gives permissions only to an app.
   Do not open it: that starts the service for a JetKVM.

2. Start the service, now and each time you sign in:

   ```sh
   ipkvm-os-services --install-service --serve
   ```

   macOS may say that the app added items that run in the background.
   You need the code that the command shows only after step 4.

3. macOS asks for two permissions and, from macOS 15 on, can ask for a third.
   In **System Settings → Privacy & Security**, turn on **IP-KVM OS Services** in these lists.

   - **Screen & System Audio Recording,** or up to macOS 13 **Screen Recording,** lets the viewer see the screen and, from macOS 13 on, hear the sound.
   - **Accessibility** lets the viewer use the keyboard and the mouse.
   - **System Audio Recording Only** is a second list under **Screen & System Audio Recording** from macOS 15 on.
     It lets the Mac silence its own speakers [while you listen]({{< ref "/docs/use/sound-and-microphone.md#directly" >}}).
     Without it, the speakers stay on and everything else works.
     If you grant it later, [restart the service]({{< ref "/docs/run/start.md#restart" >}}).

   [macOS 27 has other names](#the-second-permission-on-macos-27) for the second one.

4. Run the command of step 2 again.
   The permissions count from then on.

   It shows a code of eight digits, which is valid for two minutes, and the command for another one:

   ```text
   The code is 4821 5093
   ```

5. On this computer, start the viewer:

   ```sh
   jetkvm-desktop
   ```

   After some seconds, the Mac appears under **Found**, with **Pair** beside it.
   Click it, and type the code.

   {{< window "pairing-code" "The viewer asks for the code from office, with a field for eight digits" >}}

   If the Mac is not in the list, enter its name in Tailscale at the bottom of the window.
   Tailscale's app shows the name, and `tailscale status` lists it.

You now see the desktop, and can type and click there.
If not, [Troubleshooting]({{< ref "/docs/help/troubleshooting.md" >}}) goes on from what you see.
If the viewer shows no picture or takes no input, a permission may still be missing, and the log on the Mac says which one:

```sh
tail ~/Library/Logs/IP-KVM\ OS\ Services/direct.log
```

**Next time,** the Mac stands under **Saved**, and one click connects without a code.

**If the code was too old,** or for another viewer, this shows a new one on the Mac:

```sh
ipkvm-os-services --pair
```

[Who can connect]({{< ref "/docs/direct/who-can-connect.md" >}}) says how to see and remove viewers.

### The second permission on macOS 27

- **From 27.0 to 27.2,** it is called **Device Control and Data Access**.
- **From 27.3 on,** it is **System & App Protection Override**.
  If the app is not in that list, add it.
  Then click **Bypass System Protections**, so that the viewer can control the whole desktop.

## Before you sign in

An administrator can let your viewers reach the Mac's login window, so that you can sign in from this computer.
This needs OS Services newer than 1.1.0.

> [!WARNING]
> **Every viewer that your account knows can then see the login window and try passwords there.**
> [A password for viewers]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}) also counts there.

1. [Set it up](#set-it-up) first, and connect from this computer once.

2. On the Mac, run this with the short name of your account, which `whoami` shows:

   ```sh
   sudo "$(command -v ipkvm-os-services)" --install-mac-sign-in "$(whoami)"
   ```

   This copies the app to a folder that only the system can change, and starts that copy at the login window.
   **Run the command again after each update of OS Services.**

3. Sign out, and connect from this computer.

4. The first time, macOS asks over the login window whether the app may record the screen.
   Click **Allow** in the viewer.
   Until then, the viewer may show no picture for a few seconds.

Type your name and password as at the Mac.
The viewer then reconnects to your desktop by itself.

- **With FileVault,** someone has to unlock the disk at the Mac after a restart.
  Until then, no program runs, and no viewer can connect.
- **Tailscale's app for the Mac connects only after someone signs in.**
  Before that, connect [from the local network]({{< ref "/docs/direct/local-network.md" >}}), or run Tailscale's [`tailscaled`](https://github.com/tailscale/tailscale/wiki/Tailscaled-on-macOS) instead of the app.
- **Only the picture, the keyboard and the mouse work there.**
  Pairing, the clipboard, files, sound and the terminal come with your desktop.
- **If you stay signed in** and only switch to the login window, the viewer has no picture.

It was tried on macOS 26 in a virtual machine, and [not yet on a real Mac]({{< ref "/docs/help/not-tried.md" >}}).

To turn it off again:

```sh
sudo "$(command -v ipkvm-os-services)" --uninstall-mac-sign-in
```

## What to know on a Mac

- **The picture** is as sharp as macOS draws the desktop, also on a Retina display.
- **Without the first permission,** a viewer gets neither picture nor sound.
  Without the second one, it cannot type or click, but it still sees the screen, exchanges clipboard text and sends files.
- **After updating OS Services,** macOS 15 or later can ask for **System Audio Recording Only** the first time the service starts.
- **From macOS 15 on,** macOS asks again from time to time whether the app may go on recording the screen.
  Until someone allows that at the Mac, a viewer may get no picture.
- **If the service does not start after you sign in,** turn the app on in **System Settings → General → Login Items & Extensions**.
- **While you are connected directly,** the Mac stays awake and its display on, unless you set [`keep-awake = false`]({{< ref "/docs/settings/os-services.md#keep-awake" >}}).
  So that you can reach it at any other time, look for **Prevent automatic sleeping** in its energy or battery settings.
- **If the display sleeps or you unplug it,** OS Services newer than 1.0.0 keeps the connection open.
  You can still use the clipboard, transfer files and use an open terminal.
  The picture returns with the display.
  [A plug that stands in for a display]({{< ref "/docs/direct/no-monitor.md" >}}) helps if there is no monitor.
- **A Mac with an Intel processor** has not been tried yet.
  Homebrew warns that it no longer supports such a Mac, but installs the service.
