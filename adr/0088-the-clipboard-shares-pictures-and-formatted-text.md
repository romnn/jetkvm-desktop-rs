# 88. The clipboard shares pictures, formatted text and longer text

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 49](0049-one-clipboard-in-which-the-last-copy-counts.md),
[ADR 70](0070-the-computer-chooses-what-a-viewer-can-copy.md) and
[ADR 83](0083-the-focused-wayland-window-shares-the-clipboard.md).

## Context

ADR 49 shares only plain text of at most 64 KiB over RPC so the same messages fit a JetKVM USB link.
Over a direct connection, users also copy screenshots, formatted text from browsers and documents, and texts longer than 64 KiB.
Sharing them must not delay video, mouse or keyboard input, must keep marked secrets local in every format, and must refuse a picture that claims to be huge before allocating memory for it.

## Decision

- **Three formats, plain text always kept.**
  Unmarked copies are plain text (optionally accompanied by UTF-8 HTML) or a lossless PNG picture.
  Reading prefers non-empty plain text over a picture, so a spreadsheet's bitmap preview does not replace its cells.
  If HTML would push a formatted copy over the byte limit, HTML is dropped and plain text is kept.
  A picture offered beside a file list is ignored so file-manager icons are not treated as copied pictures.
  Writing formatted text sets HTML and plain text together so plain-text programs still paste plain text.
- **Two limits.**
  One copy is at most 16 MiB on the wire (plain text plus optional HTML, or a PNG picture) and at most 16 million pixels (64 MiB of RGBA, enough for 5K or two 4K screens).
  PNG headers, Windows DIB headers and macOS TIFF headers are checked against the pixel limit before pixel memory is allocated.
- **Inspect without reading.**
  `jetkvm-desktop-clipboard` can tell whether the clipboard holds nothing, a secret, text (with or without HTML), a picture, or something else from the offered formats alone, without reading any payload bytes.
- **Secrets stay local in every format.**
  Secret marks are checked before anything is read, in every format, and a marked copy never leaves the crate as anything but a secret.
  When `share-clipboard-passwords` is enabled, only short plain text of at most 64 KiB can be read on an explicit paste shortcut, never HTML, pictures or longer text.
- **`arboard` stays ([ADR 15](0015-established-crates-over-our-own.md)).**
  `arboard` 3.7 reads and writes HTML with plain text and pictures across platforms.
  Code of our own covers only what `arboard` cannot do: inspecting offered formats without reading, checking secret marks atomically with the read, bounded X11 and Wayland reads, PNG header validation and encoding on worker threads, and the focused Wayland window clipboard on GNOME.
  Pictures become PNG on a worker thread, never on the window or network threads.
- **One paced channel for large and rich copies.**
  Short unmarked plain text continues over `guestClipboardGet` and `guestClipboardSet`, keeping compatibility with JetKVM and older peers ([ADR 33](0033-one-major-version-speaks-one-direct-protocol.md)).
  Pictures, formatted text and longer text travel over one ordered channel paced like file copies (ADR 70: one credit window, a final confirmation, closing cancels), without a second kind of pacing or separate revision counters where comparing content before and after suffices.

## What was thought of and left out

- **Replacing `arboard` with four platform clipboard implementations.**
  `arboard` 3.7 already reads and writes HTML with plain text and pictures; keeping it avoids reimplementing platform codecs and X11 clipboard handoff.
- **OS delayed rendering.**
  Delayed rendering blocks the window loop on macOS, breaks on disconnect, and triggers eager reads from clipboard history managers.
- **A separate bandwidth token bucket and custom revision counters.**
  Sharing the existing bulk-channel pacing avoids a second mechanism; if bulk transfers delay video, the shared pacing is mended once for both.
- **Clearing the Linux primary selection on picture writes, RTF/SVG/animated formats, and JetKVM rich clipboard.**
  Each pays for itself only in rare cases or cannot fit the 64 KiB JetKVM USB limit.

## Consequences

- `jetkvm-desktop-clipboard` exposes `Offered`, `Content`, `Png`, `peek`, and `copy_content` for both OS Services and the viewer.
- OS Services and the viewer adopt the new formats and bulk channel in follow-up changes, leaving user-visible behavior unchanged until both sides are wired up.
- Older peers and JetKVM connections keep plain-text sharing unchanged.

## References

- `crates/jetkvm-desktop-clipboard`
- `crates/jetkvm-desktop/src/clipboard.rs`
- `crates/jetkvm-desktop/src/wayland_drops.rs`
