# Changelog

## Unreleased

- **The panel sets the bitrate and frame rate of OS Services video.** Under _Guest video_, a lower
  rate can keep the picture and the input from falling behind over a slow path, such as the
  device's own Tailscale.
  The device keeps the setting until it is changed again.
- **The window redraws only when something changed.** It redrew at the display's refresh rate
  whether or not a new picture or input had arrived, which kept a core and the GPU busy even
  while the video stood still.
- **A terminal that prints without pause no longer freezes the window.** The window shows the
  output as fast as it draws, and the terminal ends rather than queue more output than it can
  show.
  A paste that does not fit beside the input the shell has yet to take, up to 1 MiB, is refused
  rather than queued.
- **A decoder stuck in a graphics driver no longer keeps the client from reconnecting.**
  Reconnecting no longer waits for the old decoder to end; the new session's video starts once
  the driver lets the old decoder go, and until then the status panel says the video waits for it.
- **Windows decodes on the CPU where the GPU cannot.** Windows decodes through the same FFmpeg as
  Linux, in hardware through Direct3D 11 and otherwise in software, so a GPU without a usable
  decoder no longer shows no video, and H.265 no longer needs the HEVC Video Extensions from the
  Microsoft Store.
  After a lost packet it starts afresh at the next keyframe, as Linux does, and
  `--software-decoding` applies there too.
- **Breaking:** building from source on Windows needs Rust's GNU toolchain in MSYS2; the MSVC
  toolchain is no longer supported.
- **Building from source on Linux needs no FFmpeg from the distribution.** The build compiles the
  release's static FFmpeg itself, the first time, so every Linux build decodes with the release's
  backends, VAAPI included, which loads the system's libva only when it opens.
- **Fast pointer motion replays far less.** The client sends a pointer move at most every 1/60 s,
  the newest position each time, instead of one per mouse event, which the device queued and
  played back late; a key, wheel or button report right after a move sends it at once.
  A device too busy to take 60 a second, as one sending 4K OS Services video over its own
  Tailscale, still falls behind.
- **The address may be the device's URL,** as the browser shows it, such as
  `http://jetkvm.local/`, and a trailing slash no longer fails to resolve.
  A malformed address, or an `https` URL, is refused at start instead of retried.
- **A lost packet costs far less picture.** The client accepts a lost packet's retransmission
  until 1024 newer packets arrived instead of 100, so a loss during a 4K keyframe can still be
  repaired rather than skipped.
  A loss that is not repaired asks for a keyframe once, and again only every 2 s, instead of a
  second time while the first was on its way, which the device answered by dropping every
  picture for over a second.
- **The target's audio plays in the window**, decoded from G.722 or PCMU with a small adaptive
  buffer, with a <kbd>Mute</kbd> button in the panel; `--no-audio` leaves it out.
  It plays on this computer's own sound hardware, USB speakers and headsets included, unless the
  output presents a JetKVM's USB identity, and stays off while a JetKVM is attached to this
  computer, to keep it from looping back through the device.
- **A native window that shows a JetKVM's screen.** H.265 and H.264 are decoded on the GPU through
  Vulkan video on Linux without a round trip through main memory, falling back to NVDEC or VAAPI;
  source builds choose the backends with the `vulkan`, `nvdec` and `vaapi` features.
- **Software decoding when no hardware decoder takes the stream**, on Linux through FFmpeg's own
  decoders and on macOS through VideoToolbox's.
  A backend that cannot take the stream, or keeps failing to get past a keyframe, hands over to
  the next one, and `--software-decoding` skips the hardware altogether, the way around a broken
  hardware decoder.
  A decoder that falls behind skips to a fresh keyframe instead of letting the picture lag.
- **Scaling algorithms to choose from,** in the status panel or with `--scaling`: `bilinear`, the
  default, `area`, `bicubic` and `lanczos`, all on the GPU in the one video pass.
  A 4K picture in a small window no longer has to alias, and the chroma now sits where the stream
  places it.
- **The device encrypts media with its cheapest cipher,** AES-128 in counter mode, which cost it
  about 13% less CPU per megabit than AES-256-GCM and 10% less than AES-128-GCM; `--cipher`
  prefers another.
  Receiving a large keyframe in order no longer rescans its packets on every new one.
- **Video on macOS and Windows.** VideoToolbox decodes it on macOS, and Media Foundation through
  DXVA on Windows, where HEVC needs Microsoft's HEVC Video Extensions.
- **Keyboard, mouse and scroll wheel go to the target.**
- **Command acts as Control on a Mac**, so <kbd>Command</kbd>+<kbd>C</kbd> copies on the target;
  <kbd>Control</kbd> becomes the target's Super key.
- **The clipboard, dropped files and a terminal on targets that run IP-KVM OS Services.**
- **Devices with a password.** The window asks for it, logs in, and asks again when the device
  ends the login.
- **Power the target on and off** through the ATX or DC power extension or Wake-on-LAN, from the
  Machine menu or `jetkvm-desktop machine`, each action confirmed first.
- **Prebuilt binaries for Linux, macOS and Windows, and a Homebrew cask.**
- **A heads-up display with `--hud`:** the frames received, decoded and shown per second, the
  latency from a frame's first packet, the bitrate, ICE round trip, jitter, loss, and the NACKs
  and PLIs sent.
- **The device's temperature, load and memory in the HUD**, from the reports a device with MQTT
  on publishes every 15 seconds.
  Plain MQTT only; a login from `JETKVM_MQTT_USERNAME` and `JETKVM_MQTT_PASSWORD` goes only to a
  broker named with `--mqtt-broker` or `JETKVM_MQTT_BROKER`, in cleartext, and only live
  reports count, not retained ones.
