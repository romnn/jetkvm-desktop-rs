---
title: Start, stop and restart
description: "The two services of OS Services and where their program is, how to restart or stop each on Linux, Windows and a Mac, and how to run one by hand or at another port."
weight: 2
---

# Start, stop and restart

This page is about OS Services on the other computer.
It has two services, and a computer can have both.
Neither ends with the other.

- **The one for a direct connection** starts with `--install-service --serve`.
- **The one for a JetKVM** starts with `--install-service`.

Each starts now, and again each time you sign in.
On Linux the direct service can also [start before sign-in]({{< ref "/docs/direct/sign-in-screen.md" >}}).

With `--serve`, only [viewers that you paired]({{< ref "/docs/direct/who-can-connect.md" >}}) can connect.

## Where the program is

These pages write `ipkvm-os-services` for the program.
Only Homebrew adds it to the `PATH`.
Otherwise, use the full path:

| System | Program |
| --- | --- |
| Linux | `~/.local/share/ipkvm-os-services/app/AppRun` |
| Windows, in PowerShell | `& "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe"` |
| Mac | `"/Applications/IP-KVM OS Services.app/Contents/MacOS/ipkvm-os-services"` |

On Linux, `~/.local/share`, `~/.config` and `~/.local/state` are elsewhere if you set `XDG_DATA_HOME`, `XDG_CONFIG_HOME` or `XDG_STATE_HOME`.

## Restart

**On Linux:**

```sh
# For a direct connection
systemctl --user restart ipkvm-os-services-direct

# For a JetKVM
systemctl --user restart ipkvm-os-services
```

**On Windows and a Mac,** and for a JetKVM on Linux without systemd, start it again:

```sh
# For a direct connection
ipkvm-os-services --install-service --serve

# For a JetKVM
ipkvm-os-services --install-service
```

A service that you started in a terminal ends with Ctrl+C there.

## Stop

Normally it starts again when you next sign in.
A Linux service set to start before sign-in starts again at the next boot.
To end that too, [remove the service]({{< ref "/docs/run/remove.md" >}}).

**On Linux:**

```sh
# For a direct connection
systemctl --user stop ipkvm-os-services-direct

# For a JetKVM
systemctl --user stop ipkvm-os-services
```

**On Windows,** in PowerShell:

```powershell
# For a direct connection
& "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" `
  --stop --serve

# For a JetKVM
& "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" `
  --stop
```

**On a Mac:**

```sh
# For a direct connection
launchctl bootout gui/$(id -u)/com.jetkvm.os-services.direct

# For a JetKVM
launchctl bootout gui/$(id -u)/com.jetkvm.os-services
```

## Run a direct connection by hand

This runs it in a terminal until you press Ctrl+C.
On Windows, it opens a window of its own.

```sh
ipkvm-os-services --serve
```

Only one copy can have the port, so do not start it by hand while the service runs already.

## Address and port

The service for a direct connection listens at port 8080 of the computer's Tailscale address.
With [`reachable-from-local-network`]({{< ref "/docs/direct/local-network.md" >}}), it listens at its address in each local network too, by cable and by Wi-Fi.
It waits for these networks, and listens again when one comes back or gives the computer another address.

You can choose the address only when you run it by hand, and it then listens nowhere else, whatever the settings say:

- **At another port,** together with the Tailscale address of the computer.
  This takes an address and no name, and Tailscale's app shows it where there is no command `tailscale`:

  ```sh
  ipkvm-os-services --serve "$(tailscale ip -4):8081"
  ```

  The viewer then needs the port too, as in `jetkvm-desktop office:8081`.

- **On one computer, to try it.**
  The viewer asks for a code there too.
  It also hears itself, so mute it.

  ```sh
  ipkvm-os-services --serve 127.0.0.1:8080
  ```
