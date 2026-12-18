<h1 align="center">jetkvm-desktop-rs</h1>

<p align="center">A native desktop client for JetKVM devices.</p>

<p align="center">
    <a href="#install">Install</a> · <a href="#usage">Usage</a> ·
    <a href="#os-services">OS Services</a>
</p>

<p align="center">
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

`jetkvm-desktop` shows a [JetKVM](https://jetkvm.com)'s screen in a native window and forwards the
keyboard and mouse.
It decodes the video on the GPU and draws each frame as soon as it arrives, which keeps a 4K stream
at up to 60 frames per second.

Good for:

- **Working on a computer behind a JetKVM** from a Linux desktop, at the device's full resolution.
- **Targets that run [IP-KVM OS Services](https://github.com/jetkvm/os-services)**, whose
  clipboard, files and terminal it reaches from the window.

Not for:

- **Changing the device's settings**, which stays with the JetKVM's web interface.

## Install

From source, which compiles it and takes a few minutes:

```bash
cargo install --locked --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
```

It needs:

- **Linux** with an NVIDIA GPU (NVDEC) or one that decodes through VAAPI.
  macOS and Windows build, but do not decode video yet.
- **FFmpeg's decoder library and libclang** to build it, which Ubuntu and Debian install with the
  command below.
- **A device without a password.**
  A device that asks for one is not supported yet.

```bash
sudo apt install libavcodec-dev libavutil-dev pkg-config libclang-dev
```

## Usage

Start it with the device's address, or set `JETKVM_ADDRESS`:

```bash
jetkvm-desktop 192.168.1.50
```

- **Keyboard and mouse** go to the target while the window has focus.
- **The panel** in the top-left corner shows the connection, the frame rate and the latency.
  Click its title to open it.
- **Another browser or client** that connects to the device takes over, and this window stops.
  The panel's <kbd>Reconnect</kbd> button takes the device back.

## OS Services

When the target runs IP-KVM OS Services and has allowed the device, the window also:

- **Shares the clipboard.**
  Text copied on your computer reaches the target when the window gains focus, and text copied on
  the target comes back when the window loses it.
- **Copies dropped files** onto the target, into its Downloads folder.
- **Opens a terminal** on the target, from the panel's <kbd>Open terminal</kbd> button.

## License

MIT
