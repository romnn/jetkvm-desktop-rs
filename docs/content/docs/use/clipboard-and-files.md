---
title: Clipboard and files
weight: 3
description: "Copy text here and paste it there, which text stays on its computer, and drop files on the viewer to send them."
---

# Clipboard and files

Both need OS Services on the other computer:

- **Directly,** it runs there already.
- **Through a JetKVM,** [set it up behind the JetKVM]({{< ref "/docs/behind-jetkvm" >}}) first.

## Clipboard

- **When the viewer gets the focus,** or connects while it has it, the text that you copied on your computer goes to the other one.
- **When it loses the focus,** the text that you copied on the other one comes back.

> [!WARNING]
> The viewer sends any text on your clipboard, passwords included, unless it is marked as secret.

### What is not shared

- **A text that your password manager marks as secret** stays on your computer, and the settings say so.
  To send it too, turn on [`share-clipboard-passwords`]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}).
  Even then, a marked secret already on the clipboard when the viewer first draws a computer stays here.
- **What a password manager marks as secret on the other computer** never leaves that one over a direct connection.
- **A text that you copied for the viewer itself,** such as a code or the password of a JetKVM, stays on your computer.
  What you copy after you have answered the viewer is shared again.
- **Pictures and files on the clipboard** stay where they are, as only text is shared.
- **A text longer than about 64 KB** stays where it is, and the settings say so.

On Sway and other desktops that are built on wlroots, a program that runs through Xwayland loses the mark, so what it copies is shared.

### What to know

- **After the other computer restarted,** a direct connection puts the text there again, unless something else is on the clipboard by then.
  Through a JetKVM, copy something else first.
- **A clipboard that you empty yourself** during a direct connection stays empty.
- **On GNOME under Wayland,** your computer needs Xwayland for the clipboard, and to paste into the viewer's own fields.

## Files

Drop files on the viewer, and they are saved in the other computer's Downloads folder.
The viewer says briefly when they are on their way, and when they arrived or did not.
On Wayland, if the viewer cannot read the list of dropped files, it tells you that none were sent.

**Settings** in the side window lists them under **Files**, with how far each one is, where it was saved, or why it was not sent.
**Unconfirmed** means that the viewer lost the answer and the file may already be there.
Folders are refused, and so is every file while the viewer asks you something.

Over a direct connection:

- **The Downloads folder** is created if there is none.
  When that is not possible, as on a disk that is not connected, the file is refused.
- **A file with the same name** stays, and the new one gets another name.
- **Until it is complete,** a file has a name that starts with `IP-KVM OS Services` and ends with `.part`.
  If OS Services is killed before that, such a file stays, and you can delete it.
