---
title: Screen, keyboard and mouse
weight: 2
description: "The viewer and its side window, which keys go to the other computer, Command and Control on a Mac, several monitors, and a screen that sleeps."
---

# Screen, keyboard and mouse

The viewer has two windows: one with the other computer's screen, and the side window beside it.
It has no full screen of its own, so use that of your system.

The viewer shows nothing over the picture for long.
When something changes, such as the connection, it says so in the middle for a few seconds, and the picture behind the words is blurred meanwhile.
What lasts is in the side window.

## The side window

- **Metrics** shows [the latency]({{< ref "/docs/use/metrics.md" >}}) of the last 30 seconds, then the other computer, the JetKVM, the network and your computer.
  Bad values turn red.
  **Microphone on** stands there for as long as the other computer can hear you.
- **Power** switches the other computer on and off, [through a JetKVM]({{< ref "/docs/jetkvm/power.md" >}}).
  Without one, there is no such tab.
- **Settings** shows the video's format, the decoder, the files that you sent and the connection, and changes the sound, the microphone, the scaling and the TV.
  When something does not work, it also says why.
  Most changes [are saved]({{< ref "/docs/settings/file.md#what-the-side-window-saves" >}}).

Closing it leaves the viewer open.
To get it back:

- **On macOS,** choose **View → Statistics** in the menu bar.
- **On Linux and Windows,** move the pointer to the top edge of the viewer, and click <kbd>Statistics</kbd>.

## Keyboard and mouse

Both go to the other computer while the viewer has the focus.

- **The viewer sends which key you press, not the letter on it,** so the other computer's keyboard layout decides what it types.
  Directly, that is the layout of the whole desktop, and one that is set for one keyboard only does not apply.
- **Shortcuts that your own system takes,** such as <kbd>Alt</kbd>+<kbd>Tab</kbd> on many desktops, stay on your computer.

Over a direct connection, the other computer may need one more step for them:

| The other computer | What it needs |
|---|---|
| Linux with X11 | nothing |
| Linux with Wayland | [one more command]({{< ref "/docs/direct/linux.md" >}}) |
| Windows | nothing, but [not everything takes them]({{< ref "/docs/direct/windows.md#what-does-not-work" >}}) |
| Mac | [a permission]({{< ref "/docs/direct/mac.md" >}}) |

### The pointer

With a high-resolution mouse wheel, the viewer adds up small movements until they make a whole notch.
If you reverse direction partway through a notch, it starts counting again.

Directly to a Mac, the pointer over the picture is your own, so it does not lag behind your hand.
It has the shape that it has on the Mac, such as the one for text, and disappears while you type there until you move the mouse.
A click always lands where you see it.

From other computers, and while a TV shows the picture, the picture has the other computer's pointer in it, a moment behind yours.
Then too, a click lands at your own one.

### Scrolling

Directly to a computer, a page there glides as it does on your own one, with a touchpad and with a wheel that turns in fine steps.
When you let go of the touchpad and your system scrolls on for a moment, as macOS and Windows do, the other computer does the same, and stops when you touch it again.

The viewer sends each scroll as soon as the connection can take it.
If scrolls have to wait, the viewer adds them up and sends them before the next pointer move, click or key press.

The viewer saves partial steps between scrolls when the other computer takes only whole wheel notches.
This happens with a JetKVM, a Linux computer with X11 or OS Services 1.0.0 and earlier.

If the other computer runs Linux, turning on natural scrolling for its mouse reverses the direction again.
A few Windows programs ignore scrolls of less than one notch.

### From a Mac

<kbd>Command</kbd> is the other computer's <kbd>Ctrl</kbd>, and <kbd>Control</kbd> is its Windows or Super key.
So <kbd>Command</kbd>+<kbd>C</kbd> copies on Linux and Windows.
When the other computer is a Mac too, <kbd>Control</kbd>+<kbd>C</kbd> does.

### To a Mac

Over a direct connection, the Windows key is <kbd>Command</kbd>, and <kbd>Alt</kbd> is <kbd>Option</kbd>.
Caps Lock is at first as on the Mac, and then counts only for what the viewer types.
The viewer sends no <kbd>Fn</kbd> key.

These keys do nothing on a Mac, which has no codes for them:

- <kbd>F21</kbd> to <kbd>F24</kbd>
- Henkan and Muhenkan
- Katakana, Hiragana and Zenkaku/Hankaku, where a keyboard has them as keys of their own

### When the connection ends

Over a direct connection, the other computer releases every key and button that you hold: at once when the viewer leaves, and after about 4 seconds when nothing comes from it any more.

Two cases differ:

- **While a Windows program that runs as an administrator is in front,** Windows does not allow that.
  They are released once another window is in front.
- **If OS Services itself is killed,** a Wayland desktop releases them.
  An X server and Windows keep them held until someone presses the same key.

## Several monitors

**Directly,** you see one of them, and the pointer stays on it:

- **On Windows and a Mac,** the main one.
  When another one becomes that, for example after you unplug a dock, the picture and the mouse follow.
- **On Linux with Wayland,** the first one by its name, such as `DP-1` before `HDMI-A-1`.
- **On Linux with X11,** the one at the top left, or the primary one with NVIDIA's own driver.

[The log]({{< ref "/docs/run/logs.md" >}}) on the other computer names it, as in `direct: capturing card0-DP-1 at 2560x1440`.
On Linux, the mouse does nothing while that display is rotated, except with NVIDIA's own driver under X11.

**Through a JetKVM,** you see what it gets over HDMI.
With [OS Services behind it]({{< ref "/docs/behind-jetkvm" >}}), you choose the display and its size on the JetKVM's web page.
For the pointer to stay on that display, the other computer needs [this fork of OS Services](https://github.com/romnn/os-services), with Wayland, or with X11 on NVIDIA graphics.

## A screen that sleeps

It has no picture, and the viewer says so.

- **On Linux,** a key or a mouse move from the viewer wakes it.
- **On Windows and a Mac,** it turns on when a viewer connects directly, and stays on while it is there.
  On Windows, a screen saver still starts.

A computer that sleeps as a whole cannot be reached directly.
[Stay awake]({{< ref "/docs/direct/no-monitor.md#stay-awake" >}}) says how to prevent that.
