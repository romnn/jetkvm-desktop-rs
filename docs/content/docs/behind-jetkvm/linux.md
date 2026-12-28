---
title: A Linux computer behind a JetKVM
linkTitle: Linux
description: "Install OS Services from the AppImage on a Linux computer that a JetKVM is plugged into."
weight: 1
---

# A Linux computer behind a JetKVM

This page installs OS Services, the service, on a Linux computer that a JetKVM is plugged into.

1. On the JetKVM's web page, turn on **Settings → OS Services → Enable OS Services**.
   Without that, the service finds no JetKVM.

2. On the computer, download the file that ends in `linux_amd64.AppImage`, or in `linux_arm64.AppImage` for ARM, from the [latest release](https://github.com/romnn/os-services/releases/latest).
   Make it executable, and open it:

   ```sh
   chmod +x os-services_*.AppImage
   ./os-services_*.AppImage
   ```

   The service copies its files to `~/.local/share/ipkvm-os-services` and starts from there.
   The applications menu gets the entry **IP-KVM OS Services**.
   You can then delete the AppImage.

   If it does not start or shows an error, see [what it needs]({{< ref "/docs/getting-started/other-computer.md#linux" >}}).

3. At **Allow USB access?**, click **Allow USB Access** and enter an administrator password.
   The service then:

   - installs the USB access rule and the capture helper
   - adds you to the group `ipkvm-capture`
   - connects to the JetKVM

   **Every program that a member of this group runs can read the screen at any time**, whoever is signed in, and also at the sign-in screen.
   Otherwise, a program on a Wayland desktop has to ask you first.

4. At **Allow this KVM?**, [compare the fingerprints]({{< ref "/docs/behind-jetkvm/allow.md" >}}), and allow the JetKVM if they are the same.

5. Restart the computer.
   Capture needs the new group membership.
   Signing out for a moment is not enough, because some of your programs go on running then.

The JetKVM's settings then say **Connected**.
If not, see [Messages behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md" >}}).

## One part at a time

To install the parts of step 3 one at a time, for example for other users, run these commands:

```sh
sudo ~/.local/share/ipkvm-os-services/app/AppRun --install-linux-usb-access
sudo ~/.local/share/ipkvm-os-services/app/AppRun --install-linux-capture-access
sudo usermod -aG ipkvm-capture "$USER"
```

## Without dialogs

The dialogs need the program `zenity`.
Without it, run this command in place of step 3:

```sh
sudo ~/.local/share/ipkvm-os-services/app/AppRun --install-linux-access
```

Then [allow the JetKVM from a terminal]({{< ref "/docs/behind-jetkvm/allow.md#from-a-terminal" >}}).

## Window managers

The service starts at sign-in through the systemd user unit and the autostart entry of the desktop.
Some window managers without a desktop environment, such as sway or i3, run no autostart entries.

If the service does not start when you sign in, start it from the configuration of the window manager.
For sway and i3, add this line to the configuration file:

```text
exec ~/.local/share/ipkvm-os-services/app/AppRun --install-service
```

## Without systemd

The install needs no extra step.
The autostart entry starts the program, and the program keeps the service running: it starts the service again after a failure and after an update.

The log is the file `~/.local/state/ipkvm-os-services/service.log`.
