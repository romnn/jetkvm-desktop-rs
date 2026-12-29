---
title: Screen, keyboard and mouse
weight: 2
description: "The viewer and its side window, which keys go to the other computer, Command and Control on a Mac, several monitors, and a screen that sleeps."
---

# Screen, keyboard and mouse

The viewer has two windows: one with the other computer's screen, and the side window beside it.

The viewer shows nothing over the picture for long.
When something changes, such as the connection, it says so in the middle for a few seconds, and the picture behind the words is blurred meanwhile.
What lasts is in the side window.

## Resize the viewer

On macOS, Windows and supported X11 desktops, the viewer adjusts its height to the first picture unless you've already resized it.
If the picture changes shape, as when the other screen rotates, the viewer adjusts its height once more.
It keeps the window's width and grows at most to the bottom of the screen.
On Windows, the first screen edge or taskbar across the window's width limits how far it grows.
If the window already crosses that edge, it shrinks only when the new picture needs less height.

When you maximize or tile a window, the desktop chooses its size.

On macOS and Windows, drag any edge or corner and the window keeps the picture's shape.
On Windows you can drag across monitors or let part of the window hang off the screen if your desktop allows it.

On X11, the window manager can keep the picture's shape as you drag.
If the picture is too tall for the space below the window's top edge, you can resize freely.

On Wayland you can resize the window freely, even before the first picture arrives.
Any space beside or above and below the picture stays black.

## Full screen

The picture fills the whole screen that the window is on, without a bar, a dock or a taskbar.

- **On Linux and Windows,** click the button beside the computer's name in the side window.
  Or move the pointer to the top edge of the viewer, and click <kbd>Full Screen</kbd>.
  <kbd>Exit Full Screen</kbd> is at the same edge.
- **On macOS,** use the green button of the window, or **View → Enter Full Screen** in the menu bar.
  Both come back when you move the pointer to the top edge.

Your desktop's own full-screen shortcut works too.
Entering or leaving full screen ends a drag at the last position sent to the other computer.

To leave full screen with the keyboard, press <kbd>Ctrl</kbd>+<kbd>Escape</kbd>.
The viewer keeps Escape here and releases any Control it already sent.
If Windows on your own computer opens Start instead, use **Exit Full Screen** at the top edge.

On a Mac, press <kbd>Control</kbd> and <kbd>Escape</kbd> together, even though <kbd>Command</kbd> usually sends Ctrl.
The viewer waits up to 200 ms for Escape before sending a held Control as the other computer's Windows or Command key.
If you hold Control longer before pressing Escape, the Start menu may open on the other computer.

The side window stays open behind the picture, or beside it on another monitor.
On Sway, leave full screen to reach [the side window](#the-side-window).

With two monitors, two viewers can each fill one, and the mouse moves from one to the other.
A click gives the keyboard to the viewer that you click.

If the other computer's screen has another shape than yours, the rest stays black.

## The side window

- **Metrics** shows [the latency]({{< ref "/docs/use/metrics.md" >}}) of the last 30 seconds, then the other computer, the JetKVM, the network and your computer.
  Bad values turn red.
  **Microphone on** stands there for as long as the other computer can hear you.
- **Power** lets you [restart, put to sleep or wake a Linux computer directly]({{< ref "/docs/use/power.md" >}}) or [use the controls of a JetKVM]({{< ref "/docs/jetkvm/power.md" >}}).
- **Settings** shows the video's format, the decoder, the files that you send and receive and the connection, and changes the display, the sound, the microphone, the scaling and the TV.
  When something does not work, it also says why.
  Most changes [are saved]({{< ref "/docs/settings/file.md#what-the-side-window-saves" >}}).

Closing it leaves the viewer open.
You can reopen the side window or bring it to the front in full screen.

- **On macOS,** choose **View → Controls** in the menu bar.
- **On Linux and Windows,** move the pointer to the top edge of the viewer, and click <kbd>Controls</kbd>.

## Screen readers

On Linux, macOS and Windows, your screen reader can read the [list of computers]({{< ref "/docs/use/choose.md" >}}) and the **Controls** window.
In **Metrics**, you can read the current latency, hear which times it leaves out and follow the path of the picture.
When the warning changes, the viewer announces the new message, such as **Slow network**, without reading every new number aloud.

If a connection fails, the viewer announces a short message such as **Not reachable**.
You can read the full explanation separately.
It may include an address, as can the list of computers, the address field, **Settings** and **Power**.
Check the address in **Power** before you turn a computer off.

The viewer hides the digits of pairing codes and TV PINs on screen and from screen readers.

The other computer sends its screen as a picture.
Your screen reader cannot read the windows inside that picture.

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

Over a direct connection, the other computer releases held keys and buttons when the viewer leaves.
If the viewer falls silent, OS Services releases ordinary keys after a quarter of a second and modifiers and mouse buttons after four seconds.

Two cases differ:

- **While a Windows program that runs as an administrator is in front,** Windows does not allow that.
  They are released once another window is in front.
- **If OS Services crashes,** Wayland releases them at once.
  On Windows and X11 with OS Services 1.0.0, a key or button can stay down until someone presses and releases it.
  With newer versions, the installed service releases them when it restarts, normally after two seconds.
  On X11, keys and buttons held at the computer stay down.

## Several monitors

**Directly,** you see one of them, and the pointer stays on it.
On Windows, macOS and Linux with Wayland, choose another one under **Display** in the settings of the side window.
The viewer remembers your choice for each computer, even if it reconnects right away.
Choosing a display ends a drag and ignores clicks until the first picture appears.
The keyboard still works.

If the monitor you chose is disconnected or cannot be shown, OS Services tries another active display if there is one.
The settings say why the display changed.
To keep that display when the missing monitor returns, choose it under **Display**.

That takes an OS Services on the other computer that is newer than 1.0.0.
With an older one or on X11, there is no such row.
There, and until you choose, you see:

- **On Windows and a Mac,** the main one.
  When another one becomes that, for example after you unplug a dock, the picture and the mouse follow.
- **On Linux with Wayland,** the first one by its name, such as `DP-1` before `HDMI-A-1`.
  The mouse does nothing on a rotated display.
- **On X11 with OS Services newer than 1.0.0,** the primary display if it is on, otherwise the first active one.
  The picture stays on that monitor when you rearrange the desktop, and the mouse follows rotation and scaling.
- **On X11 with OS Services 1.0.0,** usually the display at the top left.
  The mouse does nothing on a rotated display.
  NVIDIA's own X server is the exception.
  There, OS Services prefers the primary display and the mouse works even when the display is rotated.

[The log]({{< ref "/docs/run/logs.md" >}}) on the other computer names it, as in `direct: capturing card0-DP-1 at 2560x1440`.

**Through a JetKVM,** you see what it gets over HDMI.
With [OS Services behind it]({{< ref "/docs/behind-jetkvm" >}}), you choose the display and its size on the JetKVM's web page.
Where the mouse goes then depends on the other computer:

- **On Windows and a Mac,** the mouse of a JetKVM works on the main display only.
  When you choose another one with OS Services newer than 1.0.0, the viewer blocks clicks and the settings say why.
  With version 1.0.0, clicks can land on the main display.
  Make that display the main one, or connect directly.
- **On Linux,** it stays on the display that you see with [this fork of OS Services](https://github.com/romnn/os-services) on Wayland or X11.
  On X11 with version 1.0.0, this requires NVIDIA's own driver.

## A screen that sleeps

It has no picture, and the viewer says so.

- **On Linux,** a key or a mouse move from the viewer wakes it, even while the viewer restores your display.
- **On Windows and a Mac,** it turns on when a viewer connects directly, and stays on while it is there.
  On Windows, a screen saver still starts.

A computer that sleeps as a whole cannot be reached directly.
[Stay awake]({{< ref "/docs/direct/no-monitor.md#stay-awake" >}}) says how to prevent that.
