# Sound and microphone

## Sound

The viewer plays what the other computer plays, on the default output of your computer.
It plays about 12 dB quieter than there, so you may have to turn your computer up.
**Audio** in the settings mutes it, and `--no-audio` leaves out the sound and the microphone.

- **Directly,** you hear it in stereo, on any output.
  On Linux and Windows, it is what goes to the default output there.
  On a Mac with macOS 13 or newer, it is what all programs play.
- **Through a JetKVM,** you hear what the computer plays into the JetKVM's USB sound card.
  Turn audio on first in the JetKVM's web interface, under **Audio & Camera**.
  It is speech quality, G.722 at 16 kHz, so music sounds dull.

It stays on the output that was the default when the connection started.
After you choose another default, connect again.

### Why a JetKVM may stay silent

On the computer that the JetKVM is plugged into, a viewer could play into the JetKVM's sound card,
and hear itself, louder each time.
So the sound of a JetKVM plays only on outputs that cannot be a JetKVM.
When it does not play, the settings say why.

| Output of your computer | Plays |
|---|---|
| Built-in speakers, a sound card, HDMI or DisplayPort | yes |
| USB speakers, headsets and sound cards | yes, unless it may be a JetKVM's |
| Bluetooth, AirPlay, virtual and network outputs | no |
| Intel Smart Sound on Windows | no |
| Sound that is not on PCI or USB on Linux, as on many ARM boards | no |

If a JetKVM seems to be plugged into your computer by USB, there is no sound.
Unplug it, and connect again.

The viewer cannot notice these cases, so use `--no-audio` there:

- **You send its sound elsewhere** inside the sound server, for example with `pw-link`.
- **It runs in a virtual machine** whose host plays the sound into the JetKVM.
- **The JetKVM is plugged into your computer, and its USB identity changed** after the connection
  started, or the system does not list it.

## Microphone

Turn on **Microphone** in the settings, and programs on the other computer hear you, as in a call.

- **It is off at first** in every connection, even after a reconnect or when the JetKVM takes over.
  It never turns itself on.
- **While it is on,** the side window says **Microphone on** under **Metrics**.
  The viewer says it only for a few seconds, as it goes on and off.
- **To turn it off,** use the switch, or close the side window.

Whether there is a switch depends on the connection:

- **Directly to Linux:** yes.
  Choose the microphone **jetkvm-desktop** in the program there.
  [The guide of OS Services](https://github.com/romnn/os-services/blob/main/docs/direct-details.md#microphone)
  says what that computer needs.
- **Directly to a Mac or Windows:** no, because only an installed driver can add a microphone there.
- **Through a JetKVM:** yes, once its USB microphone is on.
  Turn that on in the JetKVM's web interface, under **Audio & Camera**.
  Until then, the settings say **Off in the JetKVM**.
  Nobody has tried this with a real JetKVM yet.

A program there that goes on recording after you turn it off can get that computer's own microphone.
So mute the call itself if you must not be heard.

The viewer records the default microphone of your computer, and stays with that one until you turn
it off.
It refuses:

- a USB microphone that may be a JetKVM's, which would send your voice in circles
- one that it cannot identify.
  On some Windows laptops, that is a USB headset, because Intel's driver does not say what it is.
- on Linux, a source that repeats what your computer plays

On a Mac, the system asks once whether the app may use the microphone.
If you started the viewer in a terminal, it asks for the terminal.

Echo from speakers into a microphone in the same room is not removed.
