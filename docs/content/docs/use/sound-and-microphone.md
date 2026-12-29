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

The viewer plays what the other computer plays, on the default output of your computer.
It plays about 12 dB quieter than there, so you may have to turn your computer up.

- **To mute it,** click the speaker in **Metrics** or switch off **Audio** in **Settings**.
  You can mute the viewer before the other computer starts sending sound.
- **To leave out the sound and the microphone,** start the viewer with `--no-audio`.
- **It stays on the output that was the default** when the connection started.
  After you choose another default, connect again.

### Directly

You hear the other computer in stereo, on any output.
Its own microphone is never sent.

On supported computers, the viewer takes over sound as soon as the direct connection comes into use.
The other computer keeps its audio devices while the direct connection stands by.
It gets them back when you switch to the JetKVM, leave, or the viewer stops renewing its claim for four seconds.
If OS Services reports that the speakers are still on, **Settings** says so.
Versions of OS Services that use playback reports take over the speakers when the viewer starts playing and give them back if the viewer loses its output.

- **On Linux,** silencing the speakers requires PipeWire and WirePlumber 0.5 or later.
- **On a Mac,** it takes macOS 15 or later and [permission to record system audio]({{< ref "/docs/direct/mac.md#set-it-up" >}}).
- **Everywhere else,** including Windows and Linux with PulseAudio, the speakers stay on because the system cannot reliably turn them back on after a crash.
- **Both the viewer and OS Services** must be newer than 1.0.0.
  With an older version of either, you hear the sound and the speakers stay on.

**Muting the viewer** does not turn the other computer's speakers back on.
To keep both outputs on, set [`keep-speakers-on = true`]({{< ref "/docs/settings/os-services.md#keep-speakers-on" >}}) on the other computer.

> [!WARNING]
> Even with the viewer muted, people at the other computer may hear a private call.
> Its speakers can stay on or come back on if capture, playback or the connection fails.

#### What you hear

- **On Linux,** you hear what goes to the default output there.
  While the speakers are silent, you receive the sound at full volume and an output named **jetkvm-desktop** appears in the sound settings there.
  A program set to a particular output bypasses that switch.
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

- **on Linux,** PipeWire with its PulseAudio server, which nearly all desktops have, or PulseAudio
- **on a Mac,** macOS 13 or newer

Without these, you see the screen without sound.

### Through a JetKVM

You hear what the computer plays into the JetKVM's USB sound card.
First, turn the audio on under **Audio & Camera** on the JetKVM's web page.

It is speech quality, G.722 at 16 kHz, so music sounds dull.
It does not play on every output of your computer: if you hear nothing, see [No sound through a JetKVM]({{< ref "/docs/help/jetkvm-sound.md" >}}).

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
> On Linux, a program that goes on recording after you turn it off can get that computer's own microphone.
> So mute the call itself if you must not be heard.

Which microphone a program gets then is up to the sound server there, which also remembers the one that you chose for a program.
On a Mac, the program hears silence instead, and on Windows too, after what is still on its way through VB-CABLE, about 150 ms.

### Where there is a switch

- **Directly to Linux, a Mac or Windows:** yes.
  [Linux](#directly-to-linux) needs nothing more on most desktops.
  [A Mac](#directly-to-a-mac) and [Windows](#directly-to-windows) need a driver, which you install once.
  If something is missing, the settings say what to do.
  If the microphone stops working for five seconds, OS Services newer than 1.0.0 tells the viewer.
  The viewer then stops recording and says why.
  On Linux, older versions keep trying to restore the microphone while the viewer keeps recording.
- **Through a JetKVM:** yes, once its USB microphone is on.
  Turn that on under **Audio & Camera** on the JetKVM's web page.
  Until then, the switch is gray and the settings say that the USB microphone is off.
  Nobody has tried this with a real JetKVM yet.

### Directly to Linux

Choose the microphone **jetkvm-desktop** in the program there.
It is in the list only while your microphone is on.

The other computer needs PipeWire 1.0 with its PulseAudio server, or PulseAudio 16.
Older ones have not been tried.

A program hears you about 70 ms late with PipeWire and 50 ms late with PulseAudio, besides the time that your microphone and the network take.
If the network varies a lot, it is later than that.
Once the network is even again, the voice catches up within seconds.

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

Programs hear you through [VB-CABLE](https://vb-audio.com/Cable/), a driver from VB-Audio, which is not a part of OS Services.
It is free for private use, and its maker asks for a donation.
At work, it needs [a licence](https://vb-audio.com/Services/licensing.htm).

1. On the other computer, download VB-CABLE, unpack all of it, and run `VBCABLE_Setup_x64.exe` as an administrator.
2. Restart Windows.
3. Under **Settings → System → Sound**, choose your speakers as the output again.
   The setup can have made **CABLE Input** the output, and then programs hear everything that the computer plays, also while no viewer is connected.
   Until you change that, your microphone does not turn on, and it turns off if you choose the cable while you speak.
4. Choose the microphone **CABLE Output** in the program there.
   It stays in the list and is silent while nobody speaks and nothing else plays into the cable.

To remove VB-CABLE, run its setup again.

### Which microphone it records

The viewer records the default microphone of your computer, and stays with that one until you turn it off.
It refuses:

- a USB microphone that may be a JetKVM's, which would send your voice in circles
- one that it cannot identify.
  On some Windows laptops, Intel Smart Sound reports the controller alone and Windows cannot identify the USB headset behind it.
- on Linux, a source that repeats what your computer plays

Your system has to allow it too:

- **On a Mac,** the system asks once whether the app may use the microphone.
  If you started the viewer in a terminal, it asks for the terminal.
- **On Windows 11,** **Let desktop apps access your microphone** has to be on under **Settings → Privacy & security → Microphone**.
  On Windows 10 from version 1903 on, it is **Allow desktop apps to access your microphone** under **Settings → Privacy → Microphone**.

When the viewer plays through local or Bluetooth speakers and records from a local or Bluetooth microphone, it cancels the echo of its own sound from your voice.
A virtual input or output can already belong to an echo canceller, so the viewer leaves that processing to your system.
