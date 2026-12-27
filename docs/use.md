# Use the windows

The viewer has two windows: one with the other computer's screen, and the side window beside it.
It has no full screen of its own, so use that of your system.

The viewer shows nothing over the picture for long.
When something changes, such as the connection, it says so in the middle for a few seconds, and the
picture behind the words is blurred meanwhile.
What lasts is in the side window.

## Keyboard and mouse

Both go to the other computer while the viewer has the focus.

- **The viewer sends which key you press, not the letter on it,** so the other computer's keyboard
  layout decides what it types.
- **On a Mac,** <kbd>Command</kbd> is the other computer's <kbd>Ctrl</kbd>, and <kbd>Control</kbd>
  is its Windows or Super key.
  So <kbd>Command</kbd>+<kbd>C</kbd> copies on Linux and Windows.
  When the other computer is a Mac too, <kbd>Control</kbd>+<kbd>C</kbd> does.
- **Shortcuts that your own system takes,** such as <kbd>Alt</kbd>+<kbd>Tab</kbd> on many desktops,
  stay on your computer.
- **With several monitors,** you see one directly, and the pointer stays on it.
  On Windows and a Mac, that is the main one.
  On Linux, [it depends on the desktop](https://github.com/romnn/os-services/blob/main/docs/direct-details.md#the-picture).
  Behind a JetKVM, this needs [this fork of OS Services](https://github.com/romnn/os-services) on
  the other computer, with Wayland, or with X11 on NVIDIA graphics.

## The side window

- **Metrics** shows the latency of the last 30 seconds, then the JetKVM, the network and your
  computer.
  Bad values turn red.
  **Microphone on** stands there for as long as the other computer can hear you.
  The latency leaves out the time that the other side took to capture and encode the picture.
- **Power** switches the other computer on and off, [through a JetKVM](jetkvm.md#power).
  Without one, there is no such tab.
- **Settings** shows the video's format, the decoder, the files that you sent and the connection,
  and changes the sound, the microphone, the scaling and the TV.
  When something does not work, it also says why.
  Most changes [are saved](settings.md#what-the-side-window-saves).

Closing it leaves the viewer open.
To get it back:

- **On macOS,** choose **View → Statistics** in the menu bar.
- **On Linux and Windows,** move the pointer to the top edge of the viewer, and click
  <kbd>Statistics</kbd>.

## Clipboard, files and terminal

These need OS Services on the other computer: [this fork](https://github.com/romnn/os-services) for
a direct connection, or [any](https://github.com/jetkvm/os-services) behind a JetKVM.
Behind a JetKVM, turn on **Enable OS Services** in its settings first.
OS Services then asks on the other computer once whether to allow the JetKVM.
Compare the fingerprint that it shows with the one in **Settings**.

### Clipboard

- **When the viewer gets the focus,** or connects while it has it, the text that you copied on your
  computer goes to the other one.
- **When it loses the focus,** the text that you copied on the other one comes back.

> [!WARNING]
> The viewer sends any text on your clipboard, passwords included, unless it is marked as secret.

- **A text that your password manager marks as secret** stays on your computer, and the settings say
  so.
  To send it too, turn on [`share-clipboard-passwords`](settings.md#the-settings-file).
  On Sway and other desktops that are built on wlroots, a program that runs through Xwayland loses
  the mark, so what it copies is sent.
- **Text only:** pictures and files on the clipboard stay where they are.
- **Up to about 64 KB:** a longer text stays where it is, and the settings say so.
- **After the other computer restarted,** a direct connection puts the text there again.
  Through a JetKVM, copy something else first.
- **On GNOME under Wayland,** your computer needs Xwayland for it, and to paste into the viewer's
  own fields.

### Files

Drop files on the viewer, and they are saved in the other computer's Downloads folder.
The viewer says briefly when they are on their way, and when they arrived or did not.
**Settings** lists them under **Files**, with how far each one is, where it was saved, or why it was
not sent.
Folders are refused.

### Terminal

This opens the other computer's shell in your own terminal:

```bash
jetkvm-desktop machine terminal office
```

- **Directly,** OS Services has to be started there
  [with `--terminal`](https://github.com/romnn/os-services/blob/main/docs/direct-details.md#terminal).
- **With both addresses in the settings file,** the terminal goes through the JetKVM, and a window
  with a direct connection stays open.
  To open the shell directly, name the computer's own address, such as `100.64.0.7:8080`.
- **It takes the place of a window** at the same address.
  That window offers to reconnect.
