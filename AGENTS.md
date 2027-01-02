# Agent instructions

`jetkvm-desktop` shows and controls another computer, directly over Tailscale or through a JetKVM.
It has these crates, each named with the `jetkvm-desktop` prefix:

- `crates/jetkvm-desktop-client`: the device protocol, from login and WebRTC to HID input and the
  OS Services channels.
- `crates/jetkvm-desktop-pairing`: how the viewer and OS Services know each other, with both roles, as
  OS Services builds this crate too.
- `crates/jetkvm-desktop-clipboard`: what the clipboard of a desktop holds, with the marks of a secret, and
  setting it, as OS Services builds this crate too.
- `crates/jetkvm-desktop-video`: hardware decoding per platform, and drawing frames with wgpu.
- `crates/jetkvm-desktop-cast`: streaming to a TV, through Moonlight, AirPlay or Google Cast.
- `crates/jetkvm-desktop-cast-calibration`: the test that says how late the sound of a TV is, and with the feature
  `calibration`, reading that from a video of the TV.
- `crates/jetkvm-desktop-ffmpeg-sys`: the static FFmpeg that the Linux and Windows decoder links,
  built from a pinned recipe, and its bindings.
- `crates/jetkvm-desktop`: the viewer, its input and the side window, the only crate that knows winit
  and egui.
- `crates/jetkvm-desktop-offscreen`: draws with wgpu into an offscreen target and reads it back,
  or saves it as a picture, for the renderer's GPU tests, its scaling benchmark and the previews of
  the app's windows only.
- `crates/jetkvm-desktop-device`: stands in for a device, for tests of whole sessions and to try the
  app without one.

## Decisions

[ADR 9](adr/0009-latency-first-reliable-on-every-machine.md) states the goals every change is weighed
against: the lowest latency, rock-solid reliability, and as many machines as possible.
Read the records in [`adr/`](adr/) before changing an area they govern: the crate boundaries, the
render loop, decoding, the WebRTC session, the frame pipeline and the release format.
A record says what holds today and why, and nothing about how it came about.
A change of a decision rewrites its record in the same pull request, or removes it, so that no two records say different things.
A design or a rule of behaviour that is agreed on gets its record before the work on it starts.
An issue, a review or an idea that goes against a record is no reason to build something else: ask first.
`depfence.toml` enforces the crate boundaries; `task lint` runs it.

Solve a problem that a widely used, maintained crate solves with that crate, such as resampling,
codecs, parsers or lock-free queues, rather than an implementation of our own
([ADR 15](adr/0015-established-crates-over-our-own.md)).
Write your own only for what is specific to this client, or where every such crate is overkill or
measurably slower, higher latency or less portable, and say why in the code and the pull request.

## Checks

Run these before calling a change done:

- `task format`
- `task lint`, and `task lint:fc` for every configured target
- `task test`
- `task typos`
- `task test:miri`, after changing unsafe code in the video crate

Every Linux and Windows build links the static FFmpeg that `crates/jetkvm-desktop-ffmpeg-sys`
builds from its pinned recipe, `build-ffmpeg.sh`, into `target/ffmpeg` the first time and after the
recipe changes ([ADR 19](adr/0019-every-linux-build-links-one-static-ffmpeg.md),
[ADR 20](adr/0020-windows-decodes-through-the-same-ffmpeg.md)); `task deps:linux` installs the
packages that needs, libclang included.
On Windows, build with Rust's GNU toolchain in an MSYS2 MINGW64 shell, as
[the page about installing](docs/content/docs/getting-started/install.md#build-from-source) describes.
`task build:goreleaser` cross-builds every release target in a container, the static FFmpeg of
[ADR 6](adr/0006-releases-link-everything-they-can-statically.md) included; the `build` workflow runs it
on every pull request.

## Documentation

The site in `docs/` has the guides to this viewer and to
[OS Services](https://github.com/romnn/os-services), one page per topic, and the README leads there.
A change that users notice changes its page too, such as a message in `help/troubleshooting.md` or a
key in `settings/reference.md`.
`task docs` previews the site (Hugo with the recto theme) at
<http://localhost:1314/jetkvm-desktop-rs/>, and `task docs:build` builds it as the `pages` workflow
does and fails on a link to a page that does not exist.

## Testing against a device

- `cargo run --example probe -p jetkvm-desktop-client -- <address>` connects, records a few
  seconds of video, counts the audio packets beside it without playing them, and prints the
  device's video state, and the refresh rate and the load of a computer.
- `cargo run --example guest -p jetkvm-desktop-client -- <address>` exercises OS Services end to
  end.
  It replaces the target's clipboard for a moment, runs a command in a terminal, and saves a test
  file of 8.7 MB in the target's Downloads folder.
- `cargo run --example input -p jetkvm-desktop-client -- <address>` moves the pointer, clicks and
  presses keys as the lines of its standard input say, such as `move 0.5 0.5` and `click`.

They take over a JetKVM from any other client while they run.
A computer that runs OS Services lets only a viewer in that it knows: `VIEWER_KEY` names the file with that
viewer's key pair, and `COMPUTER_KEY` is the public key of the computer.

Without a device, `cargo run -p jetkvm-desktop-device -- <clip.h265>` stands in for one that sends a
video file in a loop, for the app to connect to at `127.0.0.1:8080`.
It prints the input it gets and refuses every call, and its own documentation has the command that
makes a clip.
With `60 127.0.0.1:8081 computer` after the file, it stands in for OS Services on a computer instead, and
prints the code to pair with, also beside the first one, named with `--direct`.
Its own data folder, as with `XDG_DATA_HOME`, keeps such a pairing apart from the user's.
Tests of whole sessions use the same crate as a library, as in
`crates/jetkvm-desktop-client/tests/device.rs`; the answers to calls are the test's.

`SERVICE=<AppImage of OS Services> task e2e` runs a whole session with OS Services in a virtual machine
and says whether it passed, failed or was inconclusive
([ADR 34](adr/0034-whole-sessions-run-in-a-virtual-machine.md)); [`e2e/README.md`](e2e/README.md) says how to
read its evidence and how to write a further check.

`task stand-in -- moonlight` plays a clip on a TV that is a container, and says whether it got there.
`airplay`, `google-cast` (after `task stand-in:cast-receiver` once) and `tailnet` in its place try the other ways
([`e2e/README.md`](e2e/README.md#stand-ins-for-tvs-and-a-tailnet)).

To try only the stream to a TV, run
`cargo run --release --example clip -p jetkvm-desktop-cast -- <clip> <folder> [name of a TV]`, which
keeps its pairings in the folder and asks for a PIN when a TV shows one.
With the name of a TV that takes AirPlay or Google Cast, it plays an H.264 clip there; without one it
lists those it finds.
Moonlight for Linux, macOS or Windows stands in for a TV: `moonlight pair <host>`, then
`moonlight stream <host> "JetKVM clip"`.

With `RUST_LOG=info,jetkvm_desktop=debug`, the app logs once a second the frames drawn per second,
the time from a frame's first packet to the decoder handing it out, and the time to the GPU having
finished it, and after each second in which the other screen changed, the three parts of the latency.
A filter matches targets by prefix, so `jetkvm_desktop` takes in the debug lines of
`jetkvm_desktop_client` and `jetkvm_desktop_video` too.
With `--hud`, it also logs each text the HUD shows.
With `jetkvm_latency=debug` too, it logs an `access unit` line where each access unit's way ends:
`dropped` at the full decoder queue, `expired` when it waited too long for the decoder,
`presented`, or otherwise.
The line has the unit's RTP time, its drift (how much later than its RTP time says its first packet
was read, from the session's first access unit on), its packets, bytes and keyframe flag, and, in
milliseconds after its first packet was read, when its last packet was read, when str0m handed it
over, when the decoder took it, how long decoding took, when the decoder handed its picture out,
after any GPU copy of it had finished, and when the renderer took it and `present` returned.
A session times its access units only while `jetkvm_latency` is on.
The firmware stamps a gap of over a second between the pictures it sends as one frame of RTP time,
so drift jumps by each such gap, as after a keyframe request, without the pictures arriving late.
Every surface reconfigure logs its reason and how long it took, and every keyframe request is logged.

To see the side window without a device, run
`cargo nextest run -p jetkvm-desktop --run-ignored only side::preview`, which draws each of its tabs
and states, light and dark, to `target/side-window`.
`cargo nextest run -p jetkvm-desktop --run-ignored only side::hero` draws the README's picture of
both windows again, to `docs/screenshots`; run it after a change to how the side window looks.
`cargo nextest run -p jetkvm-desktop --run-ignored only draw_the_picker` draws the window that asks
for the machine, to `target/picker`.
`cargo nextest run -p jetkvm-desktop --run-ignored only draw_the_guides` draws the pictures of pairing
in the documentation again, to `docs/screenshots`; run it after a change to how these questions look.
`cargo nextest run -p jetkvm-desktop --run-ignored only draw_the_notices` draws what the viewer says
over the picture, to `target/notices`, without the blur and the fades.

To measure the GPU time of each scaling algorithm, and of the picture blurred, run
`cargo run --release -p jetkvm-desktop-video --example scaling -- clip.h265 [dir]`, which also
writes what each draws at 800x450 to `dir`; `--nv12` draws a hardware decoder's NV12 picture, read
back to host memory, instead of a software one's planar picture, and the example prints the
backend and layout it got.
With `RUST_LOG=jetkvm_desktop_video=debug`, it also logs how long each pipeline that scales the picture took to
create, as the app does.
It shares no Vulkan device with a decoder, so it never draws pictures kept on the GPU.
`WGPU_ADAPTER_NAME=llvmpipe` measures on lavapipe, on the CPU, where `--draws 20` keeps it short.
The renderer's checks that draw on a GPU are ignored by default:
`cargo nextest run -p jetkvm-desktop-video --run-ignored all render::` runs them where an adapter
is.

To measure whether a CPU keeps up in software, decode an Annex B file with
`cargo run --release -p jetkvm-desktop-video --example decode -- clip.h265`, under `taskset` to
limit the cores; `--hardware` decodes through the hardware backends instead.

## Releases and the changelog

The user-facing surfaces are the `jetkvm-desktop` command line, its environment variables such as
`JETKVM_ADDRESS`, the settings file, and the behaviour and defaults that users rely on.
The library crates are internal layers of the binary and make no promise of their own.

A change that breaks one of those surfaces makes the next release a minor one, and everything else,
new features included, a patch.
The viewer releases at its own pace.
Its major version is the protocol of a direct connection and moves only together with that of
[OS Services](https://github.com/romnn/os-services)
([ADR 33](adr/0033-one-major-version-speaks-one-direct-protocol.md)).
The first release is 1.0.0, made with `bumpversion major`.

A change users notice adds one bullet under `## Unreleased` in `CHANGELOG.md`; a breaking one
starts with `**Breaking:**`.
Each bullet ends with a link to its pull request, such as
`([#281](https://github.com/romnn/jetkvm-desktop-rs/pull/281))`: open the pull request first and add the link
with your next push.
A change that rewrites a bullet adds its own link after those that are there.
CI, tooling, tests, refactors and dependency bumps get no entry.
