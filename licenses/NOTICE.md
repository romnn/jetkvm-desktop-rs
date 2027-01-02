# Third-party notice

The binaries of `jetkvm-desktop` contain [FFmpeg](https://ffmpeg.org) 9.1,
linked statically and licensed under the GNU Lesser General Public License version 2.1 or later, whose text is in
[`LGPL-2.1.txt`](LGPL-2.1.txt).

- **FFmpeg's source:** each release attaches the `ffmpeg-9.1.tar.xz` it was built from, unmodified.
- **How it was built:** `crates/jetkvm-desktop-ffmpeg-sys/build-ffmpeg.sh` in this repository, at
  the release's tag, which the crate's `build.rs` runs.
- **Relinking:** the source of `jetkvm-desktop` is at <https://github.com/romnn/jetkvm-desktop-rs>.
  To rebuild it against another FFmpeg, change the recipe in a checkout of the release's tag,
  such as the source it downloads, and run:

  ```bash
  cargo build --release --locked --package jetkvm-desktop --features calibration
  ```

They also contain [dav1d](https://code.videolan.org/videolan/dav1d) 1.6.0, with which FFmpeg decodes AV1, licensed under
the BSD 2-Clause licence in [`dav1d-LICENSE.txt`](dav1d-LICENSE.txt).

The Linux binaries also contain the stubs through which FFmpeg calls libva, generated from the
templates of [Implib.so](https://github.com/yugr/Implib.so) and licensed under the MIT licence in
[`Implib.so-LICENSE.txt`](Implib.so-LICENSE.txt).

The binaries for every system contain [tvpipe](https://github.com/mitsuhiko/tvpipe), licensed under the
Apache License 2.0 in [`tvpipe-LICENSE.txt`](tvpipe-LICENSE.txt), without its FairPlay part.
