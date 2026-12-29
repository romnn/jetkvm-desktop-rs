---
title: Messages of a direct connection
description: "How far a viewer came, why it does not get through, and what each message in the log of OS Services means, with its fix."
weight: 3
---

# Messages of a direct connection

This page is for when a [direct connection]({{< ref "/docs/direct" >}}) has no picture, keyboard or mouse, and the reason is on the other computer.
Start with [what the viewer shows]({{< ref "/docs/help/troubleshooting.md" >}}), if you have not looked yet.

The messages are those of OS Services, which this page also calls the service.

## How far the viewer came

[The log]({{< ref "/docs/run/logs.md" >}}) of the other computer says it, here for a viewer that has a picture:

```text
direct: waiting for a viewer at 100.64.0.7:8080
direct: 100.64.0.9 connected
direct: capturing card0-DP-1 at 2560x1440 with h264_vaapi
```

- **`waiting for a viewer`** means that the service runs, and at which address and port.
  With [the local network]({{< ref "/docs/direct/local-network.md" >}}) allowed, there is one such line for each address, and none for Tailscale while that does not run.
  Without this line, the log says what the service waits for.
- **`connected`** means that the viewer reached the service.
  Without this line, [it does not get through](#the-viewer-does-not-get-through).
- **`capturing`** with a display and its size means that the service opened that display and the encoder.
  Without this line, the log has [the reason](#what-the-log-says).
  The line `capturing the sound of` is only about the sound.

If there is no log, the service does not run, or you started it in a terminal, which then has these lines.
The service for a JetKVM takes no direct connections.

## The viewer does not get through

- **The name:** use that of the other computer in Tailscale, such as `office`.
  Its name or address in the local network works only if it [allows that network]({{< ref "/docs/direct/local-network.md" >}}).
  If the first line names another port than 8080, it belongs to the name, as in `office:8081`.
  [Where names do not work]({{< ref "/docs/use/choose.md#names" >}}), use the address in that line.
- **The access controls of Tailscale** have to allow the port 8080, for TCP and for UDP.
  A computer that shows up under **Found** in the viewer proves only TCP.
  [Who can connect]({{< ref "/docs/direct/who-can-connect.md#allow-fewer-computers-in-tailscale" >}}) has a rule that does.
- **The firewall of the other computer** has to let the port through, also for both, on Tailscale's interface and, for the local network, on that one.
  [At home, without Tailscale]({{< ref "/docs/direct/local-network.md#set-it-up" >}}) has the commands.
  The one of macOS asks whether the app may accept connections, if you turned it on.

### The firewall of Windows

Tailscale lets viewers through the firewall.
For the local network, [two rules]({{< ref "/docs/direct/local-network.md#set-it-up" >}}) do, and only in networks that Windows has as private.

But Windows may ask whether the program may communicate.
While that question is open, two rules block the program, for TCP and for UDP, and win over all that allow it.

- **Allow** lets viewers in at once, in private and in public networks.
- **After Cancel,** the two rules stay, [as Microsoft says](https://learn.microsoft.com/en-us/windows/security/operating-system-security/network-security/windows-firewall/rules#applications-rules), and also after any answer of a user who is no administrator.

This shows them, in PowerShell as an administrator:

```powershell
Get-NetFirewallRule -DisplayName ipkvm-os-services.exe |
  Format-Table Action, Profile
```

If they say `Block`, delete them.
Viewers then get in again, and if Windows asks once more, choose **Allow**:

```powershell
Remove-NetFirewallRule -DisplayName ipkvm-os-services.exe
```

## What the log says

Look for the message of your log, and open it to see the fix.

### On every system

<details>
<summary>{{< def "waiting-for-tailscale" >}}direct: waiting for Tailscale{{< /def >}}</summary>

**Cause:** Tailscale does not run or is not signed in, or it runs without a network interface, as in a container.

**Fix:** Run `tailscale status`, and sign in.
The service goes on by itself.

</details>

<details>
<summary>{{< def "waiting-for-the-local-network" >}}direct: waiting for the local network{{< /def >}}</summary>

**Cause:** The settings allow the local network, but the computer has no address in one that viewers can use.
The service needs a private IPv4 address, such as `192.168.50.20`, in a network with a router.
Those of containers, of virtual machines and of most VPNs do not count.

**Fix:** Connect the computer to your network, by cable or Wi-Fi.
The service goes on by itself.
Over Tailscale, viewers connect meanwhile.

</details>

<details>
<summary>{{< def "not-of-that-network" >}}direct: refused a connection: … is not another computer of that network{{< /def >}}</summary>

**Cause:** The address is that of a computer in another network, such as one behind a second router, or of a container, or it is that of this computer itself.

**Fix:** Connect both computers to the same network, or use Tailscale on both.

</details>

<details>
<summary>{{< def "address-in-use" >}}direct: cannot listen at …: Address already in use{{< /def >}}</summary>

**Cause:** Another program has the port, such as a second copy of the service that you started by hand.

**Fix:** Stop the other one.
The service then goes on by itself.
To use [another port]({{< ref "/docs/run/start.md#address-and-port" >}}), start the service by hand.

</details>

<details>
<summary>{{< def "not-in-time" >}}… disconnected: it did not connect in time{{< /def >}}</summary>

**Cause:** The connection was not ready within 10 seconds.
Mostly, UDP does not get through, which carries the picture.

**Fix:** Allow it beside TCP, as [above](#the-viewer-does-not-get-through).

</details>

<details>
<summary>{{< def "display-sleeps" >}}direct: no display is connected, or it sleeps; a key or a mouse move may wake it{{< /def >}}</summary>

**Cause:** The display is off, or there is none.

**Fix:** Press a key in the viewer.
A computer [without a monitor]({{< ref "/docs/direct/no-monitor.md" >}}) needs something that stands in for one.

</details>

<details>
<summary>{{< def "display-refused" >}}direct: the chosen display cannot be shown: …{{< /def >}}</summary>

**Cause:** The other computer has no picture of the display that you chose in the side window, for the reason in the same line, such as an encoder that does not take its size.
The viewer shows another display and stays connected.

**Fix:** Do what the reason says, then choose the display again.

</details>

### On Linux

<details>
<summary>{{< def "uinput" >}}direct: the viewer cannot control the desktop: cannot use /dev/uinput: Permission denied{{< /def >}}</summary>

**Cause:** A Wayland desktop, whose keyboard and mouse the service may not use yet.

**Fix:** Do steps 3 and 4 of [the guide]({{< ref "/docs/direct/linux.md#set-it-up" >}}).
If you did, restart the computer: signing out for a moment is not enough.

</details>

<details>
<summary>{{< def "helper-missing" >}}… drmtap-helper is not installed, or this account may not run it{{< /def >}}</summary>

**Cause:** The service may not see the screen yet.

**Fix:** Do steps 2 and 4 of [the guide]({{< ref "/docs/direct/linux.md#set-it-up" >}}).
If you did, restart the computer: signing out for a moment is not enough.
Do not use the commands in the line that starts with `[KMS] drmtap grab failed`.

</details>

<details>
<summary>{{< def "helper-old" >}}… the installed capture helper is older than this service; to update it, run: …{{< /def >}}</summary>

**Cause:** You updated the service, and only an administrator can update this part of it.

**Fix:** Run the command that the line names, and connect again.

</details>

<details>
<summary>{{< def "no-drm-device" >}}… no DRM device to capture from{{< /def >}}</summary>

**Cause:** Linux has no driver for the display, as in a virtual machine without a display.

**Fix:** Give [the virtual machine]({{< ref "/docs/direct/no-monitor.md#with-linux" >}}) a display that the service can read.

</details>

<details>
<summary>{{< def "nvenc" >}}… the GPU's hardware encoder would not open{{< /def >}}</summary>

**Cause:** The service could not open a hardware encoder.
On X11 with NVIDIA's own driver, NVENC can be missing or busy.
OS Services newer than 1.0.0 can [use the processor instead]({{< ref "/docs/getting-started/encoders.md#nvidia-on-linux" >}}).

**Fix:** Restart the computer if the driver was updated.
If that does not help, install the encoder library of the driver: `libnvidia-encode1` on Debian, and on Ubuntu `libnvidia-encode-` with the version of your driver, such as `libnvidia-encode-580`.

</details>

<details>
<summary>{{< def "vaapi" >}}Failed to initialise VAAPI connection{{< /def >}}</summary>

**Cause:** The graphics card has no driver for its encoder.
In most virtual machines, this is how it must be.

**Fix:** Look for a line after it that starts with `direct: capturing` and ends with `openh264`.
The processor then encodes the video, and nothing is wrong.
To use the encoder of the card, install [its driver]({{< ref "/docs/getting-started/encoders.md#intel-and-amd-on-linux" >}}).

</details>

Other messages about the video are those [of the service for a JetKVM]({{< ref "/docs/help/jetkvm-messages.md#hdmi-capture-on-linux" >}}), without the words `video not available`.

### On Windows

<details>
<summary>{{< def "no-input" >}}direct: Windows takes no input now, as while it asks for permission or a program that runs as an administrator is in front{{< /def >}}</summary>

**Cause:** Windows takes no input from the service there.
You still see such a program.
The question for permission is hidden where Windows asks it on its secure desktop, as it does by default.

**Fix:** Someone at the computer has to answer, or bring another window to the front.
A JetKVM can do both.

</details>

### On a Mac

<details>
<summary>{{< def "mac-permission" >}}direct: macOS does not let this program … yet{{< /def >}}</summary>

**Cause:** A permission is missing.

**Fix:** Do steps 3 and 4 of [the guide]({{< ref "/docs/direct/mac.md#set-it-up" >}}).
If the app is already in the list, remove it and add it again.

</details>

## Report a problem

If nothing here helps, [open an issue](https://github.com/romnn/os-services/issues) with [the log]({{< ref "/docs/run/logs.md" >}}).
On Linux, add [the diagnostics]({{< ref "/docs/run/logs.md#collect-diagnostics-on-linux" >}}).
