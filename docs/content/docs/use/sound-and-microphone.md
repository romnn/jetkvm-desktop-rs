---
title: Sound and microphone
weight: 4
description: "Hear what the other computer plays, and let programs there hear you, directly or through a JetKVM."
---

# Sound and microphone

In **Metrics**, click the microphone or speaker beside the latency to turn it on or off.
A slash means off.
A faint button without a slash means you cannot switch it.

To rule out sound or your microphone for one connection or all of them, set [`allow-sound` or `allow-microphone`]({{< ref "/docs/settings/file.md#sound-and-microphone" >}}) to `false`.

A gray switch in **Settings** stays off.
The line below the switches tells you whether the viewer or [OS Services on the other computer]({{< ref "/docs/settings/os-services.md#allow-sound" >}}) rules it out.
It also says when sound is silent because the viewer could not set up audio conversion for the output.
OS Services newer than 1.0.0 reports these settings on a direct connection.
At the other computer's sign-in screen, both stay off.

## Sound

The viewer plays what the other computer plays, on the default output of this computer.
Through a JetKVM it plays about 12 dB quieter than there, so you may have to turn this computer up.

- **To mute it,** click the speaker in **Metrics** or switch off **Audio** in **Settings**.
  You can mute the viewer before the other computer starts sending sound.
- **To leave out the sound and the microphone,** start the viewer with `--no-audio`.
- **It stays on the output that was the default** when the connection started.
  After you choose another default, connect again.

### Directly

You hear the other computer in stereo, as loud as it is there and on any output.
When the viewer shows this computer, it plays nothing, as it would hear itself again and again.
Through a JetKVM, that is so whenever a JetKVM is plugged into this computer, also when you look at another one.
Its own microphone is never sent.

On supported computers, the other computer's sound and microphone belong to the viewer while it is connected directly, as far as the connection carries them.
The other computer gets them back when the direct connection ends, when you choose the JetKVM, or four seconds after the last word from the viewer.

- **On Linux,** select [the two devices that OS Services creates in PipeWire](#directly-to-linux).
  Without them, you hear the sound and the speakers stay on.
- **On a Mac,** it takes macOS 15 or later and [permission to record system audio]({{< ref "/docs/direct/mac.md#set-it-up" >}}).
- **Everywhere else,** including Windows and Linux without PipeWire, the speakers stay on because the system cannot reliably turn them back on after a crash.
- **OS Services** must be newer than 1.0.0.
  With 1.0.0, you hear the sound and the speakers stay on.

**Muting the viewer** does not turn the other computer's speakers back on.
On Linux with the two devices, choose the speakers as the output there to play on them.

> [!WARNING]
> Even with the viewer muted, people at the other computer may hear a private call.
> Its speakers can stay on or come back on if capture or the connection fails.

#### What you hear

- **On Linux,** you hear what goes to the default output there.
  With the two devices, that is the output **jetkvm-desktop**.
  A program set to another output bypasses it.
  It keeps playing there and you do not hear it.

  If a program goes silent when you disconnect, restart playback in that program.

  When the speakers stay on, the sound follows a change of default output after a moment.
  Turning that computer's volume down or muting it can then change what you hear too, depending on its sound card.
- **On Windows,** it is what goes to the default output there, and the sound follows when another one becomes that.
  It includes the programs of other users who are signed in too.
  Once one of them uses the screen, the sound ends about a second later.
- **On a Mac,** you hear what other programs play while your desktop has the screen.
  When the speakers stay on, capturing the sound also needs a display.

It needs:

- **on Linux,** PipeWire or PulseAudio
- **on a Mac,** macOS 13 or newer

Without these, you see the screen without sound.

### Through a JetKVM

You hear what the computer plays into the JetKVM's USB sound card.
First, turn the audio on under **Audio & Camera** on the JetKVM's web page.

It is speech quality, G.722 at 16 kHz, so music sounds dull.
If the JetKVM is attached to this computer by USB, sound and microphone stay off so this computer does not hear itself.

## Microphone

Turn on the microphone in **Metrics** or **Settings** to let programs on the other computer hear you.
On a Mac you can also choose **View → Microphone**.
A check mark means it is on.
Turning it on opens **Controls** if it was closed.

- **It is off at first** in every connection, even after a reconnect or when the JetKVM takes over.
  It never turns itself on.
- **While it is on,** the microphone in **Metrics** is red.
  The viewer says it only for a few seconds, as it goes on and off.
- **To turn it off,** click the microphone again or close the side window.
  The viewer stops sending your voice immediately and shows **Turning off** in **Settings** until the recording ends.
  The microphone stays red until then.

> [!WARNING]
> A call that stays open after you disconnect can hear the other computer’s microphone.
> Mute or end the call before you leave if the room needs to stay private.

### Where there is a switch

- **Directly to Linux or a Mac:** yes.
  On [Linux with PipeWire](#directly-to-linux), select the devices that OS Services creates.
  On [a Mac](#directly-to-a-mac), install the microphone driver once.
  If something is missing, the settings say what to do.
  If the microphone stops working for five seconds, OS Services newer than 1.0.0 tells the viewer.
  The viewer then stops recording and says why.
  On Linux, older versions keep trying to restore the microphone while the viewer keeps recording.
- **Through a JetKVM:** yes, once its USB microphone is on.
  Turn that on under **Audio & Camera** on the JetKVM's web page.
  Until then, the switch is gray and the settings say that the USB microphone is off.
  Nobody has tried this with a real JetKVM yet.

### Directly to Linux

With PipeWire, OS Services creates an output and a microphone, both called **jetkvm-desktop**.
[Start OS Services]({{< ref "/docs/run/start.md" >}}), then choose **jetkvm-desktop**
as both output and microphone in the other computer’s sound settings.

- **While a viewer is connected directly,** its audio goes to the viewer and programs hear the viewer’s microphone, or silence while it is off.
- **When the viewer disconnects,** sound returns to the speakers and even an open call hears the room again.

> [!NOTE]
> This was tested with PipeWire 0.3.65, 1.0.5 and 1.6.2, but not with real speakers and microphones yet.

To use different speakers or a different microphone behind the virtual devices,
[name them in the OS Services settings]({{< ref "/docs/settings/os-services.md#audio" >}})
and restart OS Services. If the desktop switches to another device when you plug in headphones,
select **jetkvm-desktop** again.

With PulseAudio alone, the viewer hears the other computer, its speakers stay on,
and its programs cannot hear the viewer’s microphone.

### Directly to a Mac

Run this once on the Mac, for all its users, with [the full path]({{< ref "/docs/run/start.md#where-the-program-is" >}}) unless you installed it with Homebrew.
It takes an administrator, and the sound of the Mac can stop for a moment:

```sh
sudo ipkvm-os-services --install-microphone
```

Then choose the microphone **jetkvm-desktop** in the program there.
It stays in the list and is silent while nobody speaks.

> [!NOTE]
> Nobody has tried this on a Mac of their own yet.
> It is not known whether macOS loads the driver there, as Apple has not signed it.
> If it does not, [say so](https://github.com/romnn/os-services/issues), and do not turn off any protection of the Mac for it.

- **Other users of the Mac** who are signed in may hear you through it too.
- **After an update of the service,** the driver stays.
  If the viewer says that it is of another version, run the command again.
- **To remove it,** run `sudo ipkvm-os-services --uninstall-microphone`.

### Directly to Windows

Programs on Windows cannot hear your microphone over a direct connection, and you still hear what the computer plays.

### Which microphone it records

The viewer records the default microphone of this computer, and stays with that one until you turn it off.
It stays off when the viewer shows this computer, and on Linux it refuses a source that repeats what this computer plays.

Your system has to allow it too:

- **On a Mac,** the system asks once whether the viewer may use the microphone.
  If you started the viewer in a terminal, it asks for the terminal.
- **On Windows 11,** **Let desktop apps access your microphone** has to be on under **Settings → Privacy & security → Microphone**.
  On Windows 10 from version 1903 on, it is **Allow desktop apps to access your microphone** under **Settings → Privacy → Microphone**.

In a call on speakers, the program there that makes the call cancels the echo, as it does on any computer.
