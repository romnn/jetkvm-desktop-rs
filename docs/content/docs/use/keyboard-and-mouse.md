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

When your desktop reports that a window is minimized or completely covered, the viewer stops drawing that window to save power.
Windows reports minimization only, and some Wayland desktops cannot report hidden windows.
The connection, sound, input and any stream to a TV continue.
Screen readers can still use the list of computers and the **Controls** window.
When the window returns, you see the latest picture right away.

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

The viewer fills the screen that the window is on and hides the desktop bars and dock.

- **On Linux and Windows,** click the button beside the computer's name in the side window.
  Or move the pointer to the top edge of the viewer, and click <kbd>Full Screen</kbd>.
  <kbd>Exit Full Screen</kbd> is at the same edge.
- **On macOS,** use the green button of the window, or **View → Enter Full Screen** in the menu bar.
  Both come back when you move the pointer to the top edge.

Your desktop's own full-screen shortcut works too.
Entering or leaving full screen ends a drag at the last position sent to the other computer.

To leave full screen with the keyboard, press <kbd>Ctrl</kbd>+<kbd>Escape</kbd>.
The viewer keeps Escape here and releases any Control it already sent.
This leaves the [Send all keys](#send-all-keys) setting for the window as it was.

On a Mac, press <kbd>Control</kbd> and <kbd>Escape</kbd> together, even though <kbd>Command</kbd> usually sends Ctrl.
By default the viewer waits up to 200 ms for Escape before sending a held Control as the other computer's Windows or Command key.
If you hold Control longer before pressing Escape, the Start menu may open on the other computer.

The side window stays open behind the picture, or beside it on another monitor.
On Sway, leave full screen to reach [the side window](#the-side-window).

With two monitors, two viewers can each fill one, and the mouse moves from one to the other.
A click gives the keyboard to the viewer that you click.

### The bars beside the picture

When the picture leaves enough room in full screen, the viewer shows the computer's name and the [latency]({{< ref "/docs/use/metrics.md" >}}) in the black space beside or below it.
On a MacBook display with a camera cutout, the bars use the strip beside the camera even when the picture fills the area below.
For the first five seconds, the bar shows how to leave full screen.
The bars dim while you work and brighten when you move the pointer over either one.
The bars update with each picture, or on their own once the picture has stood still for a second.
A slow connection gets the same warning as in **Metrics**.
Only **Metrics** announces the warning to a screen reader.

Choose **Settings → Window → Full screen bars** in the side window, or set `full-screen-bars` in the [settings file]({{< ref "/docs/settings/file.md" >}}).

| Theme | What you see |
|---|---|
| `"quiet"` (default) | The name and latency in a corner |
| `"alert"` | Only trouble and the microphone when it is on |
| `"sentence"` | The latency in words |
| `"widget"` | A card with latency and frames per second |
| `"path"` | How long encoding, the network and decoding take |
| `"terminal"` | The numbers in green, including packet loss |
| `"off"` | Black bars |

## The side window

- **Metrics** shows [the latency]({{< ref "/docs/use/metrics.md" >}}) of the last 30 seconds, then the other computer, the JetKVM, the network and your computer.
  Bad values turn red.
  The buttons beside the latency switch [your microphone and the sound]({{< ref "/docs/use/sound-and-microphone.md" >}}).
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

Both go to the computer whose viewer has focus, with one exception for [two full-screen viewers](#two-full-screen-viewers).

- **The viewer sends which key you press, not the letter on it,** so the other computer's keyboard layout decides what it types.
  Directly, that is the layout of the whole desktop, and one that is set for one keyboard only does not apply.
- **Full screen** also sends [desktop shortcuts](#send-all-keys) that the system lets the viewer take.

Over a direct connection, the other computer may need one more step for them:

| The other computer | What it needs |
|---|---|
| Linux with X11 | nothing |
| Linux with Wayland | [one more command]({{< ref "/docs/direct/linux.md" >}}) |
| Windows | nothing, but [not everything takes them]({{< ref "/docs/direct/windows.md#what-does-not-work" >}}) |
| Mac | [a permission]({{< ref "/docs/direct/mac.md" >}}) |

### Send a shortcut with a click

In the side window, open **Settings → Keyboard** and click **Send** beside the shortcut.
On a Mac you can also choose it from the **Keyboard** menu.
This works even when your own desktop keeps the shortcut.
The viewer releases any keys you were holding before it sends the shortcut.

| Connection | Shortcuts |
|---|---|
| Through a JetKVM | Ctrl+Alt+Delete, Windows key, Alt+Tab |
| Directly to Linux | Ctrl+Alt+Delete, Super key, Alt+Tab |
| Directly to Windows | Windows key, Alt+Tab |
| Directly to a Mac | Command+Tab, Command+Space, Option+Command+Esc |

A direct connection shows these shortcuts when OS Services reports the system and accepts keyboard input.
To sign in to Windows with **Ctrl+Alt+Delete**, connect through the JetKVM.
Windows only accepts that shortcut from a keyboard.

### Two full-screen viewers

Open a viewer on each monitor and put both in full screen.
Move the mouse to the other viewer and type there without clicking.
The [clipboard]({{< ref "/docs/use/clipboard-and-files.md" >}}) follows the keyboard.
A key or mouse button you hold down stays with the computer where you pressed it.
Finish a drag before typing on the other computer.
Touching either viewer does not move the keyboard on its own.
Tapping the other viewer clicks its picture, and the keyboard moves there only if your desktop focuses that viewer and the mouse is not still on the first one.

In **Controls → Settings → Window**, **Keyboard** says **Here** in the viewer that takes new keys.
To keep using a click, turn off **Keyboard follows mouse** in either viewer or set `follow-mouse = false` in the settings file.

Both pictures must be ready for input on the same desktop.
A question, a lost connection or switching to another app ends the handoff.
In a window, even with **Send all keys** on, your desktop decides which window gets the keyboard.

### Send all keys

Full screen asks for desktop shortcuts such as <kbd>Alt</kbd>+<kbd>Tab</kbd> or <kbd>Command</kbd>+<kbd>Tab</kbd>.
To send them in a window too, turn on **Settings → Window → Send all keys** in the side window.
The mouse stays free, so you can click another window to give it the keyboard.
Your shortcuts work here again when the picture loses focus, the viewer asks a question or the connection breaks.

- **Windows** keeps the Windows key and its shortcuts, including <kbd>Windows</kbd>+<kbd>L</kbd> to lock, and <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Delete</kbd>.
  A key held while you enter or leave full screen stays with the computer that took the press.
  Shortcuts keep their key order even while you move the mouse.
  If you press <kbd>Escape</kbd> to cancel a drag, the viewer sends it before the button release.
- **macOS** keeps Lock Screen, Spotlight, Mission Control, screenshots and other shortcuts it takes first.
  If you [keep a Command shortcut here](#shortcuts-to-keep-here), macOS also keeps switching and hiding apps.
- **Linux** sends <kbd>Alt</kbd>+<kbd>Tab</kbd> and a tap on <kbd>Super</kbd> to the other computer when the desktop gives the viewer its shortcuts.
  The tap opens the overview there.
  **<kbd>Super</kbd>+<kbd>L</kbd> always stays here** to lock this computer.
  This follows your local keyboard layout even if you swapped Alt and Super.
  If the viewer receives the shortcut, it asks logind to lock your session.
  If the lock fails or takes more than three seconds, **Screen lock unconfirmed** appears even without video.
  Leave the viewer and lock this computer from the desktop if you see that warning.
  - **On Wayland**, a tap on <kbd>Super</kbd> works straight away if the desktop passes it through.
    To send shortcuts the desktop normally takes, choose **Settings → Window → Lock This Computer** in the side window.
    This locks the local screen if the desktop accepts the request.
    Unlock it to continue.
    Until the desktop confirms a lock, it keeps its shortcuts even in full screen.
    You can switch computers while you wait and still see a warning if the lock fails.
    The confirmation lasts until you quit.
    If a later lock fails, the desktop keeps its shortcuts until you try again and the lock succeeds.
    The desktop can still ask permission, refuse, reserve some shortcuts or take them back.
    If it does not support handing over shortcuts, the button is absent.
  - **On Sway**, configure a `lock` handler in `swayidle` and a locker that reports the lock to logind.
    A binding such as `bindsym --inhibited Mod4+l exec swaylock` also keeps Super+L working while an app takes shortcuts.
  - **X11** gives the viewer the keyboard while the pointer is over the window.
    The viewer takes it only while it can hear lock and sleep requests from logind and delay sleep for the screen to lock.
    It gives the keyboard back when you move the pointer out, after 50 seconds without input, or when the viewer closes.

**On X11, GNOME needs the keyboard to lock the screen.**
You can lock this computer with <kbd>Super</kbd>+<kbd>L</kbd>, the desktop menu or `loginctl lock-session`.
Before sleep the viewer gives GNOME time to lock.
This computer can stay unlocked if the viewer hangs, if you set automatic locking to less than 50 seconds, or if a program asks GNOME to lock directly.

### Media and brightness keys

The viewer sends supported keys whenever your desktop gives them to it, even in a window with **Send all keys** off.
Your system can still keep some keys for itself.

- **Volume and mute** work both directly and through a JetKVM.
- **Play/pause, next track and previous track** need a direct connection to OS Services newer than 1.0.0.
  You can also send **Stop** to Linux and Windows.
  Only the combined **Play/Pause** key toggles playback on the other computer.
- **Brightness** works directly with Linux and macOS when the display supports it.
  Hold the key to send more steps.

JetKVM firmware has no report for playback or brightness keys.
On Windows, **Send all keys** and full screen leave unsupported playback keys with Windows, including **Stop** when the other computer is a Mac.

### Shortcuts to keep here

If you use the same shortcut for dictation on both computers, you can keep it on this one.
Put the shortcut in [the settings file]({{< ref "/docs/settings/file.md" >}}) above the connections, or under just one of them.

```toml
keep-shortcuts = ["Alt+D", "Ctrl+Shift+Space"]
```

The list applies on every system, even in a plain window.
A list for one connection replaces the general list, so `[]` clears it for that computer.

With `Alt+D` in the list, the viewer waits to see what follows Alt.
It sends neither key for Alt+D and both for Alt+E.
If your desktop takes D, the viewer sees only Alt go down and up.
For that reason the viewer normally keeps a lone Alt, Super or modifier from your list here too.
On Linux the viewer also sends a Super tap while it has the desktop’s shortcuts.
On Wayland it can send the tap even before it asks for those shortcuts.
If the desktop takes the other key of a shortcut and leaves the viewer focused, that can look like a tap and open the overview on the other computer.
A click or scroll with Alt held still gets Alt first.

- Name one key, such as `D`, `Tab`, `F5`, `VolumeUp`, `VolumeDown` or `Mute`, with any combination of `Ctrl`, `Alt`, `Shift` and `Super`.
  `Win` and `Cmd` also mean `Super`.
- Letters follow your own keyboard layout. Other keys go by position.
  Use the exact modifiers. For instance, keeping `Alt+D` still sends `Alt+Shift+D`.
- On Linux, keeping a shortcut here stops the viewer from sending it.
  While the viewer has the keyboard, the desktop may still be unable to act on it.
- A program that listens to every key can hear a shortcut even when the viewer gets it too.
  If it runs on both computers, list its shortcut here or give it a different shortcut on each computer.

### The pointer

On a direct connection, when the other computer can leave the pointer out of the picture, the viewer shows your own pointer.
It follows your hand immediately and takes its shape from the other computer.
If it disappears while you type, move the mouse to bring it back.

While a TV plays, the other computer puts its pointer in the picture for both screens.
The viewer hides your own pointer as soon as it shows the first such picture.
With a JetKVM or OS Services 1.0.0, the pointer is always part of the picture.

The pointer in the picture can lag behind your hand.
When you click back into the viewer from another window, that first click only moves the pointer.
Wait for it to catch up before you click again, since clicks land at the current position of your mouse.
If you switch back with the keyboard, you can click without moving the mouse first.

### Scrolling

Directly to a computer, a page there glides as it does on your own one, with a touchpad and with a wheel that turns in fine steps.
When you let go of the touchpad and your system scrolls on for a moment, as macOS and Windows do, the other computer does the same, and stops when you touch it again.

The viewer sends each scroll as soon as the connection can take it.
If scrolls have to wait, the viewer adds them up and sends them before the next pointer move, click or key press.

The viewer saves partial steps between scrolls when the other computer takes only whole wheel notches.
This happens with a JetKVM, a Linux computer with X11 or OS Services 1.0.0 and earlier.

If the other computer runs Linux, turning on natural scrolling for its mouse reverses the direction again.
A few Windows programs ignore scrolls of less than one notch.

### With a touchscreen

On Linux and Windows, tap the picture to click the other computer.
Move one finger to drag from where it touched down, or hold it still for half a second to right-click.
Move two fingers together to scroll.
These gestures work over a direct connection and through a JetKVM.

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
