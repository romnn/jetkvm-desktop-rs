# 30. Windows decodes with Vulkan video first, on the device `wgpu` already renders with

**Status:** proposed · **Date:** 2026-12-26

Extends [ADR 8](0008-vulkan-video-on-linux.md), with its later changes in
[ADR 22](0022-wgpu-waits-for-its-own-queue-alone.md), to Windows, and puts Vulkan video before the
`d3d11va` backend of [ADR 20](0020-windows-decodes-through-the-same-ffmpeg.md).

**It has never run on a Windows GPU.**
No Windows machine was at hand, so this record argues from the sources and from what the same code
does on Linux.

## Context

`d3d11va` reads each picture back to host memory, and the renderer uploads it again.
On Linux, Vulkan video keeps the picture on the GPU, which took a 4K picture from 5.16 ms to 1.83 ms
from decode to draw (ADR 8).

Vulkan video needs the renderer on Vulkan, as the decoder shares its device.
On Windows, `wgpu` already takes Vulkan for a GPU that offers it beside Direct3D 12:

- The app asks for no backend, and `wgpu` 30 is built with Vulkan, Direct3D 12 and OpenGL there.
- `wgpu` lists the adapters of Vulkan first, then those of Direct3D 12, then those of OpenGL
  (`Instance::new` in `wgpu-core`'s `instance.rs`).
- `request_adapter` drops those that cannot present to the window and sorts the rest by kind,
  discrete before integrated, with a stable sort, so between a GPU's Vulkan and Direct3D 12 adapters
  it takes Vulkan's.

Direct3D 12 is what it takes only where Vulkan offers no adapter of the best kind for the window.

## Decision

- **Windows' order is `vulkan`, `d3d11va`, `software`,** walked by the same `Fallback` as Linux's.
- **`wgpu` keeps choosing its backend.**
  The decoder looks at the adapter `wgpu` chose: a Vulkan one that has Vulkan 1.3, Vulkan video and
  the queues of ADR 8 gives the shared device.
  Any other, a Direct3D 12 one among them, gives the ordinary device and `d3d11va`, as before.
  Nothing about the choice of adapter, the surface or presenting changes, so a machine without
  Vulkan video keeps exactly what it had.
- **Intel's GPUs keep `d3d11va`.**
  FFmpeg's Vulkan decoder gives corrupted 8-bit H.264 and H.265 with Intel's Windows driver, without
  an error, on an Arc A380, and Intel saw it on an A770 and a B580 too
  ([the report](https://github.com/IGCIT/Intel-GPU-Community-Issue-Tracker-IGCIT/issues/1488), open
  in December 2026).
  Some of Intel's integrated GPUs decode right, but the app cannot tell a wrong picture.
- **One implementation:** the `vulkan` module moves from `decode/ffmpeg/linux/` to `decode/ffmpeg/`.
  The modules of the two systems now list only the backends that read pictures back.
  The `vulkan` feature selects it on both systems; `d3d11va` has none, and is always built.
- **The pinned FFmpeg has its Vulkan decoders on Windows too,** built against the same Khronos
  headers as on Linux.

The shared device of ADR 8 has the same rules on both systems:

- **Extensions:** `VK_KHR_video_queue`, `VK_KHR_video_decode_queue`, that of H.264 or H.265, and,
  where there is one, `VK_KHR_video_maintenance1`, with the core features `synchronization2` and
  timeline semaphores.
- **Queues:** one of each family for decoding, compute and transfer, all outside family 0.
- **No external memory:** FFmpeg hears only of the video extensions, not of all that `wgpu` enabled.
  Told of `VK_KHR_external_memory_win32` or `VK_KHR_external_memory_fd`, it would allocate its frames
  to be exported, which nothing here does and a driver may refuse for them.
- **The loader:** `wgpu` loads `vulkan-1.dll` when it runs, and FFmpeg gets
  `vkGetInstanceProcAddr` from it, so FFmpeg loads nothing and the binary does not import Vulkan.
  Without the library, `wgpu` has no Vulkan adapter, and the app starts as before.

### Falling back

- **As the window opens:** an adapter without Vulkan video for any codec, or one whose device does not
  open with it, gives the ordinary device.
- **As a decoder opens:** without a queue family for the stream's codec, `d3d11va` decodes, and draws
  through the shared device.
- **As it decodes:** frames that FFmpeg cannot set up, or a format that the renderer does not draw, move
  on to `d3d11va` at once, and decoding or copying that fails does so after three restarts in a row
  without progress (ADR 11).
  Either way the next decoder starts at the next picture it can start at.

Three failures no fallback can catch, on Linux either:

- **A driver that loses the device** takes the renderer with it, and the app ends with an error in the
  log.
- **A driver that crashes or hangs inside a call:** a crash ends the app.
  A hang of a decoder's own call stops the picture, and the window goes on (ADR 22), but one that opens
  the device or stalls the renderer's queue stops the window too.
- **A driver that reports success with a wrong picture:** the app shows it, as it would with Intel's.

`--software-decoding` opens the ordinary device and no hardware decoder, and is the way around what
Vulkan video causes.

## Consequences

- Whether it is faster on Windows, and by how much, is not known.
  ADR 8's numbers are from Linux.
- The log tells what a machine does: `surface ready` names the graphics API `wgpu` chose, `shared
  vulkan video device ready` says that a decoder can share its device, and `decoder open` names the
  decoder that opened, as the HUD does.
- Vulkan video decodes on the GPU that draws the window.
  `d3d11va` opens the system's first adapter, which can be another one in a laptop with two GPUs.
- Another driver that decodes wrongly would show a broken picture where `d3d11va` showed a right one,
  until its user passes `--software-decoding`.

## References

- `crates/jetkvm-desktop-video/src/decode/ffmpeg/`,
  `crates/jetkvm-desktop-ffmpeg-sys/build-ffmpeg.sh`.
- `wgpu-core` 30.0.2, `src/instance.rs`; `wgpu-hal` 30.0.2, `src/vulkan/`.
- FFmpeg 9.1, `libavutil/hwcontext_vulkan.c`.
