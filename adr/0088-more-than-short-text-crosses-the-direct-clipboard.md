# 88. Pictures, long texts and formatting cross the direct clipboard

**Status:** accepted · **Date:** 2026-12-30

Extends [ADR 49](0049-one-clipboard-in-which-the-last-copy-counts.md) to pictures, long texts and formatting.

## Pictures

A screenshot copied on either computer can be pasted as usual on the other.
The viewer's `Exchange` sends a new local picture on focus or when the clipboard changes while focused.
It remembers the remote copy on entry and fetches a changed remote picture on leaving only if nothing newer appears here.
A paste menu works because the transfer starts with the copy or focus change.

`guestClipboardGet` reports the desktop's change count and whether the copy holds a picture.
A reply without a count, including through a JetKVM, keeps the existing text exchange.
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
The paste waits for the picture as for a text, for two seconds at most, and then says “Not pasted”.
After a failed transfer, the next paste or focus tries again.
A menu or a local application can still paste the old contents meanwhile.
The Linux primary selection is left alone and Shift+Insert refuses pictures there so it cannot paste stale text.

## Long and formatted texts

A text that is too long for one message or has formatting goes over whole too, once the other computer says that
it takes that (`longText`).
It takes the same way as a picture, on a channel of its own kind, `guest-clipboard-text`: the same counts, the
same credit, and a newer copy wins.
So the first look at a clipboard only says that a text has formatting, and the program that copied makes that only
when it is fetched.

- **The bytes are the plain text and its HTML,** which the clipboard crate reads from one checked copy and writes
  together.
  Each has at most 4 MiB, and a longer text stays where it is, which the viewer says.
  A text whose formatting is damaged, too long or missing goes over without it.
- **A short text without formatting keeps the two calls of ADR 49,** as those take one round trip.
- **On Linux the primary selection gets the plain text first,** so that Shift+Insert never pastes an older one.
- **When formatting does not come back,** as while files are copied, the plain text of the first look does.
- **Through a JetKVM nothing changes,** as its protocol has no room for either.

HTML is the only format, as every desktop has it and browsers, mail programs and office programs read it.
What it contains is for the program to judge that it is pasted into, as with any copy.
