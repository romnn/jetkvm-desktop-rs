---
title: Clipboard and files
weight: 3
description: "Share text and screenshots, send files and bring back files and folders from the other computer."
---

# Clipboard and files

Both need OS Services on the other computer:

- **Directly,** it runs there already.
- **Through a JetKVM,** [set it up behind the JetKVM]({{< ref "/docs/behind-jetkvm" >}}) first.

## Clipboard

Copy text on either computer and paste it with the usual shortcut.
The last copy counts, even when a dictation program or clipboard history copies and pastes while the viewer already has the focus.
An ordinary copy makes no announcement.

- **To paste there,** give the viewer the focus.
  It sends the text on your clipboard when you connect and shares new text while you work.
  Returning to the viewer leaves a newer copy on the other computer alone.
- **To paste here,** copy on the other computer and switch to a local window.
  The text comes back unless you copied something else here in the meantime.

> [!WARNING]
> The viewer shares unmarked text automatically, including passwords that have no secret mark.

### Screenshots

On a direct connection, copy a screenshot here, then focus the viewer and paste on the other computer. To bring a screenshot back, copy it there and switch to a local window before pasting. Use the usual paste shortcut or menu. The viewer also sends a picture copied here while it already has focus.

Pictures up to 12 MiB as PNG and up to 16,777,216 pixels can cross the clipboard. Marked pictures stay on the computer where you copied them. When a copy holds both plain text and a picture, the viewer shares the text.

A paste shortcut waits up to two seconds for the picture. If it says **Not pasted**, try again in a moment. A menu or local application can still paste the previous contents until the picture arrives. On Linux, use the regular paste shortcut for pictures, since <kbd>Shift</kbd>+<kbd>Insert</kbd> can paste the primary selection.

### Long and formatted text

On a direct connection, up to 4 MiB of text go over, and the formatting goes with it, such as the links of a web page or the cells of a table.
A program that knows only plain text gets that.
Both programs have to be newer than 1.1.0.

Through a JetKVM, plain text of up to about 64 KB goes over.

### What is not shared

- **Marked passwords** stay on the computer where you copied them.
  To send one from here, enable [`share-clipboard-passwords`]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}), copy it after the viewer shows the computer and press a paste shortcut in the viewer.
  Even with that setting, a marked password already on your clipboard when the viewer first shows a computer stays here.
- **Content copied for the viewer itself,** such as a pairing code or a password that it asks for, stays here even when you switch computers.
- **Files** stay on their own computer.
  To bring back files, use [Paste here](#get-files-and-folders).
- **Text that is [too long](#long-and-formatted-text)** stays where it is.
  The side window says why under **Settings**.

On Sway and other desktops built on wlroots, a program running through Xwayland can lose the secret mark.
The viewer treats that text like any other unmarked text.

### When a paste is left out

The viewer waits up to two seconds for the other computer to confirm it has the text.
Use the shortcut that pastes on the other computer, without extra modifiers.

| Other computer | From Linux or Windows | From a Mac |
| --- | --- | --- |
| Linux or Windows | <kbd>Ctrl</kbd>+<kbd>V</kbd> | <kbd>Command</kbd>+<kbd>V</kbd> |
| Mac | <kbd>Super</kbd> or <kbd>Windows</kbd> + <kbd>V</kbd> | <kbd>Control</kbd>+<kbd>V</kbd> |

The viewer [swaps Command and Control on a Mac]({{< ref "/docs/use/keyboard-and-mouse.md#from-a-mac" >}}).
With a keyboard layout that has no V, such as Cyrillic or Greek, press the key in its place.
To paste a [marked password](#what-is-not-shared), switch to a layout with a V before you press it.
If the other computer does not report its operating system, the viewer assumes the Linux and Windows shortcut for ordinary text.
In that case, marked passwords stay here even with password sharing enabled.

If the clipboard changes before the viewer can read the copy you meant, the viewer leaves out the paste.
A paste from a menu or with the mouse cannot wait.

If the viewer says **Not pasted**, it also leaves out keys you pressed while waiting, such as <kbd>Enter</kbd>.
This keeps a terminal from running an older command.

- If the copy is still on its way or the transfer failed, try pasting again in a moment.
- If the copy must stay here, paste again to use what the other computer has.

### What to know

- <kbd>Shift</kbd>+<kbd>Insert</kbd> also waits on Windows and Linux.
  A Linux terminal can paste the primary selection, so on Linux or an unknown system the viewer needs confirmation that OS Services sets both selections.
- If the viewer has no access to the clipboard on this computer, you can still copy and paste on the other computer.
- If a dictation program puts the previous text back after a paste, that counts as another copy.
  It replaces whatever was on the other clipboard.
- After a restart, a direct connection can put the shared text back if the other clipboard is entirely empty.
  Through a JetKVM, copy the text again.
- GNOME needs Xwayland for clipboard sharing and for copying or pasting in the viewer's own fields.
  If **Settings** reports that it is missing, install `xwayland` or `xorg-x11-server-Xwayland` on that computer and sign in again.

## Files

### Get files and folders

**Paste here** needs a direct connection and versions of both programs newer than 1.0.0.
On the other computer, put `allow-file-copy = true` above `[viewers]` in [the settings of OS Services]({{< ref "/docs/settings/os-services.md" >}}) and [restart the service]({{< ref "/docs/run/start.md#restart" >}}).
This allows every paired viewer to get files and folders still on the clipboard, even those copied before it connected.

1. In the file manager on the other computer, select files or folders and choose **Copy**.
2. In [the side window]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}), open **Settings → Files** and click **Paste here**.
3. Watch the progress there, or click **Stop**. When the copy finishes, the same place gives the name of the new folder in Downloads on this computer.

- Each paste gets a new folder. It keeps empty folders too.
- Stop, disconnect or switch computers during a paste and the viewer removes the unfinished copy.
- Copy up to 256 items at a time, counting everything inside the folders. If a folder contains a link, a file cannot be read or a name cannot be saved here, the whole paste fails.

### Send files

This works through a JetKVM too, and needs no `allow-file-copy`.
Drop files on the viewer, and they are saved in the other computer's Downloads folder.
The viewer says briefly when they are on their way, and when they arrived or did not.
On Linux, if the viewer cannot read a local path for one item, it marks that item **Not sent** and sends the other files.
If the viewer cannot read the whole list within five seconds, it tells you that no files were sent.
If you switch computers before the list arrives, the viewer cancels the drop and tells you in the next window.
Wait for the new computer to appear before dropping files on it.
If you drop them too early, the viewer refuses the whole drop and tells you once.

**Settings** in the side window lists them under **Files**, with how far each one is, where it was saved, or why it was not sent.
**Unconfirmed** means that the viewer lost the answer and the file may already be there.
Folders are refused, and so is every file while the viewer asks you something.

Over a direct connection:

- **The Downloads folder** is created if there is none.
  When that is not possible, as on a disk that is not connected, the file is refused.
- **A file with the same name** stays, and the new one gets another name.
- **Until it is complete,** a file has a name that starts with `IP-KVM OS Services` and ends with `.part`.
  If OS Services is killed before that, such a file stays, and you can delete it.
