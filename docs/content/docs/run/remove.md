---
title: Remove
description: "Remove the viewer, or OS Services with one or both of its services, and what they leave behind, on Linux, Windows and a Mac."
weight: 4
---

# Remove

## The viewer

**With Homebrew:**

```sh
brew uninstall jetkvm-desktop
```

**With an archive,** delete the program.

**From source:**

```sh
cargo uninstall jetkvm-desktop
```

### Your settings

Your settings and the TVs that you paired stay.
To delete them too, on Linux and macOS:

```sh
rm -r "${XDG_CONFIG_HOME:-$HOME/.config}/jetkvm-desktop"
rm -r "${XDG_DATA_HOME:-$HOME/.local/share}/jetkvm-desktop"
```

On Windows, both are in the folder `%APPDATA%\jetkvm-desktop`.

## OS Services

OS Services has two services on the other computer, the one for a JetKVM and the one for a direct connection:

- `--uninstall-service` removes the one for a JetKVM.
- `--uninstall-service --serve` removes the one for a direct connection.

To keep one of them, run only the command for the other, and stop there.

### On Linux

1. Remove the services:

   ```sh
   # The one for a direct connection
   ~/.local/share/ipkvm-os-services/app/AppRun --uninstall-service --serve

   # The one for a JetKVM
   ~/.local/share/ipkvm-os-services/app/AppRun --uninstall-service
   ```

   With Homebrew, the program is `ipkvm-os-services`.

2. Delete the program:

   ```sh
   # From an AppImage
   rm -r ~/.local/share/ipkvm-os-services

   # With Homebrew
   brew uninstall os-services
   ```

3. All users of the computer share the access to the screen, to the keyboard and the mouse, and to the JetKVM's USB device.
   If no other user needs these, delete them, and restart the computer:

   ```sh
   sudo rm -f /usr/local/libexec/drmtap-helper /usr/local/libexec/drmtap-helper.version
   sudo rm -f /etc/udev/rules.d/70-ipkvm-os-services.rules
   sudo rm -f /etc/udev/rules.d/71-ipkvm-direct-input.rules
   sudo groupdel ipkvm-capture
   sudo groupdel ipkvm-input
   ```

   A group that was never made gives an error, which means nothing.

4. Optional: Delete the list of allowed JetKVMs and, on a computer without systemd, the log:

   ```sh
   rm -rf ~/.config/ipkvm-os-services ~/.local/state/ipkvm-os-services
   ```

#### If you deleted the program first

The desktop then tries to start the services each time you sign in.
Remove them by hand:

```sh
systemctl --user disable --now ipkvm-os-services-direct.service ipkvm-os-services.service
rm -f ~/.config/systemd/user/ipkvm-os-services{-direct,}.service
rm -f ~/.config/autostart/ipkvm-os-services{-direct,}.desktop
rm -f ~/.local/share/applications/ipkvm-os-services.desktop
systemctl --user daemon-reload
```

On a computer without systemd, run only the last two `rm` commands.

### On Windows

1. Remove **IP-KVM OS Services** in **Settings → Apps**.
   The uninstaller removes both services.
   It keeps the logs and the list of allowed JetKVMs.

2. Optional: Delete the logs and the list of allowed JetKVMs.
   In PowerShell:

   ```powershell
   Remove-Item -Recurse "$env:LOCALAPPDATA\IP-KVM OS Services"
   Remove-Item -Recurse "$env:LOCALAPPDATA\ipkvm-os-services"
   ```

#### Only one service on Windows

Run one of these in PowerShell instead:

```powershell
# The one for a direct connection
& "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" `
  --uninstall-service --serve

# The one for a JetKVM
& "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" `
  --uninstall-service
```

### On a Mac

1. Remove the services.
   This works for the app from JetKVM too:

   ```sh
   service="/Applications/IP-KVM OS Services.app/Contents/MacOS/ipkvm-os-services"

   # The one for a direct connection, which the app from JetKVM does not have
   "$service" --uninstall-service --serve

   # The one for a JetKVM
   "$service" --uninstall-service
   ```

2. Remove the app with `brew uninstall os-services`, or move the one from JetKVM from **Applications** to the Trash.

3. Open **System Settings → Privacy & Security**.
   In each list that has **IP-KVM OS Services**, select it, and click the remove button (**−**):

   - **Screen & System Audio Recording**
   - **Accessibility**, which macOS 27 calls **Device Control and Data Access**, and from 27.3 on **System & App Protection Override**

4. Optional: Delete the logs and the list of allowed JetKVMs:

   ```sh
   rm -rf ~/Library/Logs/IP-KVM\ OS\ Services
   rm -rf ~/Library/Application\ Support/ipkvm-os-services
   ```

#### If you deleted the app first

macOS then tries to start the services each time you sign in.
Remove them by hand:

```sh
launchctl bootout gui/$(id -u)/com.jetkvm.os-services.direct
launchctl bootout gui/$(id -u)/com.jetkvm.os-services
rm -f ~/Library/LaunchAgents/com.jetkvm.os-services.direct.plist
rm -f ~/Library/LaunchAgents/com.jetkvm.os-services.plist
```
