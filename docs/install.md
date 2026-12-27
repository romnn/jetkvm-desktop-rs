# Install, update and build

[The README](../README.md#install) has the ways to install the viewer.
This page says what each system needs, how to update and remove the viewer, and how to build it.

## Linux

- **glibc** 2.30 or newer, which Debian has since version 11 and Ubuntu since 20.04.
- **To draw the windows:** Vulkan.
  Without a Vulkan driver, as on an old computer or in a virtual machine, OpenGL 3.3 or OpenGL ES
  3.0.
  Under Wayland, NVIDIA's OpenGL without its Vulkan driver does not work.
- **For the sound:** PulseAudio or PipeWire.

The viewer decodes the video with the first of these that works:

1. Vulkan video
2. NVDEC, on NVIDIA graphics
3. VAAPI, on Intel and AMD graphics, with the libva of your system
4. The processor.
   At 60 pictures a second, it has 16.7 ms for each.
   One core of an AMD Ryzen Threadripper 9960X
   [took 6.6 to 8.5 ms](../adr/0011-software-decoding-is-the-last-backend.md#measurements) for a 4K
   picture in H.265.

**Settings** in the side window names the decoder in use.
If the picture is broken, or the viewer ends by itself, try it without the graphics card's decoder:

```bash
jetkvm-desktop --software-decoding office
```

The windows still need Vulkan or OpenGL then.
This option works on macOS and Windows too.

## macOS

- **macOS** 11 or newer, on Apple silicon or an Intel processor.
- **Intel Macs** decode H.265 in hardware from Intel's 6th generation on, which most have since
  2016.
  Older ones decode it in software.
- **The program in the archive** is not signed with an Apple account, so macOS refuses to open it
  after you downloaded it in a browser.
  Allow it once, in the folder with the program:

  ```bash
  xattr -d com.apple.quarantine jetkvm-desktop
  ```

  Homebrew does this for you.
- **The first connection** to a JetKVM on your network needs
  [the Local Network permission](connect.md#local-network-on-macos).

## Windows

- **Windows** 10 or newer.
- **The program is not signed,** so Windows may warn you when you start it the first time.
- **There is no installer:** put `jetkvm-desktop.exe` in a folder of your choice, and start it there
  or in a terminal.

The viewer decodes the video with the first of these that works:

1. Vulkan video, except on Intel graphics
2. Direct3D 11
3. The processor

## Update

Close the viewer first.

```bash
# With Homebrew
brew upgrade jetkvm-desktop

# From source
cargo install --locked --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
```

With an archive, replace the program with the one from the new archive.

This prints the version you have:

```bash
jetkvm-desktop --version
```

The viewer and OS Services need [the same major version](connect.md#versions) for a direct
connection.

## Remove

```bash
# With Homebrew
brew uninstall jetkvm-desktop

# From source
cargo uninstall jetkvm-desktop
```

With an archive, delete the program.

Your settings and the TVs that you paired stay.
To delete them too, on Linux and macOS:

```bash
rm -r "${XDG_CONFIG_HOME:-$HOME/.config}/jetkvm-desktop"
rm -r "${XDG_DATA_HOME:-$HOME/.local/share}/jetkvm-desktop"
```

On Windows, both are in the folder `%APPDATA%\jetkvm-desktop`.

## Build from source

Install [Rust](https://rustup.rs) first, then what your system needs:

- **Debian and Ubuntu:**

  ```bash
  sudo apt install build-essential curl python3 xz-utils pkg-config libclang-dev
  ```

- **macOS:**

  ```bash
  xcode-select --install
  ```

- **Windows:** install [MSYS2](https://www.msys2.org/), and open its **MINGW64** shell.
  The viewer builds with Rust's GNU toolchain there, not with the one for Visual Studio, and only in
  a path without spaces.

  ```bash
  pacman -S make diffutils mingw-w64-x86_64-gcc mingw-w64-x86_64-clang

  # The shell does not look where Rust is
  export PATH="$PATH:$(cygpath -u "$USERPROFILE")/.cargo/bin"
  rustup default stable-x86_64-pc-windows-gnu

  # Saves you from installing the assembler NASM
  export AWS_LC_SYS_PREBUILT_NASM=1
  ```

Then build and install the viewer:

```bash
cargo install --locked --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
```

On Linux and Windows, this also compiles the FFmpeg that the viewer links, from pinned sources that
it downloads.
That takes a few minutes more.
