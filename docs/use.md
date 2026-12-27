# Use the windows

The viewer has two windows: one with the other computer's screen, and the side window beside it.
It has no full screen of its own, so use that of your system.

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
- **With several monitors,** you see the main one directly, and the pointer stays on it.
  Behind a JetKVM, this needs [this fork of OS Services](https://github.com/romnn/os-services) on
  the other computer, with Wayland, or with X11 on NVIDIA graphics.

## The side window

- **Metrics** shows the latency of the last 30 seconds, then the JetKVM, the network and your
  computer.
  Bad values turn red.
  The latency leaves out the time that the other side took to capture and encode the picture.
- **Power** switches the other computer on and off, [through a JetKVM](jetkvm.md#power).
  Without one, there is no such tab.
- **Settings** shows the video's format, the decoder and the connection, and changes the sound, the
  microphone, the scaling and the TV.
  Most changes [are saved](settings.md#what-the-side-window-saves).

Closing it leaves the viewer open.
To get it back:

- **On macOS,** choose **View → Statistics** in the menu bar.
- **On Linux and Windows,** move the pointer to the top edge of the viewer, and click
  <kbd>Statistics</kbd>.

## Clipboard, files and terminal

These need OS Services on the other computer: [this fork](https://github.com/romnn/os-services) for
a direct connection, or [any](https://github.com/jetkvm/os-services) behind a JetKVM.
Behind a JetKVM, OS Services asks on the other computer once whether to allow the JetKVM.
Compare the fingerprint that it shows with the one in **Settings**.

### Clipboard

- **Click into the viewer,** and the text that you copied on your computer is on the other one too.
- **Click into a window of your own computer,** and the text that you copied on the other one is on
  its clipboard.

> [!WARNING]
> The viewer sends any text on your clipboard, passwords included, unless it is marked as secret.

- **A text that your password manager marks as secret** stays on your computer, and the settings say
  so.
  To send it too, turn on [`share-clipboard-passwords`](settings.md#the-settings-file).
- **Text only:** pictures and files on the clipboard stay where they are.
- **Up to about 64 KB:** a longer text stays where it is, and the settings say so.
- **After the other computer restarted,** a direct connection puts the text there again.
  Through a JetKVM, copy something else first.
- **On GNOME under Wayland,** your computer needs Xwayland for it, and to paste into the viewer's
  own fields.

### Files

Drop files on the viewer, and they are saved in the other computer's Downloads folder.
The viewer shows how far each one is, and where it was saved.
Folders are refused.
When OS Services does not run there, or takes no files, the viewer says so.

### Terminal

This opens the other computer's shell in your own terminal:

```bash
jetkvm-desktop machine terminal office
```

- **Directly,** OS Services has to be started there
  [with `--terminal`](https://github.com/romnn/os-services/blob/main/docs/direct.md#terminal).
- **With both addresses in the settings file,** the terminal goes through the JetKVM, and a window
  with a direct connection stays open.
  To open the shell directly, name the computer's own address, such as `100.64.0.7:8080`.
- **It takes the place of a window** at the same address.
  That window offers to reconnect.
