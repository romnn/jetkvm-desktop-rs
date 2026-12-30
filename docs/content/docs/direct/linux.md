---
title: Connect directly to a Linux computer
linkTitle: Linux
description: "From nothing to the first picture of a Linux computer in the viewer, over Tailscale, with Homebrew or the AppImage."
weight: 2
---

# Connect directly to a Linux computer

This page sets up OS Services, the service, on a computer with Linux, so that you see and control it from yours.
**The other computer** is the one with Linux that you want to see, and **this computer** is the one that you sit at.

The other computer needs:

- **A desktop with systemd,** such as GNOME or KDE, where you are signed in.
  [Without a desktop environment, or over SSH]({{< ref "/docs/direct/linux-ssh.md" >}}), some steps differ.
- **A display,** or [something that stands in for one]({{< ref "/docs/direct/no-monitor.md" >}}).
- **To be awake.**
  After a local connection you can [wake it from the viewer]({{< ref "/docs/use/power.md#wake-on-the-local-network" >}}) if it takes Wake-on-LAN.

[A computer with an ARM processor]({{< ref "/docs/getting-started/encoders.md#arm-processors" >}}) works too, but nobody has tried a real one yet.

## Before you start

1. Install [Tailscale](https://tailscale.com/download) on both computers, and sign in to the same network.
   On Linux, this command signs you in:

   ```sh
   sudo tailscale up
   ```

   Without Tailscale, two computers [in the same home network]({{< ref "/docs/direct/local-network.md" >}}) reach each other too.

2. On this computer, install the viewer with [Homebrew](https://brew.sh), or [without it]({{< ref "/docs/getting-started/install.md" >}}):

   ```sh
   brew install romnn/tap/jetkvm-desktop
   ```

3. Find out whether the other computer has a Wayland or an X11 desktop.
   In a terminal there, this says which one:

   ```sh
   echo "$XDG_SESSION_TYPE"
   ```

## Set it up

Do steps 1 to 5 on the other computer.
This is the way with [Homebrew](https://docs.brew.sh/Homebrew-on-Linux), and there is one [without it](#without-homebrew).

**On X11,** OS Services newer than 1.0.0 gets the picture and sends input through the X server.
Skip steps 2 to 4.
With 1.0.0, you still need steps 2 and 4 unless NVIDIA's own driver runs both the X server and the display you want to see.

[Access before sign-in]({{< ref "/docs/direct/sign-in-screen.md" >}}) needs both permissions even on a computer with an X11 desktop.

1. Install the service:

   ```sh
   brew install romnn/tap/os-services
   ```

   If `ipkvm-os-services --version` says that a library is missing, [install the graphics libraries]({{< ref "/docs/getting-started/other-computer.md#linux" >}}) of your system.

2. Let it see the screen.
   **Every program that you run can then read the screen too,** at any time.

   ```sh
   sudo "$(command -v ipkvm-os-services)" --install-linux-capture-access
   sudo usermod -aG ipkvm-capture "$USER"
   ```

3. On a Wayland desktop, let it use the keyboard and the mouse.
   **Every program that you run can then type and click everywhere on this computer:** in every window, in a password prompt and at the sign-in screen, whoever is signed in.

   ```sh
   sudo "$(command -v ipkvm-os-services)" --install-linux-input-access
   ```

   Wayland takes no input from programs, so the service adds a keyboard and a mouse of its own to the computer while a viewer is there.
   An X11 desktop allows input to every program anyway, and needs nothing here.

4. Restart the computer, so that both count, and sign in again.
   Signing out for a moment is not enough, because some of your programs go on running then.

5. Start the service, now and each time you sign in:

   ```sh
   ipkvm-os-services --install-service --serve
   ```

   It shows a code of eight digits, which is valid for two minutes, and the command for another one:

   ```text
   The code is 4821 5093
   ```

6. On this computer, start the viewer:

   ```sh
   jetkvm-desktop
   ```

   After some seconds, the other computer appears under **Found**, with **Pair** beside it.
   Click it, and type the code.

   {{< window "pairing-code" "The viewer asks for the code from office, with a field for eight digits" >}}

   If the other computer is not in the list, enter its name in Tailscale at the bottom of the window.
   Tailscale's app shows the name, and `tailscale status` lists it.

You now see the desktop, and can type and click there.
If not, [Troubleshooting]({{< ref "/docs/help/troubleshooting.md" >}}) goes on from what you see.

**Next time,** the other computer stands under **Saved**, and one click connects without a code.

**If the code was too old,** or for another viewer, this shows a new one on the other computer:

```sh
ipkvm-os-services --pair
```

[Who can connect]({{< ref "/docs/direct/who-can-connect.md" >}}) says how to see and remove viewers.

## Without Homebrew

Download the file that ends in `linux_amd64.AppImage`, or in `linux_arm64.AppImage` for ARM, from the [latest release](https://github.com/romnn/os-services/releases/latest).
In the folder with the file, install the service and have it start each time you sign in.
If the desktop is running, the service starts now and shows a pairing code.

```sh
chmod +x os-services_*.AppImage
./os-services_*.AppImage --install-service --serve
```

**On X11,** go straight to [step 6](#set-it-up) if OS Services is newer than 1.0.0 or NVIDIA's own X server drives the display.

Otherwise, grant [screen capture access](#set-it-up).
You need it on Wayland with any version and on X11 with 1.0.0 for displays driven by Intel or AMD graphics.

```sh
sudo ~/.local/share/ipkvm-os-services/app/AppRun --install-linux-capture-access
sudo usermod -aG ipkvm-capture "$USER"
```

**Only on Wayland,** also grant [keyboard and mouse access](#set-it-up).

```sh
sudo ~/.local/share/ipkvm-os-services/app/AppRun --install-linux-input-access
```

Then restart the computer, and sign in there.
The service runs by itself now, and this shows a new code for step 6:

```sh
~/.local/share/ipkvm-os-services/app/AppRun --pair
```

The program is now `~/.local/share/ipkvm-os-services/app/AppRun`.
Use that where these pages say `ipkvm-os-services`.
You can delete the AppImage.
If it did not start, see [what it needs]({{< ref "/docs/getting-started/other-computer.md#linux" >}}).

## What to know on Linux

**While you are connected directly to the desktop,** OS Services newer than 1.0.0 asks Linux to keep the screen on and the computer awake.
You can still lock it or put it to sleep yourself.
[`keep-awake = false`]({{< ref "/docs/settings/os-services.md#keep-awake" >}}) turns that off.

**When the screen sleeps,** as after a time without input or when you lock it, the viewer stays connected and says that there is no picture.
A key or a mouse move wakes the screen, as at the computer itself.

**Under Wayland, the viewer draws the pointer itself** when OS Services finds it in the cursor theme of your desktop.
A pointer of a program's own, or one that the desktop draws into its picture, stays in the picture and comes as late as that.

**A viewer sees and controls only your own desktop.**
With the usual desktop startup, this is what happens when another user takes the screen with **Switch User**.

- The viewer has no picture and says so.
  The picture comes back with your desktop.
- The service tells the viewer that neither the keyboard nor the mouse works.
  One that also reaches a JetKVM can switch to it.
- If the viewer keeps the direct connection, your clipboard, files, your sound and a shell go on.

Some desktops lock by switching to a separate sign-in screen.
An X11 desktop cannot show that screen.
With [access before sign-in]({{< ref "/docs/direct/sign-in-screen.md" >}}), the service restarts when the desktop changes and waits for other users to sign out.

OS Services uses systemd-logind to tell who has the screen.
Without it, a viewer can see and control whatever the screen shows.
On a computer that several people use at the same time, each at a seat of their own, the service looks only at who has the first seat.
