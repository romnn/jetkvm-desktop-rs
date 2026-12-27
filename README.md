<h1 align="center">jetkvm-desktop</h1>

<p align="center">Show and control another computer, with or without a JetKVM.</p>

<p align="center">
    <a href="#install">Install</a> · <a href="#connect-directly">Connect directly</a> ·
    <a href="#connect-through-a-jetkvm">Connect through a JetKVM</a> ·
    <a href="#documentation">Documentation</a>
</p>

<p align="center">
    <a href="https://github.com/romnn/jetkvm-desktop-rs/actions/workflows/build.yaml"
        ><img
            alt="build status"
            src="https://img.shields.io/github/actions/workflow/status/romnn/jetkvm-desktop-rs/build.yaml?branch=main&label=build"
    /></a>
    <a href="https://github.com/romnn/jetkvm-desktop-rs/actions/workflows/test.yaml"
        ><img
            alt="test status"
            src="https://img.shields.io/github/actions/workflow/status/romnn/jetkvm-desktop-rs/test.yaml?branch=main&label=test"
    /></a>
    <a href="https://deps.rs/repo/github/romnn/jetkvm-desktop-rs"
        ><img
            alt="dependency status"
            src="https://deps.rs/repo/github/romnn/jetkvm-desktop-rs/status.svg"
    /></a>
</p>

`jetkvm-desktop` is a viewer for Linux, macOS and Windows.
It shows another computer's screen in a window, plays its sound, and sends it your keyboard and
mouse.
It can also share the clipboard, send files, and play the picture on a TV.

There are two ways to reach the other computer, and you need only one:

- **Directly, over [Tailscale](https://tailscale.com).**
  The other computer runs a small program,
  [this fork of OS Services](https://github.com/romnn/os-services).
  Choose this for Linux, a Mac or Windows 11.
  After a restart, you have to sign in at that computer first.
- **Through a [JetKVM](https://jetkvm.com)**, a small device that you plug into the other computer.
  Choose this for any other system, and for the BIOS.
  With a power extension or Wake-on-LAN, it also switches the computer on.

The direct way is the fast one: no device in between has to pass the picture on.
The JetKVM is the one that always works, even when the system does not start.
[With both](#use-both), the viewer uses the direct one and changes to the JetKVM by itself when that
fails.

<p align="center">
    <br />
    <picture>
        <source
            media="(prefers-color-scheme: light)"
            srcset="https://raw.githubusercontent.com/romnn/jetkvm-desktop-rs/main/docs/screenshots/hero-light.png"
        />
        <img
            width="90%"
            alt="Another computer's desktop in the viewer, and beside it the side window with the latency, the JetKVM, the network and this computer"
            src="https://raw.githubusercontent.com/romnn/jetkvm-desktop-rs/main/docs/screenshots/hero.png"
        />
    </picture>
    <br />
    Another computer's screen in the viewer, and the side window with the latency.
    <br /><br />
</p>

Not for:

- **Administering Windows without a JetKVM.**
  Windows keeps some things from the direct way: its lock screen, its questions whether an app may
  make changes, and input to programs that run as an administrator.
  [The guide of OS Services](https://github.com/romnn/os-services/blob/main/docs/direct.md#what-to-know-on-windows)
  has the details.
- **Music through a JetKVM**, whose sound has speech quality and
  [does not play on Bluetooth](docs/sound.md#why-a-jetkvm-may-stay-silent).
  The direct way has neither limit.
- **Several viewers at once.**
  Each of the two ways has one, and the last one to connect takes its place.

## Install

Install the viewer on your computer. Pick one:

```bash
# With Homebrew, on Linux and macOS
brew install romnn/tap/jetkvm-desktop

# From source, with a few packages installed, which takes a few minutes
cargo install --locked --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
```

On Windows, or without Homebrew, download the archive for your computer from the
[latest release](https://github.com/romnn/jetkvm-desktop-rs/releases/latest), and extract it.
Its name ends in:

- **Linux:** `linux_amd64.tar.gz`, or `linux_arm64.tar.gz` for ARM.
  It needs glibc 2.30 or newer, and a graphics driver for Vulkan or OpenGL.
- **macOS** 11 or newer: `darwin_arm64.tar.gz` for Apple silicon, or `darwin_amd64.tar.gz` for
  Intel.
  macOS opens it only after [one more command](docs/install.md#macos).
- **Windows** 10 or newer: `windows_amd64.zip`, or `windows_arm64.zip` for ARM.

Start the program in it with `./jetkvm-desktop`, or `.\jetkvm-desktop.exe` on Windows, also where
the steps below say `jetkvm-desktop`.

[Install](docs/install.md) has more: each system, updating, removing, and
[what to install before a build from source](docs/install.md#build-from-source).
Nobody has used the viewer on [some of these systems](#not-tried-yet) yet.

## Connect directly

> [!WARNING]
> Once OS Services runs with `--serve`, every computer in your Tailscale network can see and control
> the other computer, without a password.
> To allow only your own devices, see
> [Who can connect](https://github.com/romnn/os-services/blob/main/docs/direct.md#who-can-connect) first.

1. Install [Tailscale](https://tailscale.com/download) on both computers, and sign in to the same
   network.

2. On the other computer, install OS Services.

   **On Windows,** download the file that ends in `windows_amd64_setup.exe`, or in
   `windows_arm64_setup.exe` for ARM, from its
   [latest release](https://github.com/romnn/os-services/releases/latest), and run it.

   **On Linux or a Mac,** use [Homebrew](https://brew.sh):

   ```bash
   brew install romnn/tap/os-services
   ```

   Without Homebrew on Linux, follow
   [its guide](https://github.com/romnn/os-services/blob/main/docs/direct.md#without-homebrew), then go
   on with step 4.

   **On Linux,** let it see the screen and, on a Wayland desktop, type and click.
   **Every program that you run there can then do that too.**
   Over SSH, or with NVIDIA graphics,
   [some steps differ](https://github.com/romnn/os-services/blob/main/docs/direct.md#on-linux).

   ```bash
   sudo "$(command -v ipkvm-os-services)" --install-linux-capture-access
   sudo usermod -aG ipkvm-capture "$USER"

   # Only for Wayland
   sudo "$(command -v ipkvm-os-services)" --install-linux-input-access
   ```

   Restart the computer.

3. Start it there, now and each time you sign in.

   **On Windows,** in **PowerShell**, but not as an administrator:

   ```powershell
   & "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" --install-service --serve
   ```

   **On Linux or a Mac:**

   ```bash
   ipkvm-os-services --install-service --serve
   ```

   **On a Mac,** macOS then asks for
   [two permissions](https://github.com/romnn/os-services/blob/main/docs/direct.md#on-a-mac).
   Allow both, and run the command again.

4. On your computer, start the viewer:

   ```bash
   jetkvm-desktop
   ```

   Choose the other computer under **Found**.
   If it is not there, give port 8080 and the address that `tailscale ip -4` prints on it, or
   [the log](https://github.com/romnn/os-services/blob/main/docs/direct.md#on-a-mac) on a Mac:

   ```bash
   jetkvm-desktop 100.64.0.7:8080
   ```

If there is no picture, see
[Troubleshooting](https://github.com/romnn/os-services/blob/main/docs/troubleshooting.md).

## Connect through a JetKVM

1. Plug the JetKVM into the other computer, and set it up in a browser, as
   [its guide](https://jetkvm.com/docs/getting-started/quick-start) says, until its web page shows
   the screen.

2. On your computer, start the viewer:

   ```bash
   jetkvm-desktop
   ```

   Choose the JetKVM under **Found**, or give the address that you opened in the browser:

   ```bash
   jetkvm-desktop 192.168.1.50
   ```

3. If the JetKVM has a password, enter it in the window.

- **For the sound,** turn on audio in the JetKVM's web interface, under **Audio & Camera**.
- **From another network,** the viewer reaches a JetKVM that is
  [in your Tailscale network](https://jetkvm.com/docs/networking/tailscale).
- **For the clipboard and files,** turn on
  [OS Services](https://jetkvm.com/docs/using-jetkvm/os-services) in the JetKVM's settings first, then
  install it on the other computer.

If macOS asks whether your terminal may find devices on your local network,
[allow it](docs/connect.md#local-network-on-macos).

## Use both

Give both addresses, as the viewer cannot tell which computer a JetKVM is plugged into:

```bash
jetkvm-desktop 192.168.1.50 --direct 100.64.0.7:8080
```

To keep them, name the connection in `~/.config/jetkvm-desktop/config.toml`, or
`%APPDATA%\jetkvm-desktop\config.toml` on Windows:

```toml
[connections.office]
# The JetKVM
address = "192.168.1.50"

# The computer that it is plugged into
direct = "100.64.0.7:8080"
```

Then choose **office** in the window, or start it with `jetkvm-desktop office`.

- **The JetKVM takes over** when the direct connection fails, and while you are not signed in there
  or Windows is locked.
  [Connect](docs/connect.md#directly-with-a-jetkvm-beside-it) says when it gives way again.
- **Settings → Preferred** in the side window chooses the JetKVM by hand.

## Documentation

- **[Install](docs/install.md):** each system, updating, removing, and building from source
- **[Connect](docs/connect.md):** finding computers, addresses, using both ways, versions and
  passwords
- **[Use the windows](docs/use.md):** the keyboard, the latency, a shared clipboard, sending files,
  and a shell of the other computer in your terminal
- **[Sound and microphone](docs/sound.md):** where the sound plays, and calls on the other computer
- **[TV](docs/tv.md):** the picture and the sound on an Apple TV, a Chromecast or a Google TV
- **[What a JetKVM adds](docs/jetkvm.md):** switching the other computer on and off, and the
  JetKVM's temperature
- **[Settings](docs/settings.md):** the settings file, all options, and how the picture is scaled

## Not tried yet

Nobody has tried these on the real thing yet:

- **A Mac with an Intel processor**, or with macOS 11.
  The tests run on a virtual Intel Mac with macOS 26.
- **A real Windows computer, shown directly.**
  It works in virtual machines with one display, where the CPU encodes the picture.
  Nobody has tried a graphics card that encodes it, or several displays.
- **The viewer on Windows with a graphics card.**
  The tests run on Windows without one.
- **An ARM computer with Linux or Windows.**
  The tests run on x86-64 there.
- **The viewer's sound on macOS and Windows**, and your microphone there.
- **Your microphone through a real JetKVM.**
  Directly to Linux, it was tried in virtual machines only.
- **The viewer's own picture on a TV**, and AirPlay and Google Cast.
  A test clip has played on an Apple TV, in its Moonlight app.
- **OpenGL with a graphics card.**
  It was tried with Mesa's software OpenGL.

## License

MIT
