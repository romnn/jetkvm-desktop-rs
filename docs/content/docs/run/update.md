---
title: Update
description: "Install a new version of the viewer and of OS Services on Linux, Windows and a Mac, and which versions of the two fit together."
weight: 1
---

# Update

There are two programs: the viewer on this computer, and OS Services on the other one.
For a direct connection, their versions have to fit together.

## Versions

A direct connection needs the same major version of both programs, the first of the three numbers.

While you are connected, [the side window]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}) shows both under **Settings → Versions**.
Without a connection, ask each program:

```sh
# On this computer
jetkvm-desktop --version

# On the other computer
ipkvm-os-services --version
```

Otherwise the viewer says which of the two to update, such as:

```text
OS Services on the computer is version 2.1.0 and this viewer is 1.0.3. Update the viewer.
```

Then press <kbd>Reconnect</kbd>.
With a JetKVM beside the direct connection, the viewer uses that meanwhile, and the settings have the message.

## The viewer

Close the viewer first.

**With Homebrew:**

```sh
brew upgrade jetkvm-desktop
```

**With an archive,** replace the program with the one from the archive of the [latest release](https://github.com/romnn/jetkvm-desktop-rs/releases/latest).

**From source:**

```sh
cargo install --locked --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
```

[The changelog](https://github.com/romnn/jetkvm-desktop-rs/blob/main/CHANGELOG.md) says what is new.

## OS Services

A service that runs keeps the old version until it starts again, which these steps do.
With [both services]({{< ref "/docs/run/start.md" >}}) on one computer, do both.

A JetKVM does not update this fork of OS Services.
It has the packages of [the original](https://github.com/jetkvm/os-services), which cannot [connect directly]({{< ref "/docs/direct" >}}).
So install each new [release](https://github.com/romnn/os-services/releases/latest) yourself.
[Its changelog](https://github.com/romnn/os-services/blob/main/CHANGELOG.md) says what is new.

### For a direct connection

Your viewers stay paired, and your settings stay as they are.
On Linux, if you set up [access before sign-in]({{< ref "/docs/direct/sign-in-screen.md" >}}), append `--before-sign-in` to the installation command below.
Without it the service goes back to starting with the desktop.

**With Homebrew,** on Linux and a Mac:

```sh
brew upgrade os-services
ipkvm-os-services --install-service --serve
```

**With the AppImage** of the new release, on Linux, after you deleted the old one:

```sh
chmod +x os-services_*.AppImage
./os-services_*.AppImage --install-service --serve
```

**On Windows,** run the new setup.
It starts the service again.

On Linux, the log can then say that the installed capture helper is older than the service.
Run the command that it names, and connect again.

### Behind a JetKVM

- **On Linux,** open the AppImage of the new release.
- **On Windows,** run the new setup over the old version.
  It starts the service again, and also the one for a direct connection if you use that.
- **On a Mac,** run `brew upgrade os-services`, and then open the app.

If the new version carries a newer capture helper, only an administrator can install that on Linux.
The service shows the dialog **Update the screen capture helper**: click **Update Helper** and enter an administrator password.

Until then, the JetKVM shows its HDMI capture, and the other services work.
If the dialog is closed, see [Messages behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md#kvm-helper-old" >}}).

### Permissions on a Mac

They stay, because every release is signed with the same certificate.
A build of your own is not: remove it from both lists in the settings, and allow it again.
