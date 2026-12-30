# 88. Pictures cross the direct clipboard

**Status:** accepted · **Date:** 2026-12-30

Extends [ADR 49](0049-one-clipboard-in-which-the-last-copy-counts.md) to pictures.

## Decision

A screenshot copied on either computer can be pasted as usual on the other.
The viewer's `Exchange` sends a new local picture on focus or when the clipboard changes while focused.
It remembers the remote copy on entry and fetches a changed remote picture on leaving only if nothing newer appears here.
A paste menu works because the transfer starts with the copy or focus change.

`guestClipboardGet` reports the desktop's change count and whether the copy holds a picture.
A reply without a count, including through a JetKVM, keeps the existing text exchange.
Plain text still uses the existing calls and their 64 KiB limit.
Nonempty plain text wins over pictures, and file previews do not count as pictures.
The clipboard reader checks the secret marks on the same copy as the picture.
Pictures copied for viewer prompts, marked secret, or with unreadable marks stay local even when password sharing is on.

The direct connection opens one ordered `guest-clipboard-png` channel per transfer.
The viewer requests a read or a write at the reported remote count, using clipboard read or write permission respectively.
The sender gives the PNG length and sends binary chunks for transfer 1.
The channel uses the file transfer's 512 KiB credit, chunks of at most 32 KiB and final confirmation.
Both ends use memory buffers, without paths, temporary files or file copy permission.

The source checks the count around the read and the destination checks just before writing.
A newer copy wins.
The destination confirms a write with its new count after the clipboard accepts the picture.
The viewer remembers both counts so it does not send the picture back.
Replacement, disconnect or a stall closes the channel.
Incomplete or invalid data leaves the clipboard alone.

The clipboard workers convert pictures and give video and input first turn.
Queued bytes have the same limits as file transfers.
The wire holds PNG up to 12 MiB, checked before buffering, with at most 16,777,216 pixels, checked before allocating pixels.
The shared crate passes through offered PNG and converts native TIFF and DIB screenshots with `image`.
Under Wayland it reads from the checked data-control offer, or uses Xwayland on GNOME.
It reads bounded X11 properties, including incremental transfers, and checks for a change of owner.
On macOS it checks the pasteboard count, and on Windows it reads under the lock that protects the marks.
The clipboard writer decodes the incoming PNG before publishing it.
X11 takes a picture in one request of just under 16 MiB, and encoding it again there can make it larger, so 12 MiB leaves room.

If a paste shortcut first sees a new picture, it starts the transfer in the background.
A pending paste blocks mouse input too.
Until the picture is confirmed, paste shortcuts answer at once with “Not pasted”.
A menu or a local application can still paste the old contents meanwhile.
The Linux primary selection is left alone and Shift+Insert refuses pictures there so it cannot paste stale text.

Formatting belongs in a separate exchange that reads HTML and plain text from one checked copy and writes them together.
