---
title: Connect directly to a Windows computer
linkTitle: Windows
description: "From nothing to the first picture of a Windows 11 computer in the viewer, over Tailscale, and what Windows does not allow."
weight: 4
---

# Connect directly to a Windows computer

This page sets up OS Services, the service, on a computer with Windows 11, so that you see and control it from yours.
**The other computer** is the one with Windows that you want to see, and **your computer** is the one that you sit at.

The other computer needs:

- **A display,** or [something that stands in for one]({{< ref "/docs/direct/no-monitor.md" >}}).
- **Someone who has signed in.**
  Nobody can connect before that, so not right after a restart either.
- **To be awake.**
  A computer that sleeps cannot be reached.

[Some things do not work](#what-does-not-work) without a JetKVM, such as the lock screen.

## Before you start

1. Install [Tailscale](https://tailscale.com/download) on both computers, and sign in to the same network.
   Without Tailscale, two computers [in the same home network]({{< ref "/docs/direct/local-network.md" >}}) reach each other too.
2. On your computer, install the viewer with [Homebrew](https://brew.sh), or [without it]({{< ref "/docs/getting-started/install.md" >}}):

   ```sh
   brew install romnn/tap/jetkvm-desktop
   ```

## Set it up

Do steps 1 and 2 on the other computer.

1. Download the file that ends in `windows_amd64_setup.exe`, or in `windows_arm64_setup.exe` for ARM, from the [latest release](https://github.com/romnn/os-services/releases/latest), and run it.
   It needs no administrator.
   It is not signed, so Windows may warn you.

   The first installation also starts the service for a JetKVM, which does nothing without one.
   If you [remove that service]({{< ref "/docs/run/remove.md#only-one-service-on-windows" >}}), updates to versions newer than 1.0.0 leave it out.
   Opening the app registers it again.

2. Open **PowerShell**, but not as an administrator: [the limits below](#what-does-not-work) hold only for a service without those rights.
   Start the service, now and each time you sign in:

   ```powershell
   & "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" `
     --install-service --serve
   ```

   Windows asks for no permission, but its firewall may ask whether the program may communicate, at the first start or a later one.
   Choose **Allow** at the computer: [until then]({{< ref "/docs/help/direct-messages.md#the-firewall-of-windows" >}}), no viewer gets in, not over Tailscale either.
   After that, Windows does not ask again.

   The command shows a code of eight digits, which is valid for two minutes, and the command for another one:

   ```text
   The code is 4821 5093
   ```

   PowerShell may show its next prompt before that.

3. On your computer, start the viewer:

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

```powershell
& "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" --pair
```

[Who can connect]({{< ref "/docs/direct/who-can-connect.md" >}}) says how to see and remove viewers.

## What does not work

Windows allows these only to programs that Microsoft or an administrator trusts.
Someone at the computer can do them, and so can a JetKVM.

### The lock screen and the sign-in screen

The viewer says that the computer is locked, and has no picture until someone unlocks it.
So do not lock it from the viewer.

Windows also locks it on its own, unless this setting is **Never**: **Settings → Accounts → Sign-in options → If you've been away, when should Windows require you to sign in again?**

**Anyone who can touch the computer can then use it as you,** so choose that only where nobody else gets to it.

### The question whether an app may make changes

The screen turns dark while Windows shows this question on its secure desktop, as it does by default.
The viewer says so, and the picture returns once someone has answered.

Where Windows is set to ask on the normal desktop instead, the viewer sees the question, but cannot answer it.

### Programs that run as an administrator

You see the window of such a program, for example Task Manager or an installer, but it takes no typing and no clicks.
While it is in front:

- the other windows take nothing from the viewer either, not even a click
- the pointer stays where it is
- a display that is off does not turn on

A click on its window also does nothing when another program is in front.

With OS Services newer than 1.0.0, the viewer reports **The target takes no keyboard or mouse yet** while the administrator's program is in front.

- **If you [use both ways]({{< ref "/docs/jetkvm/both.md#when-the-jetkvm-takes-over" >}}),** the viewer then switches to the JetKVM after two seconds.
  After you close the program or bring another window to the front, press <kbd>Reconnect</kbd> beside **Direct** in **Settings**.
  With OS Services 1.0.0, [switch both ways by hand]({{< ref "/docs/jetkvm/both.md#choose-by-hand" >}}).
- **Without a JetKVM,** someone at the computer has to change windows or close the program.

### Ctrl+Alt+Delete

Windows takes it only from someone at the computer, or from a JetKVM.

## What still works then

The service tells the viewer that neither the keyboard nor the mouse works while Windows:

- is locked
- asks for permission on its secure desktop
- shows the desktop of another user

A viewer that also reaches a JetKVM can switch to it.
If the viewer keeps the direct connection, clipboard, files and, with [`allow-terminal`]({{< ref "/docs/use/terminal.md" >}}), shells go on.
The sound stops only while another user has the screen.

## What nobody has tried yet

Nobody has tried this on a real Windows computer, with a graphics card that encodes the picture, or with several displays.
It works in virtual machines with one display, where the processor encodes.
