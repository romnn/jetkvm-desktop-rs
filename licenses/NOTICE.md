# Third-party notice

The Linux and Windows binaries of `jetkvm-desktop` contain [FFmpeg](https://ffmpeg.org) 9.1,
linked statically and licensed under the GNU Lesser General Public License version 2.1 or later, whose text is in
[`LGPL-2.1.txt`](LGPL-2.1.txt).

- **FFmpeg's source:** each release attaches the `ffmpeg-9.1.tar.xz` it was built from, unmodified.
- **How it was built:** `crates/jetkvm-desktop-ffmpeg-sys/build-ffmpeg.sh` in this repository, at
  the release's tag, which the crate's `build.rs` runs.
- **Relinking:** the source of `jetkvm-desktop` is at <https://github.com/romnn/jetkvm-desktop-rs>.
  To rebuild it against another FFmpeg, change the recipe in a checkout of the release's tag,
  such as the source it downloads, and run:

  ```bash
  cargo build --release --locked --package jetkvm-desktop
  ```

The Linux binaries also contain the stubs through which FFmpeg calls libva, generated from the
templates of [Implib.so](https://github.com/yugr/Implib.so) and licensed under the MIT licence in
[`Implib.so-LICENSE.txt`](Implib.so-LICENSE.txt).

The binaries for every system contain [tvpipe](https://github.com/mitsuhiko/tvpipe), licensed under the
Apache License 2.0 in [`tvpipe-LICENSE.txt`](tvpipe-LICENSE.txt), without its FairPlay part.

The binaries for every system contain the [Rust port of WebRTC AEC3](https://crates.io/crates/aec3) with the
MIT licence for the port and the BSD licence and patent grant for the derived WebRTC code in
[`aec3-LICENSE.txt`](aec3-LICENSE.txt).
Its numeric dependencies use the MIT licences in [`aec3-dependencies-LICENSE.txt`](aec3-dependencies-LICENSE.txt).
