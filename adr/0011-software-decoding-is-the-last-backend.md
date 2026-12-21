# 11. Software decoding is the last backend

**Status:** proposed, partly superseded by [ADR 20](0020-windows-decodes-through-the-same-ffmpeg.md) · **Date:** 2026-12-19

Supersedes the sentence of [ADR 3](0003-hardware-decoding-per-platform.md) that there is no
software decoder, and refines "No frame is lost" in
[ADR 9](0009-latency-first-reliable-on-every-machine.md) for a decoder that cannot keep up.

## Context

A machine without a hardware decoder for the stream showed nothing, and a broken hardware decoder or
driver had no way around it.
A Linux build also had to enable at least one hardware backend.

The device sends 4K60 H.265 Main with one slice per picture, without wavefront parallelism or tiles
(read from its stream's parameter sets and slice headers), so slices cannot be decoded in parallel.
Frame threading parallelizes any stream, but each extra thread holds back one more picture: 16.7 ms
per thread at 60 frames per second.

## Decision

- **Linux:** FFmpeg's own H.264 and H.265 decoders are the last backend, built into every build and
  tried after the enabled hardware backends.
  Its pictures are planar 4:2:0 (`yuv420p`, or the full-range `yuvj420p`) in FFmpeg's buffers,
  which the renderer uploads as they are, three planes with their own fragment entry point.
- **macOS:** VideoToolbox may fall back to its own software decoder.
  The decoder tries hardware-preferred sessions first and software-only sessions second; the HUD
  names the session `videotoolbox` or `videotoolbox (software)`, as the session reports it.
- **Windows** keeps hardware only for now.
- **Progress, not errors, decides when the next backend takes over.**
  One owner, `Fallback` in `decode/fallback.rs`, holds the backends in order, the one in use,
  the decoder open on it, and its failed restarts, for Linux's backends and macOS's two ways of
  asking VideoToolbox alike.
  - *Incompatible:* a backend that cannot take the stream gives way at once.
    Only proof counts: FFmpeg refusing the backend's hardware format, a decoded format the
    renderer does not draw (such as Main10's `yuv420p10le`), or a codec or format the backend
    reports as unsupported (VideoToolbox's `kVTCouldNotFindVideoDecoderErr` and
    `kVTVideoDecoderUnsupportedDataFormatErr`).
  - *Unopened:* a backend that fails to open for another reason, such as memory or a busy
    device, gives way at once too, unless it is the last.
  - *Failed restart:* every other failure, a decode error, a failed hand-out or a picture that
    never came, closes the decoder and keeps the backend, which restarts at the next
    random-access picture under [ADR 10](0010-recovery-and-input-have-one-owner-each.md)'s
    rate-limited keyframe requests.
    A picture never came when more units in a row than the stream's reorder depth gave none:
    FFmpeg holds back as many pictures as the parameter sets allow even with the low-delay flag
    (`hevcdec.c:3578-3580` and `refs.c:302-314`, `h264_slice.c:1383-1394`), which it keeps in
    `has_b_frames`, while VideoToolbox without temporal processing returns each picture at once.
  - *Three failed restarts in a row* move to the next backend.
    A picture handed out from a unit tagged after the one decoding restarted at is progress and
    clears the count, as tags grow from unit to unit; a late picture from before the restart is
    none, and lost and expired units count nothing.
  - *A decoder never spans a gap.*
    A lost or skipped picture, a failed decode, or a change of the active sequence or codec ends
    the open decoder's run, and the next random-access picture opens a fresh decoder on the
    current backend, so no decoder carries reference state across the gap, which an open-GOP
    stream restarting at a CRA picture would otherwise decode its leading pictures against.
    The old decoder stays only to hand out a picture it already completed, until the fresh one
    opens and takes its place; how that hand-out goes counts against no backend.
    A fresh decoder skips the RASL pictures of the CRA picture it starts at, as HEVC's
    `NoRaslOutputFlag` asks, since they may refer to pictures from before the gap; skipping
    them is neither a loss nor a failure.
  - *The last backend is a floor:* failures never end it, only an incompatible stream, whose
    pictures are then skipped without keyframe requests.
  - *A new sequence* (a changed active SPS or codec) starts over at the first backend with nothing
    counted, also once no backend was left.

  Errors cannot decide this, as neither their timing nor their code says whose fault they are, in
  FFmpeg 9.1:
  H.264 passes a failed hardware `start_frame`, such as NVDEC out of surfaces, straight back as a
  decoding error (`h264dec.c:750-753`);
  VAAPI reports decode errors from damaged input as `EIO` from `vaSyncSurface`
  (`hwcontext_vaapi.c:866-870`);
  HEVC turns a damaged slice into success with no picture, on hardware too
  (`hevcdec.c:3884-3888`);
  and a hardware decoder can also return nothing at all, which no error shows.

  Two limits follow.
  A backend that decodes the keyframe and one dependent picture, then fails on the next, keeps
  recovering instead of moving on: some progress is guaranteed, sustained decoding is not.
  Three damaged restarts in a row can move a healthy hardware decoder to the next backend until
  the sequence changes, which the software floor makes cheap.
- **`--software-decoding`** skips the hardware: the graphics device is an ordinary one, and the
  hardware decoders are never opened.
- **Threading:** slice threads only, never frame threads, with `AV_CODEC_FLAG_LOW_DELAY`, which
  also keeps FFmpeg from threading over frames.
  The decoder uses every core but one, which stays with the network and the renderer, and at most
  16, the most FFmpeg recommends.
  Slice threads delay no picture; for the device's stream they do nothing, and for streams with
  slices or wavefronts they cut the decode time without cost.
- **Overload policy:** each decoder pass takes at most as many access units as the session's
  queue holds, 30, and a unit that waited longer than 250 ms since it arrived complete has its
  picture skipped.
  The decoder still takes in its parameter sets, and counts the picture as lost, so decoding
  starts again at a fresh random-access picture, with ADR 10's keyframe requests; a unit of
  parameter sets alone loses nothing, a loss before the unit counts even when the unit cannot
  be read, and a picture already decoded is still handed out.
  On a machine that cannot keep up, the picture lags by at most that wait plus the decoding, and
  the HUD shows fewer frames decoded than received.

## Measurements

On an AMD Ryzen Threadripper 9960X (24 cores, 48 threads) with FFmpeg 8's libavcodec 62.

Per picture in software, decoded back to back with `examples/decode.rs`, which splits an Annex B
file into access units; the cores limited with `taskset`:

| Stream | 1 core | 2 cores | 4 cores | 8 cores | 24 cores |
|---|---|---|---|---|---|
| Device, 4K60 H.265, idle desktop, 6 s | 6.6 ms | 6.2 ms | 6.7 ms | 6.5 ms | 6.5 ms |
| 4K H.265, test pattern, 20 Mbit/s | 8.5 ms | 8.6 ms | 8.6 ms | 8.4 ms | 9.1 ms |
| 4K H.265, same with wavefronts | 8.3 ms | 8.5 ms | 4.3 ms | 2.9 ms | 2.9 ms |
| 4K H.264, one slice | 2.4 ms | 2.7 ms | 2.6 ms | 2.4 ms | 2.8 ms |
| 4K H.264, eight slices | 2.6 ms | 2.6 ms | 3.2 ms | 1.1 ms | 1.0 ms |
| 1080p H.265, 20 Mbit/s | 4.2 ms | 4.0 ms | 4.0 ms | 3.9 ms | 4.3 ms |
| 1080p H.264, 20 Mbit/s | 0.9 ms | 1.0 ms | 0.9 ms | 0.9 ms | 1.0 ms |

Each value is the mean; the device's keyframes take up to about 40 ms in a file and 50 to 80 ms
live, where they are larger.
Four cores give three slice threads beside the decoding thread, which show as the long tails of the
parallel streams there (p99 21 to 29 ms).
With frame threads, which the low-delay flag rules out, the FFmpeg command line decodes the 4K H.265
test pattern in 4.6 s with one thread and 1.8 s with four, at three more frames of delay.

Live, 17 seconds each of the device's 4K60 H.265 stream of an idle desktop, with
`--software-decoding`, from the latency log:

| Cores | Decode, median / p99 | First packet to hand-out, median / p99 | To submit, median / p99 | Received / decoded / shown |
|---|---|---|---|---|
| 2 | 6.1 / 11.4 ms | 11.5 / 44.5 ms | 19.2 / 55.5 ms | 59.0 / 60.0 / 58.0 fps |
| 4 | 6.7 / 13.8 ms | 11.9 / 46.2 ms | 24.5 / 53.1 ms | 60.0 / 60.0 / 60.0 fps |
| 8 | 6.2 / 11.8 ms | 11.6 / 41.6 ms | 20.2 / 55.1 ms | 59.9 / 59.9 / 59.9 fps |
| 48 | 6.4 / 14.6 ms | 12.0 / 65.0 ms | 16.4 / 74.8 ms | 58.0 / 57.6 / 33.8 fps |

No unit expired and the drift stayed flat in these runs; the 48-core run's window was mostly hidden.
Vulkan video takes 7.2 ms (p99 32.8 ms) from first packet to hand-out on the same stream, so
software adds about 5 ms per picture here.
With a 100 ms wait instead of 250 ms, a 1.2 MB keyframe took 81 ms to decode, the units behind it
expired, and the keyframe requested in turn started the same wait again: no picture for seconds.

The hardware path keeps its speed: three alternating 15-second runs each of the previous release
and this change, with Vulkan video on the same stream, pooled:

| Build | First packet to hand-out, median / p99 | To submit, median / p99 |
|---|---|---|
| Before | 2.6 / 4.7 ms | 14.0 / 19.0 ms |
| After | 2.6 / 4.8 ms | 7.2 / 19.5 ms |

The submit median follows where the display's refresh falls, which differs from run to run.
The first keyframe now shows on its own, about 300 ms after its first packet, where before it was
superseded within the same decoder pass by the frames that queued while the decoder opened.

These measure the video alone: how input latency changes while the CPU decodes was not measured,
since no input may be sent to the machine the device is attached to.

### What a machine needs

- **4K H.265 from the device:** one core that decodes a picture in well under 16.7 ms, since more
  cores do not help a stream of one slice.
  This CPU needs 6 to 9 ms, so a core up to about twice as slow keeps up with a quiet screen, and
  busier screens need more.
- **4K H.264:** about a third of that, and slices spread it over cores.
- **1080p:** H.265 takes about 4 ms and H.264 about 1 ms here, so most CPUs of the last decade
  keep up.

## Consequences

- Every build decodes something, and cargo-fc no longer requires a hardware backend.
- A slow machine shows a picture that skips rather than one that lags.
- The device's single-slice H.265 is decoded on one core; frame threads would spread it at a frame
  of delay per thread, which this ADR rejects.
- 10-bit pictures are not drawn; a Main10 stream ends with one error.

## References

- `crates/jetkvm-desktop-video/src/decode/ffmpeg/software.rs`
- `crates/jetkvm-desktop-video/src/decode/ffmpeg/host.rs`
- `crates/jetkvm-desktop-video/src/decode/fallback.rs`
- `crates/jetkvm-desktop-video/examples/decode.rs`
- `MAX_UNIT_WAIT` in `crates/jetkvm-desktop/src/pipeline.rs`
