---
title: No sound through a JetKVM
weight: 2
description: "Why the sound of a JetKVM plays only on some outputs, which ones those are, and when to leave the sound out yourself."
---

# No sound through a JetKVM

The sound of a JetKVM plays only on some outputs of your computer.
When it does not play, the settings of the side window say why.

First, turn the audio on under **Audio & Camera** on the JetKVM's web page.

## Why it is careful

On the computer that the JetKVM is plugged into, a viewer could play into the JetKVM's sound card, and hear itself, louder each time.
So the sound of a JetKVM plays only on outputs that cannot be a JetKVM.

This does not concern [a direct connection]({{< ref "/docs/direct" >}}), which plays on any output.

## Which outputs play

| Output of your computer | Plays |
|---|---|
| Built-in speakers, a sound card, HDMI or DisplayPort | yes |
| USB speakers, headsets and sound cards | yes, unless it may be a JetKVM's |
| Bluetooth, AirPlay, virtual and network outputs | no |
| A USB headset on Windows whose name has "Intel® Smart Sound" in it | no |
| Sound that is not on PCI or USB on Linux, as on many ARM boards | no |

After you choose another output, connect again.

If a JetKVM seems to be plugged into your computer by USB, there is no sound.
Unplug it, and connect again.

## When to leave the sound out

The viewer cannot notice these cases, so use `--no-audio` there:

- **You send its sound elsewhere** inside the sound server, for example with `pw-link`.
- **It runs in a virtual machine** whose host plays the sound into the JetKVM.
- **The JetKVM is plugged into your computer, and its USB identity changed** after the connection started, or the system does not list it.

```sh
jetkvm-desktop --no-audio jetkvm
```
