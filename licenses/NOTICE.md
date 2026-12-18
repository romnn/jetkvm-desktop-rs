# Third-party notice

The Linux binaries of `jetkvm-desktop` contain [FFmpeg](https://ffmpeg.org) 9.1, linked statically
and licensed under the GNU Lesser General Public License version 2.1 or later, whose text is in
[`LGPL-2.1.txt`](LGPL-2.1.txt).

- **FFmpeg's source:** each release attaches the `ffmpeg-9.1.tar.xz` it was built from, unmodified.
- **How it was built:** `scripts/build-ffmpeg.sh` in this repository, at the release's tag.
- **Relinking:** the source of `jetkvm-desktop` is at <https://github.com/romnn/jetkvm-desktop-rs>,
  so the binary can be rebuilt against another FFmpeg by pointing `FFMPEG_DIR` at it.
