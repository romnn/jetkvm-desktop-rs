---
title: At home, without Tailscale
description: "Connect directly to another computer in the same home network, without Tailscale and without an account: from the one setting that allows it to the second day."
weight: 6
---

# At home, without Tailscale

Two computers in the same home network, by cable or Wi-Fi, reach each other without Tailscale and without an account.
**The other computer** is the one that you want to see, and **your computer** is the one that you sit at.

From outside your home, you need [Tailscale]({{< ref "/docs/direct" >}}).

## Set it up

1. On your computer, [install the viewer]({{< ref "/docs/getting-started/install.md" >}}).

2. On the other computer, install OS Services as its page says, but leave out Tailscale, and come back here before the step that starts the service:

   - [Linux]({{< ref "/docs/direct/linux.md#set-it-up" >}}), up to the restart in step 4; for step 3, you need to know [which desktop it has]({{< ref "/docs/direct/linux.md#before-you-start" >}})
   - [Windows]({{< ref "/docs/direct/windows.md#set-it-up" >}}), step 1
   - [Mac]({{< ref "/docs/direct/mac.md#set-it-up" >}}), step 1

3. Allow the local network there, which is off by default.
   If the computer already has [the settings file of OS Services]({{< ref "/docs/settings/os-services.md" >}}), write `reachable-from-local-network = true` at its top, and go on with step 4.

   Otherwise, this makes the file with that line:

   {{< tabs group="other-computer" >}}
   {{< tab name="linux" label="Linux" >}}

   ```sh
   mkdir -p ~/.config/ipkvm-os-services
   [ -e ~/.config/ipkvm-os-services/config.toml ] ||
     echo "reachable-from-local-network = true" \
       > ~/.config/ipkvm-os-services/config.toml
   ```

   {{< /tab >}}
   {{< tab name="windows" label="Windows" >}}

   In **PowerShell**, but not as an administrator:

   ```powershell
   mkdir -Force "$env:APPDATA\ipkvm-os-services"
   New-Item "$env:APPDATA\ipkvm-os-services\config.toml" `
     -Value "reachable-from-local-network = true"
   ```

   {{< /tab >}}
   {{< tab name="mac" label="Mac" >}}

   ```sh
   mkdir -p ~/.config/ipkvm-os-services
   [ -e ~/.config/ipkvm-os-services/config.toml ] ||
     echo "reachable-from-local-network = true" \
       > ~/.config/ipkvm-os-services/config.toml
   ```

   {{< /tab >}}
   {{< /tabs >}}

4. Let viewers through the firewall there:

   {{< tabs group="other-computer" >}}
   {{< tab name="linux" label="Linux" >}}

   Ubuntu, Fedora Workstation and Fedora KDE let viewers through, unless you changed their firewall.
   Fedora Server and the other desktops of Fedora do not.

   ```sh
   # With ufw, if `sudo ufw status` says that it is active
   sudo ufw allow 8080

   # With firewalld, as on Fedora Server
   sudo firewall-cmd --permanent --add-port=8080/tcp --add-port=8080/udp
   sudo firewall-cmd --reload
   ```

   {{< /tab >}}
   {{< tab name="windows" label="Windows" >}}

   In another **PowerShell** of the same user, this time as an administrator:

   ```powershell
   $program = "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe"
   New-NetFirewallRule -DisplayName "IP-KVM OS Services" -Program $program `
     -Direction Inbound -Action Allow -Protocol TCP -LocalPort 8080 `
     -RemoteAddress LocalSubnet -Profile Private
   New-NetFirewallRule -DisplayName "IP-KVM OS Services" -Program $program `
     -Direction Inbound -Action Allow -Protocol UDP -LocalPort 8080 `
     -RemoteAddress LocalSubnet -Profile Private
   ```

   As they name the program, Windows does not ask about it when the service starts.
   They count only in networks that Windows has as private.
   To make your home network one, open it under **Settings → Network & internet**, as **Ethernet** or in **Wi-Fi**, and choose **Private network**.

   {{< /tab >}}
   {{< tab name="mac" label="Mac" >}}

   That of macOS is off unless you turned it on.
   If it is on, macOS asks in the next step whether the app may accept connections: allow it.

   {{< /tab >}}
   {{< /tabs >}}

5. Start the service there, now and each time you sign in:

   {{< tabs group="other-computer" >}}
   {{< tab name="linux" label="Linux" >}}

   ```sh
   # With Homebrew
   ipkvm-os-services --install-service --serve

   # With the AppImage
   ~/.local/share/ipkvm-os-services/app/AppRun --install-service --serve
   ```

   {{< /tab >}}
   {{< tab name="windows" label="Windows" >}}

   Back in the first **PowerShell**:

   ```powershell
   & "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" `
     --install-service --serve
   ```

   If Windows asks whether the program may communicate, choose **Allow**.
   [Until then]({{< ref "/docs/help/direct-messages.md#the-firewall-of-windows" >}}), no viewer gets in, whatever step 4 allowed.

   {{< /tab >}}
   {{< tab name="mac" label="Mac" >}}

   ```sh
   ipkvm-os-services --install-service --serve
   ```

   Go on with [the permissions]({{< ref "/docs/direct/mac.md#set-it-up" >}}) in step 3 there, and then come back with the code.

   If macOS asks on that Mac whether the app may find devices on your local network, such as when the first viewer connects, allow it.
   From version 15 on, macOS may let no picture out without that.

   {{< /tab >}}
   {{< /tabs >}}

   The command shows a code of eight digits, which is valid for two minutes, and the command for another one:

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

   On a Mac, allow it first if macOS asks whether the app that you started the viewer in may find devices on your local network.

You now see the desktop, and can type and click there.

**If the code was too old,** show another one with the command that stood below it.
[Pair a viewer]({{< ref "/docs/direct/who-can-connect.md#pair-a-viewer" >}}) has it too, for each system.

## The second day

Start `jetkvm-desktop`, and click the other computer under **Saved**.
There is no code any more, also when your router has given the computer another address.

- **The other computer** has to be on and awake.
  The service starts when you sign in unless you [enable access before sign-in on Linux]({{< ref "/docs/direct/sign-in-screen.md" >}}).
- **A further computer or person at home** needs a code of their own, once.
  Give one only to people whom you would let sit at that computer.
- **One viewer is connected at a time.**
  If somebody is connected already, the viewer says who, and asks before it takes over.

## Who else is in your network

Every device in it, such as the phone of a guest, can find out that OS Services runs on the computer, and what the computer is called.
None can see or control it before you have [paired]({{< ref "/docs/direct/who-can-connect.md" >}}) the two.

**The setting goes with a laptop** into every network that it joins.
In a hotel or a café, the devices there can find it too, and still not connect.
On Windows, the rules of step 4 do not let them find it there, as long as you do not make such a network private.
But if Windows asked about the program and you chose **Allow**, that counts in public networks too.

## If the other computer is not in the list

Check that:

- **Both computers are at the same router,** by cable or Wi-Fi.
  A Wi-Fi for guests keeps devices apart, and so does a second router with a network of its own.
  A cable from one computer to the other, without a router, is not enough.
- **You started the service after you wrote the setting,** which counts only from the next start on.
  [The log]({{< ref "/docs/run/logs.md" >}}) there then has a line with the computer's address at home, such as this one:

  ```text
  direct: waiting for a viewer at 192.168.50.20:8080
  ```

- **The firewall of the other computer** lets viewers through, as in step 4.
  [The viewer does not get through]({{< ref "/docs/help/direct-messages.md#the-viewer-does-not-get-through" >}}) has more.
- **On a Mac, the app that you started the viewer in** has [the Local Network permission]({{< ref "/docs/jetkvm/connect.md#local-network-on-macos" >}}), if it needs one.

## Turn it off again

1. Delete the line in [the settings file]({{< ref "/docs/settings/os-services.md" >}}), and [start the service again]({{< ref "/docs/run/start.md#restart" >}}).

2. Take back what you allowed in the firewall:

   {{< tabs group="other-computer" >}}
   {{< tab name="linux" label="Linux" >}}

   ```sh
   # With ufw
   sudo ufw delete allow 8080

   # With firewalld
   sudo firewall-cmd --permanent \
     --remove-port=8080/tcp --remove-port=8080/udp
   sudo firewall-cmd --reload
   ```

   {{< /tab >}}
   {{< tab name="windows" label="Windows" >}}

   In PowerShell as an administrator:

   ```powershell
   Remove-NetFirewallRule -DisplayName "IP-KVM OS Services"
   ```

   {{< /tab >}}
   {{< tab name="mac" label="Mac" >}}

   There is nothing to do.

   {{< /tab >}}
   {{< /tabs >}}
