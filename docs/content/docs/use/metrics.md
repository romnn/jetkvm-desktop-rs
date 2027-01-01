---
title: Latency and metrics
weight: 5
description: "What each number in the side window means, when it turns red, what helps when one is, and how to see the temperature and load of a JetKVM."
---

# Latency and metrics

**Metrics** in the side window says how late the picture is, and why.
The graphs show the last 30 seconds.
Red marks trouble in the measurements.
A red [microphone]({{< ref "/docs/use/sound-and-microphone.md#microphone" >}}) means the viewer may be recording.

## The latency

The large number is the **end-to-end latency:** the time from a change on the screen of the other computer to the picture that shows it, finished on this one.
It is the sum of three parts, which the bar and the graph below show in three colors:

- **Encode:** from the change to the encoded picture, with waiting, copying, converting and encoding.
- **Network:** from there to the whole picture on this computer, with waiting for a connection that is too slow for the video.
- **Decode:** from there to the finished picture, with waiting, decoding, scaling and everything else that the graphics card draws.

The large number averages the last three readings, or as many as the viewer has so far.
The line below it uses the same readings.
The bar has the average (**avg**) of each part over the last 30 seconds, so its numbers can add up to another one.
The longer a part of the bar, the larger its share.

The number and the bar are of the pictures that you see now.
When the picture begins to come from elsewhere, as from HDMI instead of OS Services or over the other connection, and when it comes back after the screen was off or the window was hidden, they start anew and the graph has a gap.

Each change counts once, when its picture is first drawn here.
A screen that stands still is sent again and again, but these pictures say nothing new, so the numbers and the graph stay at the last change.
Until something changes there for the first time after you connect, there is no latency to show.
This needs a direct connection or a JetKVM with an OS Services newer than 1.1.0 on the other computer. With an older one, every picture counts, and the latency of a screen that changes little is too low.

### What the latency leaves out

The viewer cannot measure these, so add them for what you feel:

| What | How much |
|---|---|
| Your desktop, which puts the windows together before they show, except in full screen where it lets the viewer draw alone | about 8 to 25 ms at 60 Hz |
| Your monitor: waiting for its next refresh, and then changing its pixels | about 5 to 25 ms at 60 Hz, less with a faster one |
| Your keys and mouse on their way, and the program there that answers them | half of the round trip, and what the program needs |
| The refresh of a computer with Wayland and an NVIDIA card, whose screen OS Services reads at its own pace | up to 17 ms |

The time in the network is an estimate, as the two computers share no clock: a free way counts as half of the shortest round trip, and a picture that took longer counts as much longer.
Where the way there and the way back differ, it is wrong by half of the difference.

The viewer needs both a picture and a round trip to show the latency.

When the other computer or the JetKVM reports that it has no picture, **No signal** or **No picture** appears in red.
While the viewer connects or waits for the first picture, the headline keeps its usual color.

Through a JetKVM, the time that it takes to pass a picture on is in none of them either, and **+ JetKVM** stands beside the number.

### When the encode time is unknown

The large number is then only called **Latency**, with **+ encode** beside it, and is the sum of the other two parts.
The bar shows **?** if any reading in its own 30 seconds lacks the encode time.
That is so in two cases:

- **OS Services does not say the time,** and the section with the name of the computer says so.
  Version 1.0.0 never does, so [update it]({{< ref "/docs/run/update.md" >}}).
  A later one leaves the time out when it does not know it.
- **The JetKVM captures the picture from HDMI,** and encodes it by itself without saying how long that takes.

### When latency turns red

The viewer measures latency once a second.
Until it has a measurement, the line below the number stays blank unless the JetKVM is too hot.

- After **three readings in a row over 50 ms**, the line names the slow part.
  It goes back to **Normal** when the last three readings average **42.5 ms or less**.
- After **three readings in a row over 100 ms**, the line turns red, along with that part in the bar, graph and drawing.
  Red clears when the last three readings average **85 ms or less**.
  A connection that improves from 130 ms to 90 ms therefore stays red.

The viewer compares each part's average with its usual time on a local network and names the part with the largest excess.
When two parts are close, it keeps the previous name.

For example, suppose three readings in a row each show 25 ms to encode, 20 ms on the network and 9 ms to decode.
Encoding takes 11 ms longer than usual and the network takes 16 ms longer, so the line says **Slow network**.

If any of the three readings lacks an encode time, the viewer leaves encoding out of all three totals and compares only network and decode times.

| It says | When | Go on with |
|---|---|---|
| **Normal** | the latency is good | |
| **Slow encoder** | capturing and encoding add the most delay | [the other computer](#when-the-other-computer-is-slow) |
| **Slow network** | the network adds the most delay | [the network](#when-the-network-is-slow) |
| **Slow decoder** | decoding and drawing add the most delay | [this computer](#when-this-computer-is-slow) |
| **High JetKVM temperature** | three viewer samples in a row over [78 °C](#each-number) | [the JetKVM](#when-the-jetkvm-is-busy) |

### To the right of the latency

- **Where the picture comes from,** with its size: `4K direct`, `4K via OS Services` for one that OS Services captures and the JetKVM passes on, or `4K via HDMI`.
  While the JetKVM changes from one to the other, it says `4K via JetKVM`.
- **The pictures a second,** such as `60 of 60 fps`: those that your window showed, of those that the other computer's screen has.
  Over a direct connection, OS Services can send more than 60 pictures a second when you ask for a higher [frame rate]({{< ref "/docs/settings/picture.md#on-a-direct-connection" >}}).
  A still screen sends fewer pictures, so the first number can be lower even when both displays are fast.
  The second number is missing, as in `60 fps`, for a screen that changes its refresh rate by itself, such as one with ProMotion, and over a direct connection to version 1.0.0 of OS Services.
  Under X11 with a graphics card of NVIDIA, it is the rate that is set, also while G-SYNC changes it.

## The way of the picture

Below the latency, a small drawing shows the way that the picture takes now, from the other computer on the left to yours on the right:

- **The thick line** is the way in use.
  Through a JetKVM, that stands in the middle, with **HDMI** or **USB** on the cable from the computer: HDMI when the JetKVM captures the picture, and USB when OS Services on the computer does.
  While the JetKVM changes from one to the other, the cable has no name.
  Where you know only the address of the JetKVM, that is below it, and the computer is called **Computer**.
- **A thin line** with **JetKVM standby** is the way that takes over when the direct one fails.
  **JetKVM offline** did not answer, and **JetKVM not ready** has another problem, which **Settings** names.
- **Yellow** marks the computer or JetKVM encoding the picture, and purple marks this computer decoding it, as in the bar below.
- **Gray** is cut off, such as a JetKVM with **JetKVM offline**, or a computer whose screen is off.
- **Red** means trouble.
  The network line is red while [**Slow network** is red](#when-latency-turns-red).

The name on the line says which network it is:

| Name | What it is |
|---|---|
| **Local network** | this computer is in the same network |
| **Tailscale · local** | Tailscale, straight through the local network |
| **Tailscale · internet** | Tailscale, straight through the internet |
| **Tailscale · relay** | Tailscale through a relay, as it found no way straight there, which is [slower](#when-the-network-is-slow) |
| **Tailscale** | Tailscale, which does not say which way it takes |
| **Network** | another one, such as a VPN |
| none | not known yet, or Tailscale does not answer |

A TV that plays the picture is at the right end.

## Each number

Click a number to see its graph.
Encode and decode have no limit of their own, as [the whole latency](#the-latency) decides, and a long round trip is normal from far away.

The viewer samples **Jitter**, **Loss** and **Temperature** once a second.
Each turns red after three samples in a row over its limit.
The JetKVM reports every 15 seconds, so one temperature report can count for all three samples.
Red clears when the last three samples average 15% or more below the limit.
That means 4.25 ms or less for jitter, 0.85% or less for loss and 66.3 °C or less for temperature.

**The name of the other computer,** while OS Services captures the picture there:

| Number | What it is | When red |
|---|---|---|
| Encode | the encode part of the latency | while [**Slow encoder** is red](#when-latency-turns-red) |
| CPU | the share of all its processor cores in use by all programs | over 90% |

**CPU** appears only over a direct connection to OS Services newer than 1.0.0.
It is missing when OS Services cannot measure the whole computer, as on Windows with more than one processor group.
A reading expires three seconds after the viewer asks for it, including the time the answer spends on the network.
Without a fresh reading the number disappears and the graph has a gap.

**Network:**

| Number | What it is | Red over |
|---|---|---|
| Bitrate | how much video arrives | |
| Round trip | to the other side and back | |
| Jitter | how unevenly the packets arrive | 5 ms |
| Loss | the share of packets that got lost | 1% |

**This computer,** or **This Mac:**

| Number | What it is | When red |
|---|---|---|
| Decode | the decode part of the latency | while [**Slow decoder** is red](#when-latency-turns-red) |
| CPU | the share of all your processor cores that the viewer takes | over 50% |
| Dropped | pictures that arrived and were never shown | over 1 a second |

**JetKVM,** which is there only with one, and needs [a broker](#numbers-of-the-jetkvm):

| Number | What it is | Red over |
|---|---|---|
| Load | how busy its processor was in the last minute | 100% |
| Temperature | of the JetKVM itself | 78 °C |
| Memory | the share that is in use | 90% |

## When the other computer is slow

- **Look at its CPU.**
  When that is red, its programs leave little for the picture, so close what you do not need there.
- **Look at which encoder it uses.**
  [The log]({{< ref "/docs/run/logs.md" >}}) of OS Services there names it in the line that starts with `direct: capturing`.
  With `openh264`, the processor encodes, which takes long on a large screen.
  [Encoders]({{< ref "/docs/getting-started/encoders.md" >}}) says which graphics cards can do it.
- **Choose a lower resolution there.**
  Every picture then has fewer pixels to convert and encode.

## When the network is slow

- **From far away,** a long round trip is normal, and nothing on this computer makes it shorter.
- **Over Tailscale,** look at whether [the drawing](#the-way-of-the-picture) says **Tailscale · relay**, which is slower than a way straight to the other side.
- **On a Mac, with a JetKVM in the same local network,** the video may go through a VPN although it need not.
  **Network** then says so, and [a permission]({{< ref "/docs/jetkvm/connect.md#local-network-on-macos" >}}) can help.
- **Through a JetKVM that is far away,** a [lower rate]({{< ref "/docs/settings/picture.md#through-a-jetkvm" >}}) can keep the picture and your input from falling behind.

## When this computer is slow

- **Look at the decoder** in **Settings**.
  When the processor decodes, [Picture quality]({{< ref "/docs/settings/picture.md#decoders" >}}) says what the graphics card needs to do it.
- **Without a graphics card that draws,** as in a virtual machine, the scalings `bicubic` and `lanczos` make each picture late.
  Choose [another one]({{< ref "/docs/settings/picture.md#scaling" >}}).

## When the JetKVM is busy

A JetKVM works less when it does not have to encode the picture itself:

- **[Connect directly]({{< ref "/docs/jetkvm/both.md" >}})** beside it.
  It pauses its own video while the direct connection is in use, if its firmware can do that.
- **[Use OS Services]({{< ref "/docs/behind-jetkvm" >}})** behind it, which captures and encodes the picture on the other computer.

## Numbers of the JetKVM

A JetKVM only tells its temperature, load and memory over MQTT, so they need a broker:

1. Turn on MQTT in the JetKVM's settings, with a broker that this computer reaches too.
2. Connect again.

The JetKVM reports every 15 seconds.

To read them from another address of the broker, or with a login, name it:

```sh
export JETKVM_MQTT_USERNAME=viewer
export JETKVM_MQTT_PASSWORD='the password'
jetkvm-desktop --mqtt-broker broker.example.com:1883 office
```

`JETKVM_MQTT_BROKER` and [`mqtt-broker`]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}) in your own settings file do the same.

- **The login goes only to a broker that you set in one of these ways,** never to the one from the JetKVM's settings.
- **MQTT over TLS is not supported,** so the login travels unencrypted.

## The numbers over the picture

This writes the stream's rates, latency and losses into a corner of the picture, with more of them than the side window has, and the versions of the viewer and of OS Services:

```sh
jetkvm-desktop --hud office
```
