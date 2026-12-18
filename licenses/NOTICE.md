# Third-party notice

The Linux binaries of `jetkvm-desktop` contain [FFmpeg](https://ffmpeg.org) 9.1, linked statically
and licensed under the GNU Lesser General Public License version 2.1 or later, whose text is in
[`LGPL-2.1.txt`](LGPL-2.1.txt).

- **FFmpeg's source:** each release attaches the `ffmpeg-9.1.tar.xz` it was built from, unmodified.
- **How it was built:** `scripts/build-ffmpeg.sh` in this repository, at the release's tag.
- **Relinking:** the source of `jetkvm-desktop` is at <https://github.com/romnn/jetkvm-desktop-rs>.
  To rebuild it against another static FFmpeg, run this in a checkout of the release's tag:

  ```bash
  FFMPEG_DIR=/path/to/ffmpeg cargo build --release --locked --package jetkvm-desktop \
    --features jetkvm-video/static-ffmpeg
  ```
