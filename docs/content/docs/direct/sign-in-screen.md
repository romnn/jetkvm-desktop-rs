---
title: Sign in after a Linux restart
linkTitle: The sign-in screen
description: "Let a paired viewer reach the Linux sign-in screen, understand what the account can do and take that access back."
weight: 9
---

# Sign in after a Linux restart

Normally OS Services starts when you sign in to the desktop.
On Linux with systemd and GDM, LightDM or SDDM, you can have it start with the computer.
A viewer you have already paired can then show the sign-in screen and let you type your password.

> [!WARNING]
> Choose one account you trust.
> **Every program that account runs can read the screen at any time, even while someone else is signed in.**
> It can also take control of the graphics card before the sign-in screen starts.
> Every viewer the account knows can try passwords and use any restart or shutdown buttons on that screen.
> [A password for viewers]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}) also counts there.

## Before you start

- Set up [a direct connection to Linux]({{< ref "/docs/direct/linux.md" >}}) and [pair the viewer]({{< ref "/docs/direct/who-can-connect.md#pair-a-viewer" >}}) while signed in as that account.
  Use OS Services newer than 1.0.0.
  The setup needs `setfacl` from the `acl` package.
- The disk and the account's home folder must open without someone there.
  A password prompt to unlock the disk comes too early for the viewer.
- The network must be up before sign-in.
  For Wi-Fi, save the connection for all users.
- The computer needs [a display]({{< ref "/docs/direct/no-monitor.md" >}}).
  A sign-in screen running on Xorg with NVIDIA's own driver gives no picture.
- Check the sign-in screen's power settings on mains and battery.
  Turn off automatic suspend there if you need to connect long after a restart.
  A key can wake a dark display, but a sleeping computer is out of reach.

## Turn it on

Run these commands on the Linux computer as the chosen user.
The commands use the Homebrew installation.
With the [AppImage]({{< ref "/docs/direct/linux.md#without-homebrew" >}}), use `~/.local/share/ipkvm-os-services/app/AppRun` in place of both `ipkvm-os-services` and `"$(command -v ipkvm-os-services)"`.

1. The account needs both `ipkvm-capture` and `ipkvm-input`, even if the desktop uses X11.
   If you skipped the [screen and input permissions]({{< ref "/docs/direct/linux.md#set-it-up" >}}), give them now.
   **Every program of this account can then type and click at the sign-in screen too.**

   ```sh
   sudo "$(command -v ipkvm-os-services)" --install-linux-capture-access
   sudo usermod -aG ipkvm-capture "$USER"
   sudo "$(command -v ipkvm-os-services)" --install-linux-input-access
   ```

2. Have an administrator allow this account to open the graphics card before sign-in.

   ```sh
   sudo "$(command -v ipkvm-os-services)" --install-linux-sign-in-access "$USER"
   ```

   Read the warning and the list of other accounts.
   Accounts from a network can be missing from the list.
   Type `yes` to continue.
   This also lets the account's services start at boot and keep running after sign-out.

3. Start the direct service with the computer.

   ```sh
   ipkvm-os-services --install-service --serve --before-sign-in
   ```

4. Restart the computer and connect from the paired viewer.
   Sign in to the chosen account.
   The service restarts when you sign in or out.
   With a direct connection alone, the viewer reconnects by itself.

## What works before sign-in

Over a direct connection, you get the picture and keyboard.
The mouse works only if OS Services can verify that just one display is active.
With several active displays, use the keyboard to sign in.

If you [use both ways]({{< ref "/docs/jetkvm/both.md#when-the-jetkvm-takes-over" >}}), the JetKVM takes over when OS Services shows the sign-in screen but cannot accept mouse input for two seconds.
Sign in through the JetKVM, and the viewer goes back to the direct connection by itself.

Before sign-in, the direct connection offers no pairing, display selection, clipboard, files, sound, microphone or power controls.
There is no terminal even with `allow-terminal = true`.

If another user signs in at the computer, the viewer loses the picture and input until that user signs out.
Switching back to the sign-in screen is not enough.

## Turn it off

To start with the desktop again, run this as the same user, locally or over SSH.
With the AppImage, use the [installed copy](#turn-it-on) as above.

```sh
ipkvm-os-services --install-service --serve
```

**That leaves the account's access in place.**
To revoke access to the graphics card before sign-in, have an administrator run the following command.
It also restores desktop startup and the previous setting for starting the account's services at boot.

```sh
sudo "$(command -v ipkvm-os-services)" --remove-linux-sign-in-access
```

The account keeps access to the screen capture helper through `ipkvm-capture`.
It also stays in `ipkvm-input`, so **its programs can still type and click at the sign-in screen**, even after a restart.

If you no longer need that input access, run this from the chosen account.
Removing it from the group also disables direct keyboard and mouse control on Wayland.

```sh
sudo gpasswd -d "$USER" ipkvm-input
```

**Restart the computer** to apply the changes to running programs.
Until then, programs that already have the graphics card open can keep reading it.
