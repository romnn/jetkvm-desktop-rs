---
title: Install the viewer
weight: 2
description: "Install the viewer with Homebrew, from an archive or from source, and what Linux, macOS and Windows need."
---

# Install the viewer

The viewer goes on this computer, the one that you sit at.
On Linux and macOS, [Homebrew](https://brew.sh) installs it:

```sh
brew install romnn/tap/jetkvm-desktop
```

On Windows, or without Homebrew, download the archive for this computer from the [latest release](https://github.com/romnn/jetkvm-desktop-rs/releases/latest), and extract it:

| This computer | The name ends in |
|---|---|
| Linux | `linux_amd64.tar.gz` |
| Linux on ARM | `linux_arm64.tar.gz` |
| Mac with Apple silicon | `darwin_arm64.tar.gz` |
| Mac with an Intel processor | `darwin_amd64.tar.gz` |
| Windows | `windows_amd64.zip` |
| Windows on ARM | `windows_arm64.zip` |

Start the program in it with `./jetkvm-desktop`, or `.\jetkvm-desktop.exe` on Windows, also where these pages say `jetkvm-desktop`.

Nobody has used the viewer on [some of these systems]({{< ref "/docs/help/not-tried.md" >}}) yet.

## Linux

- **glibc** 2.30 or newer, which Debian has since version 11 and Ubuntu since 20.04.
- **To draw the windows:** Vulkan.
  Where the graphics card cannot draw with it, as on an old computer or in a virtual machine, OpenGL 3.3 or OpenGL ES 3.0.
  NVIDIA's OpenGL cannot draw the window.
  The viewer can still use Vulkan on the processor if Mesa provides it.
- **For the sound:** PulseAudio or PipeWire.

The graphics card also decodes the video where it can.
[Picture quality]({{< ref "/docs/settings/picture.md#decoders" >}}) has the order in which the viewer tries that.

## macOS

- **macOS** 11 or newer, on Apple silicon or an Intel processor.
- **Intel Macs** decode H.265 in hardware from Intel's 6th generation on, which most have since 2016.
  Older ones decode it in software.
- **The program in the archive** is not signed with an Apple account, so macOS refuses to open it after you downloaded it in a browser.
  Allow it once, in the folder with the program:

  ```sh
  xattr -d com.apple.quarantine jetkvm-desktop
  ```

  Homebrew does this for you.
- **For a computer or a JetKVM on your local network,** the viewer needs [the Local Network permission]({{< ref "/docs/jetkvm/connect.md#local-network-on-macos" >}}) from macOS 15 on, unless you start it in Apple's Terminal or over SSH.

## Windows

- **Windows** 10 or newer.
- **The program is not signed,** so Windows may warn you when you start it the first time.
- **There is no installer:** put `jetkvm-desktop.exe` in a folder of your choice, and start it there or in a terminal.

## Build from source

Install [Rust](https://rustup.rs) first, then what your system needs.

**On Debian and Ubuntu:**

```sh
sudo apt install build-essential curl python3 xz-utils pkg-config libclang-dev
```

**On macOS:**

```sh
xcode-select --install
```

**On Windows with an Intel or AMD processor,** install [MSYS2](https://www.msys2.org/), and open its **MINGW64** shell.
The viewer builds with Rust's GNU toolchain there, not with the one for Visual Studio, and only in a path without spaces.

```sh
pacman -S make diffutils mingw-w64-x86_64-gcc mingw-w64-x86_64-clang

# The shell does not look where Rust is
export PATH="$PATH:$(cygpath -u "$USERPROFILE")/.cargo/bin"
rustup default stable-x86_64-pc-windows-gnu
```

**On Windows 11 with an ARM processor,** open the **CLANGARM64** shell of MSYS2 instead.
Nobody has tried this yet, and [the release](#install-the-viewer) has a viewer for ARM too.

```sh
pacman -S make diffutils mingw-w64-clang-aarch64-clang

# The shell does not look where Rust is
export PATH="$PATH:$(cygpath -u "$USERPROFILE")/.cargo/bin"
rustup default stable-aarch64-pc-windows-gnullvm
```

Then build and install the viewer, which takes a few minutes:

```sh
cargo install --locked --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
```

On Linux and Windows, this also compiles the FFmpeg that the viewer links, from pinned sources that it downloads.
That takes a few minutes more.

The releases can also [measure the sound of a TV from a video]({{< ref "/docs/use/tv.md#measure-it-with-a-phone" >}}).
For that, add `--features calibration` to the command, and on macOS run `brew install pkgconf` first.

## Next

- **[Connect directly]({{< ref "/docs/direct" >}})** to Linux, a Mac or Windows 11, over Tailscale or your home network
- **[Connect through a JetKVM]({{< ref "/docs/jetkvm/connect.md" >}})** for any other system, and for the BIOS
