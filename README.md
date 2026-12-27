<h1 align="center">jetkvm-desktop-rs</h1>

<p align="center">A native desktop client for JetKVM devices.</p>

<p align="center">
    <a href="#install">Install</a> · <a href="#usage">Usage</a> ·
    <a href="#settings-file">Settings file</a> · <a href="#audio">Audio</a> ·
    <a href="#microphone">Microphone</a> ·
    <a href="#os-services">OS Services</a> · <a href="#power-control">Power control</a>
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

<p align="center">
    <br />
    <picture>
        <source
            media="(prefers-color-scheme: light)"
            srcset="https://raw.githubusercontent.com/romnn/jetkvm-desktop-rs/main/docs/screenshots/hero-light.png"
        />
        <img
            width="90%"
            alt="A remote computer's desktop in the viewer, and beside it the side window with the latency, the JetKVM, the network and this computer"
            src="https://raw.githubusercontent.com/romnn/jetkvm-desktop-rs/main/docs/screenshots/hero.png"
        />
    </picture>
    <br />
    A remote computer's screen in the viewer, and the side window with the stream's latency.
    <br /><br />
</p>

`jetkvm-desktop` shows a [JetKVM](https://jetkvm.com)'s screen in a native window, plays the
target's audio, and forwards the keyboard and mouse.
It decodes the video on the GPU and draws each frame as soon as it arrives, which keeps a 4K stream
at up to 60 frames per second.

Good for:

- **Working on a computer behind a JetKVM** from a Linux, macOS or Windows desktop, at the device's
  full resolution.
- **Targets that run [IP-KVM OS Services](https://github.com/jetkvm/os-services)**, whose
  clipboard, files and terminal it reaches from the window.

Not for:

- **Changing the device's settings**, which stays with the JetKVM's web interface, apart from the
  rate of [OS Services](#os-services) video.

## Install

Pick one:

```bash
# With Homebrew, on macOS or Linux
brew install --cask romnn/tap/jetkvm-desktop

# From source, which compiles it and takes a few minutes
cargo install --locked --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
```

Prebuilt archives for Linux, macOS and Windows are attached to every
[release](https://github.com/romnn/jetkvm-desktop-rs/releases).

It needs:

- **Linux** with glibc 2.30 or newer.
  The windows are drawn with Vulkan or, without a driver for it, as on an old computer or in a
  virtual machine, with OpenGL 3.3 or OpenGL ES 3.0.
  A GPU that decodes the video through Vulkan video, an NVIDIA GPU through NVDEC, or an Intel or
  AMD GPU through VAAPI with the system's libva, decodes it in hardware.
  Without one, the CPU decodes it, which for a 4K stream at 60 frames per second takes a fast core
  (see [ADR 11](adr/0011-software-decoding-is-the-last-backend.md)).
- **macOS** 11 or newer, on Apple silicon or an Intel processor, which decodes the video through
  VideoToolbox, in hardware where it can.
  An Intel Mac has the hardware for H.265 from Intel's 6th generation on, as most have since 2016, and
  decodes it on the CPU before that.
  It has not been tried on a real Intel Mac yet, or on a macOS as old as 11: its tests run on a
  virtual Intel Mac with macOS 26.
- **Windows**, which decodes the video through Vulkan video or Direct3D 11 where the GPU can, and
  on the CPU otherwise, like Linux.
- **The device's web interface over plain HTTP**, which it serves by default.
  For a device with a password, the window asks for it and logs in once; the login lasts until
  the device ends it, or a login in a browser replaces it.
  The password travels unencrypted, as it does to the web interface over HTTP.

Building from source on Linux and Windows also builds the static FFmpeg it links, from pinned
sources it downloads, which takes a few minutes more the first time.
On Debian and Ubuntu it needs these packages:

```bash
sudo apt install build-essential curl python3 xz-utils pkg-config libclang-dev
```

On Windows it builds with Rust's GNU toolchain in an [MSYS2](https://www.msys2.org/) MINGW64
shell, which provides the shell tools and the MinGW compiler, in a path without spaces:

```bash
pacman -S make diffutils mingw-w64-x86_64-gcc mingw-w64-x86_64-clang
rustup default stable-x86_64-pc-windows-gnu
```

## Usage

Start it and pick a machine, or name one by its address or its name in your
[settings file](#settings-file), also through `JETKVM_ADDRESS`:

```bash
# Shows the machines there are
jetkvm-desktop

# Connects to this one
jetkvm-desktop 192.168.1.50
```

The window to pick from lists:

- **Connections** from your settings file, and which of them do not answer.
- **JetKVMs** on your local network, up to 254 addresses around this computer's own, and on your
  [Tailscale](https://tailscale.com/) network.
- **Computers** on your Tailscale network that take a [direct connection](#direct-connection) at port
  8080.

The address is a host name or IP address with an optional port, or the URL of the device's web
page as the browser shows it, such as `http://jetkvm.local/`.
On macOS, the client reaches a device on the local network only with the Local Network permission
of the app it runs in, under **System Settings → Privacy & Security → Local Network**.
Inside a tmux server that was started outside that app, macOS holds tmux responsible, which that
list cannot allow, and connecting fails with "No route to host"; run the client outside tmux.
At the address that the device has in a VPN, the client connects without the permission, but the
video then goes through the VPN, which is slower: allow the app, then connect again.

- **Keyboard and mouse** go to the target while the viewer has focus.
  On a Mac, <kbd>Command</kbd> acts as the target's <kbd>Ctrl</kbd>, and <kbd>Control</kbd> as its
  Windows or Super key.
- **The viewer** shows the target's screen, and says briefly over it what changed.
- **The side window** beside it has three tabs:
  - **Metrics** shows the latency and where it comes from over the last 30 seconds, then the
    JetKVM, the network and this computer.
    What is in trouble turns red.
    The latency covers the network and this computer; the JetKVM does not say how long it took to
    capture and encode a picture.
  - **Power** powers the target on and off, as described under [Power control](#power-control).
  - **Settings** shows the video's format, its source and the decoder, and sets the audio, the
    scaling and the rate of the target's video.

  Closing it leaves the viewer open.
  To get it back, choose **View → Statistics** in the menu bar on macOS, or move the pointer to the
  viewer's top edge on Linux and Windows and click <kbd>Statistics</kbd>.
- **The JetKVM's own temperature, 1-minute load and memory** show there when MQTT is on in the
  device's settings and this computer reaches the broker there, or the one named with
  `--mqtt-broker host[:port]`, `JETKVM_MQTT_BROKER` or your own settings file.
  Only a broker named so gets a login, from `JETKVM_MQTT_USERNAME` and `JETKVM_MQTT_PASSWORD`,
  and it travels in cleartext, since only plain MQTT is supported, not TLS.
  The values are those of the device's last live report, up to 15 seconds old.
  The device's MQTT settings are read once per connection, so after changing them, reconnect.
- **`--hud`** is for debugging: it writes the stream's rates, latency and network statistics over
  the video's bottom-right corner, updated about once a second.
- **Scaling**, in the settings or with `--scaling`, picks how the picture is fitted to the window,
  from the cheapest to the sharpest:

  | Algorithm | Shrinking a 4K picture into a small window | GPU time at 1920x1080 |
  |---|---|---|
  | `bilinear` (default) | jagged, shimmering text | 0.04 ms |
  | `area` | smooth, no halo | 0.12 to 0.16 ms |
  | `bicubic` | sharper, faint halo along hard edges | 0.7 to 0.9 ms |
  | `lanczos` | sharpest, stronger halo | 1.8 to 2.3 ms |

  The times are one NVIDIA RTX 5060 Ti's; on a CPU adapter, `bicubic` and `lanczos` take longer
  than a refresh and show the picture a refresh later (see
  [ADR 12](adr/0012-scaling-in-the-one-video-pass.md)).
- **`--no-audio`** leaves the target's audio out, and the [microphone](#microphone).
  Otherwise the window plays it, as described under [Audio](#audio).
- **`--software-decoding`** decodes the video on the CPU, without opening the GPU's video
  decoder.
  It works around a hardware decoder or driver that fails or shows a broken picture; the HUD
  then names the backend `software`, or `videotoolbox (software)` on macOS.
- **`--cipher`** names the SRTP cipher the client prefers for the media: `aes128-cm`, the
  default and the cheapest for the device, `aes128-gcm` or `aes256-gcm`.
  The client offers all three with that one first, and the side that runs the DTLS server
  chooses; with the device's own firmware that is the client, so the preference holds (see
  [ADR 14](adr/0014-str0m-and-dimpl-come-from-forks.md)).
- **Another browser or client** that connects to the device takes over, and the picture stops.
  The viewer's <kbd>Reconnect</kbd> button takes the device back.

### Direct connection

The target can send its screen straight to this computer, without the JetKVM in between, which is
faster.
It needs [this fork of OS Services](https://github.com/romnn/os-services) on the target, started with
`--serve` on its Tailscale address, and that address here:

```bash
jetkvm-desktop 192.168.1.50 --direct office.example.ts.net:8080
```

- **The JetKVM stands in** whenever the direct connection fails or the target's desktop does not run,
  as in the BIOS, and gives way once the direct connection is back.
  It also takes over when the target has not taken your keyboard and mouse directly for two seconds, until
  you press <kbd>Reconnect</kbd> in the settings.
- **Both programs need the same major version**, the first of the three numbers.
  Otherwise the viewer uses the JetKVM, and its settings say which of the two to update.
  After an update of OS Services, press <kbd>Reconnect</kbd> there.
- **Power control** comes from the JetKVM meanwhile.
- **Your keyboard and mouse** need one more step on a Wayland desktop or a Mac.
  Without a JetKVM beside it, the settings name it for as long as it is missing; with one, they only say
  that the direct connection does not take them.
- **Settings → Preferred** switches to the JetKVM by hand, until you change it back.
  The two lines below it say how each connection is doing.
- **A target without a JetKVM** needs only its own address: `jetkvm-desktop office.example.ts.net:8080`.

## Settings file

Settings you want to keep go into `~/.config/jetkvm-desktop/config.toml`, or
`%APPDATA%\jetkvm-desktop\config.toml` on Windows.
Where `XDG_CONFIG_HOME` is set, it replaces `~/.config`, on macOS too.

```toml
# For every JetKVM
scaling = "bicubic"
always-on-top = true

# For one, which `jetkvm-desktop office` starts
[connections.office]
address = "192.168.1.50"
direct = "office.example.ts.net:8080"  # optional, for a direct connection
scaling = "bilinear"
```

| Setting | Default | |
|---|---|---|
| `scaling` | `"bilinear"` | how the picture is fitted to the window |
| `audio` | `true` | `false` starts muted; `--no-audio` asks the device for none at all |
| `always-on-top` | `false` | whether the side window stays above other windows, which Wayland does not offer |
| `side-window` | `true` | whether the side window opens at the start |
| `tv` | `false` | whether [a TV](#tv) can play the stream |
| `software-decoding` | `false` | decodes the video on the CPU |
| `cipher` | `"aes128-cm"` | the preferred SRTP cipher |
| `mqtt-broker` | the device's | `host[:port]` to read the JetKVM's temperature, load and memory from |
| `share-clipboard-passwords` | `false` | whether [the shared clipboard](#os-services) also sends the passwords you copy |

- **The command line wins** over a connection, and a connection over the settings for every JetKVM.
- **A connection counts by its address too**, so `jetkvm-desktop 192.168.1.50` gets the settings of
  `office`.
  The `machine` commands take its name as well.
  A name has only letters, digits, `-` and `_`, and wins over a host of the same name.
- **What you change in the side window is saved**: the audio, the scaling, the TV and always on top,
  for the connection if it is in the file, and otherwise for every JetKVM.
  Everything else in the file stays as you wrote it.
  A file that is read-only is left alone, and the settings say that your changes are not saved.
- **Another file** can be named with `-c <file>`.
  Without it, a `jetkvm-desktop.toml` in the working directory comes before your own file.
  Only one file is read; they are never combined.
- **Passwords do not belong there.**
  The MQTT login comes from `JETKVM_MQTT_USERNAME` and `JETKVM_MQTT_PASSWORD`.
  A `jetkvm-desktop.toml` the app finds in the working directory may be someone else's, so a broker
  named there does not get the login, and `share-clipboard-passwords` does not count there, unless
  you name the file with `-c`.

## Audio

The window plays what the target plays into the JetKVM's USB sound card, once audio is on in the
JetKVM's web interface, under Audio & Camera; the settings say when it is off.
It plays on this computer's default output, at a moderate volume, and **Audio** in the settings
mutes it.
Connected directly, it plays what the target plays on its default output, in stereo and full quality,
on any output of this computer.

The window keeps the audio from looping back through a JetKVM, as it would when the window runs
on the target itself and plays into the JetKVM's sound card.
Two rules keep it silent, with the reason in the settings:

- **It plays only on this computer's own sound hardware, unless that may be a JetKVM's sound
  card**: built-in speakers, a PCI sound card, the graphics card's HDMI and DisplayPort outputs,
  or a USB speaker, headset or DAC.
  Hardware off USB can never be a JetKVM's sound card.
  A USB device plays unless it presents the connected JetKVM's USB identity, the one set in its
  settings, or a JetKVM's default one.
  The output is pinned, so a new default, a plugged-in device or the sound server's fallback
  cannot move it.
  A program or a user that deliberately reroutes the stream inside the sound server, such as with
  `pw-link`, is outside it, as with any player.
  So is a window inside a virtual machine whose host plays the VM's audio into the JetKVM: the
  VM's emulated sound card, on PCI or USB, does not show where the host sends its audio.
- **As a backstop, it stays off for the session while the JetKVM may be attached to this computer
  by USB**, or while that cannot be told, and turns off when one is plugged in.
  It can miss a device the system fails to list.

Bluetooth, AirPlay, virtual and network outputs, Intel Smart Sound devices on Windows, and platform
audio on Linux get no audio.

Limits:

- **The device sends speech-grade audio**, G.722 at 16 kHz, so music sounds dull.
- **On Linux it plays through PulseAudio or PipeWire**, and stays silent without either.
- **Echo** from speakers into a microphone in the same room is not prevented.
- **A JetKVM connected to this computer by video alone**, without USB, cannot be detected.
- **A JetKVM attached to this computer whose live USB identity differs from the one it reported
  when the connection started**, after a change of its identity that failed or came later, can
  escape both rules, and the audio could then loop back through it.

## Microphone

Turn on **Microphone** in the settings, and programs on the target hear you, as in a call.
It is off whenever a connection starts, also after the window reconnects or the JetKVM takes over, and
it never turns itself on.
The viewer says so as it goes on, and the side window's **Metrics** until the microphone is closed again.
Closing the side window turns it off.

- **Connected directly to Linux,** the target gets a microphone named **jetkvm-desktop** while yours is
  on; choose it in the program there.
  A program that goes on recording after you turned it off can get the target's own microphone, so mute
  the call itself if nobody may be heard.
- **Connected directly to a Mac,** there is none, because macOS lets only an installed driver add one.
- **Through a JetKVM,** the target hears you through the JetKVM's USB microphone, once that is on in the
  JetKVM's web interface, under Audio & Camera; the settings say when it is off.
  Nobody has tried this with a real JetKVM yet.

It records this computer's default microphone, and stays with that one until you turn it off.
It records neither a JetKVM's own USB microphone nor one that it cannot tell from it, which would send
your voice around in circles, and on Linux no source that repeats what this computer plays.
On some Windows laptops, that leaves out USB headsets, because Intel's driver does not say which device
they are.
On a Mac, the system asks once whether the app may use the microphone, in the name of the terminal if
you started it there.

## TV

A TV can play what the target shows and plays.
Turn on **Stream to a TV** in the settings of the side window, and choose one of two ways:

- **Without installing anything:** an Apple TV, a Chromecast, or a TV with Google TV or AirPlay built in
  appears in the settings by itself.
  Choose **Play** beside it, and enter the PIN if it shows one.
- **With less delay:** install the free [Moonlight](https://moonlight-stream.org) app on the TV, which is
  there for Apple TV, Google TV, and Fire TV devices that run Android.
  Open it and choose **JetKVM**, which appears by itself on the same network.
  The first time, it shows a PIN: enter it in the settings.

For both:

- **Keep the app open**, as the picture passes through it; the viewer can be minimized.
- **One TV plays at a time**, and the last one to start takes over.
- **Forget** in the settings unpairs all TVs.

Without an app on the TV:

- **The picture is about a quarter of a second late**, or more with Google Cast.
- **The JetKVM has to send H.264**, the only video these TVs are sent.
  If it sends H.265, the app connects to it once more, which interrupts the viewer for a moment and ends
  running transfers.
- **Some TVs may insist on Apple's FairPlay**, which the releases do not have.
  An Apple TV 4K with tvOS 27 did not when [tvpipe](https://github.com/mitsuhiko/tvpipe), the library
  behind this, was tried on it by itself.
  It is available to those who build from source, as LGPL code:

    ```sh
    cargo install --locked --features fairplay \
      --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
    ```

- **An AirPlay password is not supported**; a PIN is.
- **Google Cast has not been tried on a Chromecast or a TV yet**, only with the
  [receiver](https://chromium.googlesource.com/openscreen) that Chromium has for tests.
  That one played 1080p at 60 frames per second and 4K at 30, with the sound.

With Moonlight:

- **The TV gets the picture as the JetKVM sends it.**
  Choose that size and frame rate in Moonlight's settings, or larger ones, H.265 (HEVC) for 4K, and
  stereo sound: an Android TV may refuse a picture larger than what is set there.
- **Only TVs you paired** can play it, and the picture and the sound are encrypted.
- **If the TV calls a correct PIN incorrect**, pair again: Moonlight for Linux refuses about one in
  seventeen, and the next try has a new one.
- **If the TV does not find it**, a firewall may be in the way: it needs the TCP ports 47984, 47989 and
  48010, and the UDP ports 5353 and 47998 to 48000.
  [Sunshine](https://github.com/LizardByte/Sunshine) uses the same ports; the settings name one that is
  taken.
- **Moonlight controls nothing here**: a remote or gamepad does not reach the target.

## OS Services

When the target runs IP-KVM OS Services and has allowed the device, the window also:

- **Shares the clipboard.**
  Text copied on your computer reaches the target while the window has the focus, and text copied
  on the target meanwhile comes back when the window loses it.
  A text of more than about 64 KB stays where it is, and the settings say so.
  So does a password that your password manager marks as one, unless you set
  `share-clipboard-passwords = true` in the [settings file](#settings-file).
  Sway and other desktops that are built on wlroots lose the mark of a program that runs through
  Xwayland, so what it copies is shared.
  When a direct connection comes back and nothing is on the target's clipboard, as after a restart,
  the text goes there again.
  Through a JetKVM, that takes copying something else on your computer first.
  On GNOME this needs Xwayland, as does copying and pasting between the app's text fields and
  other apps.
- **Copies dropped files** onto the target, into its Downloads folder.
  The settings show the progress and the result for each file, including the saved path or the error when
  there is one.
- **Sets the rate of the target's video** under **Target video** in the settings.
  Over a slow path, such as the device's own Tailscale, the lower rate can keep the picture and
  the input from falling behind.
  It is the device's own setting, so it stays until it is changed again, for the web interface too.

It also opens the target's shell in your own terminal:

```bash
jetkvm-desktop machine terminal 192.168.1.50
```

- **Without a JetKVM** it works the same, at the address of a computer that takes a
  [direct connection](#direct-connection), if OS Services was started there with `--terminal`:
  `jetkvm-desktop machine terminal office.example.ts.net:8080`.
- **It takes over from an open window** at the same address, as a JetKVM and OS Services each serve one
  client at a time; the window offers to reconnect afterwards.
- **For a saved connection with both addresses**, the terminal uses the JetKVM, and a window using the
  direct connection stays connected.
  To open the shell directly, pass the target's address.

## Power control

With the JetKVM's ATX or DC power extension, or machines set up for Wake-on-LAN in its settings,
the side window's **Power** tab powers the target on and off, as does the **Machine** menu in the
menu bar on macOS.

- **ATX extension:** <kbd>Power</kbd> presses the power button, which starts the machine, puts it
  to sleep or shuts it down, depending on its state.
  <kbd>Reset</kbd> resets it, and <kbd>Force Off</kbd> holds the button for 5 seconds, which on
  some machines starts one that is off.
- **DC extension:** <kbd>Power On</kbd> and <kbd>Power Off</kbd> switch the supply.
- **Wake-on-LAN:** <kbd>Wake</kbd> for each machine in the device's settings.

Against accidents:

- **No power action has a keyboard shortcut.**
- **Every action asks first**, naming the device and the action, with <kbd>Cancel</kbd> focused,
  so <kbd>Enter</kbd> and <kbd>Escape</kbd> cancel.
- **Nothing is sent twice.**
  The tab says _sent_ once the device accepted the call; when the device did not answer, it
  says the outcome is unknown, so check the machine before trying again.

From a terminal or a script:

```bash
jetkvm-desktop machine power-button 192.168.1.50
jetkvm-desktop machine wake 192.168.1.50 --device nas --yes
```

It asks on a terminal and needs `--yes` without one; `wake` with `--yes` needs `--device`.
A device with a password asks for it on the terminal.
It opens a session of its own, which takes over from a window on the same device, even when the
action is then cancelled.

Limits:

- **The tab shows the power LED or the DC output** as the device reports it, which can be stale,
  so no action depends on it.
- **Wake-on-LAN cannot tell** whether a machine is on.
- **The menu is read as the session connects**, so a change in the device's web interface shows
  after a reconnect.

## License

MIT
