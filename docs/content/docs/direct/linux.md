---
title: Connect directly to a Linux computer
linkTitle: Linux
description: "From nothing to the first picture of a Linux computer in the viewer, over Tailscale, with Homebrew or the AppImage."
weight: 2
---

# Connect directly to a Linux computer

This page sets up OS Services, the service, on a computer with Linux, so that you see and control it from yours.
**The other computer** is the one with Linux that you want to see, and **your computer** is the one that you sit at.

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

2. On your computer, install the viewer with [Homebrew](https://brew.sh), or [without it]({{< ref "/docs/getting-started/install.md" >}}):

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

**With NVIDIA's own driver and X11,** leave out steps 2 to 4.
The service needs no rights and no restart there, only the encoder of the driver, NVENC.
A display at [another graphics card]({{< ref "/docs/getting-started/encoders.md#nvidia-on-linux" >}}) of the computer still needs steps 2 and 4.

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

6. On your computer, start the viewer:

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
In the folder with the file, these commands take the place of steps 1 to 3 and 5 above, which say what they allow.

The first two start the service if the desktop runs, and show a code then.
**With NVIDIA's own driver and X11,** stop after those two, and go on with step 6.

```sh
# Installs it for you, and starts it now and each time you sign in
chmod +x os-services_*.AppImage
./os-services_*.AppImage --install-service --serve

# Lets it see the screen
sudo ~/.local/share/ipkvm-os-services/app/AppRun --install-linux-capture-access
sudo usermod -aG ipkvm-capture "$USER"

# Only for a Wayland desktop: lets it use the keyboard and the mouse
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

**When the screen sleeps,** as after a time without input or when you lock it, the viewer stays connected and says that there is no picture.
A key or a mouse move wakes the screen, as at the computer itself.

**A viewer sees and controls only your own desktop.**
While another user has the screen, as after **Switch User**:

- The viewer has no picture and says so.
  The picture comes back with your desktop.
- The service tells the viewer that neither the keyboard nor the mouse works.
  One that also reaches a JetKVM can switch to it.
- If the viewer keeps the direct connection, your clipboard, files, your sound and a shell go on.

The viewer still sees the sign-in screen, because some desktops lock the screen with that.

This needs systemd-logind: without it, a viewer sees and controls whatever the screen shows.
On a computer that several people use at the same time, each at a seat of their own, the service looks only at who has the first seat.
