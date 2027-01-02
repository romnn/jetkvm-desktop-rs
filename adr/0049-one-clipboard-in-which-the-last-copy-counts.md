# 49. Both computers have one clipboard, in which the last copy counts

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 10](0010-recovery-and-input-have-one-owner-each.md) on the order of input and
[ADR 48](0048-one-computer-has-the-input-at-a-time.md) on which computer gets it.

## Context

A dictation program can copy a sentence and press Ctrl+V a few milliseconds later.
The viewer used to send text only when its window got the focus.
If it already had the focus, the other computer pasted the previous sentence
([#208](https://github.com/romnn/jetkvm-desktop-rs/issues/208)).

The desktop can tell the viewer of the key before it tells it of the copy.
Even if the viewer sends the text first, input and clipboard calls travel on separate channels.
Through a JetKVM the key even arrives over a different USB interface.
In a terminal, pasting the wrong text and then pressing Enter could run a command.

## Decision

**The last copy counts, wherever the user made it.**
There is one shortcut to paste and no notice for an ordinary copy.

- The viewer starts sharing at `App::activate`, once this computer has the input.
  It looks at the local clipboard on focus and checks its change count every 100 ms while focused.
  A new text goes over at once, also for a paste from a menu.
- One task orders the transfers between clipboards.
  It remembers the local copy and what the other computer held when that copy was first dealt with.
  Whatever else the other computer has later is newer, also after a failed transfer.
  Where a computer counts its copies, the count tells one from another, and the contents do otherwise.
  On focus loss it brings a changed text back, provided nothing newer appeared here while it waited.
  Returning to the window with the same clipboard leaves the other computer's copy alone.
- Only a new session can follow a restart.
  If OS Services reports an entirely empty clipboard then, the viewer deals with the local copy anew.
  An older reply without `nothing` could mean a picture or files, so the viewer leaves it alone.

**The paste key waits for the text.**

- The viewer recognizes the shortcut delivered to the target after mapping modifiers, without extra modifiers.
  It goes by the letter that the key makes here.
  Where the alphabet has no V, as with a Cyrillic or Greek layout, it goes by the place of the key, as programs do then.
  While the viewer captures the keys on Windows, it goes by the name that Windows gives the key, which is V there with such a layout too.
  A Mac target uses Cmd+V and other targets use Ctrl+V.
  Shift+Insert also pastes on Windows and Linux.
  Linux and unknown targets must confirm that a write also sets the primary selection for Shift+Insert.
  If either computer has no clipboard to share, the shortcut goes through unchanged.
  The session admits the key and its wait together into the ordered input queue.
  Earlier input goes through, and later input keeps its place.
- A shortcut captures its own copy while earlier transfers or the first clipboard permissions are pending.
  The viewer records the change count even during a background read and drops the paste if the count moves before it finishes reading that copy.
  Only a successful reply to `guestClipboardSet` lets the key follow a new text.
  The task releases the key before it considers another copy.
- After two seconds the viewer leaves the paste out and says why.
  It drops ordinary key presses queued behind it, such as Enter, and keeps releases.
  A write already sent can still finish.
- A copy that cannot be shared costs one paste, unless the other computer has a newer copy.
  A second paste lets the user choose what is already there.
  A failed transfer must succeed before its text can be pasted, unless the other computer has a newer copy.
- A menu or mouse click does not identify itself as a paste, so it cannot wait.

**Marked secrets stay on the computer that holds them.**
Only a paste shortcut with `share-clipboard-passwords` enabled can send a marked password from here.
The viewer must know the target's operating system to tell a paste from a control character.
The place of a key is enough to wait for a copy, but not to send a password, as it can make another letter on the target.
Even then, what was already marked at activation and what was copied for a viewer prompt stay here.
The two programs use the same crate to check the marks and read the content of a single copy.

**A short plain text uses the same two calls everywhere.**
Directly and through a JetKVM, these are `guestClipboardGet` and `guestClipboardSet`, with the advertised read
and write permissions.
[ADR 88](0088-more-than-short-text-crosses-the-direct-clipboard.md) has what else crosses a direct connection.
Putting back an earlier text counts as another copy.
To avoid an echo between clipboard bridges, the sender leaves a selection alone if it can promptly confirm that it already holds the requested text.

## What was thought of and left out

- **Sending the key after queuing the clipboard call.**
  Only the other computer's answer tells us when the text is there.
- **A second queue for keys in the window.**
  That would have to repeat what the session knows about releases, held keys and closing.
- **Asking the other computer about every copy.**
  A JetKVM offers no notifications, and only leaving the viewer makes its text useful here.
- **Sharing through a focused Wayland window without Xwayland.**
  Under Wayland, both programs use `data-control` where the desktop offers it and X11 otherwise, which GNOME provides through Xwayland.
  On GNOME without Xwayland there is no clipboard, and the side window says what to install.

## What is not known

The viewer does not learn the keyboard layout of the target.
Where the two have their Latin V in different places, a key that is V only on the target goes over without a wait.

There is no common clock or copy number for the two desktops.
At the first connection the viewer starts with the local text.
Two copies made between observations cannot always be ordered, and two identical remote texts look alike.

## References

- `ClipboardSync` and `Exchange` in `crates/jetkvm-desktop/src/guest.rs`
- `LocalClipboard` in `crates/jetkvm-desktop/src/clipboard.rs`
- `Paste` in `crates/jetkvm-desktop-client/src/session/input.rs`
- `crates/jetkvm-desktop-clipboard`
