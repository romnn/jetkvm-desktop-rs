# Changelog

## Unreleased

- **A native window that shows a JetKVM's screen.** H.265 and H.264 are decoded on the GPU through
  zero-copy Vulkan Video on Linux, falling back to NVDEC or VAAPI.
- **Video on macOS and Windows.** VideoToolbox decodes it on macOS, and Media Foundation through
  DXVA on Windows, where HEVC needs Microsoft's HEVC Video Extensions.
- **Keyboard, mouse and scroll wheel go to the target.**
- **Command acts as Control on a Mac**, so <kbd>Command</kbd>+<kbd>C</kbd> copies on the target;
  <kbd>Control</kbd> becomes the target's Super key.
- **The clipboard, dropped files and a terminal on targets that run IP-KVM OS Services.**
- **Prebuilt binaries for Linux, macOS and Windows, and a Homebrew cask.**
