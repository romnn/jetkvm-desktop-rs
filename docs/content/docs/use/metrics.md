---
title: Latency and metrics
weight: 5
description: "What each number in the side window means, when it turns red, what helps when one is, and how to see the temperature and load of a JetKVM."
---

# Latency and metrics

**Metrics** in the side window says how late the picture is, and why.
The graphs show the last 30 seconds, and red means that something is wrong.

## The latency

The large number is the **end-to-end latency:** the time that a picture takes from the screen of the other computer to your window.
It is the sum of three parts, which the bar and the graph below show in three colors:

- **Encode:** from the screen of the other computer to the network, with waiting, converting and encoding.
- **Network:** from there to a whole picture on your computer.
  It is half of the round trip, and the time from the first packet of a picture to the last.
- **Decode:** from there to your window, with waiting, decoding and drawing.

The large number is that of the last few seconds.
The bar has the average (**avg**) of each part over the last 30 seconds, so its numbers can add up to another one.
The longer a part of the bar, the larger its share.
The time that your monitor takes to show the picture is in none of them.

Both are of the pictures that you see now.
When the picture begins to come from elsewhere, as from HDMI instead of OS Services or over the other connection, and when it comes back after the screen was off, they start anew and the graph has a gap.
They show nothing until a new picture has arrived.

Through a JetKVM, the time that it takes to pass a picture on is in none of them either, and **+ JetKVM** stands beside the number.

### When the encode time is unknown

The large number is then only called **Latency**, with **+ encode** beside it, and is the sum of the other two parts.
The bar has a **?** in the place of the missing one.
That is so in two cases:

- **OS Services does not say the time,** and the section with the name of the computer says so.
  Version 1.0.0 never does, so [update it]({{< ref "/docs/run/update.md" >}}).
  A later one leaves the time out when it does not know it.
- **The JetKVM captures the picture from HDMI,** and encodes it by itself without saying how long that takes.

Below it, one line says whether all is well:

| It says | When | Go on with |
|---|---|---|
| **Normal** | the latency is up to 50 ms, which is good | |
| **Slow encoder** | it is over 50 ms, mostly because of the encode part | [the other computer](#when-the-other-computer-is-slow) |
| **Slow network** | it is over 50 ms, mostly because of the network part | [the network](#when-the-network-is-slow) |
| **Slow decoder** | it is over 50 ms, mostly because of the decode part | [your computer](#when-your-computer-is-slow) |
| **High JetKVM temperature** | the JetKVM is over 78 °C | [the JetKVM](#when-the-jetkvm-is-busy) |

Up to 100 ms, one can still work, and the latency turns nothing red.
Over 100 ms, the mouse is hard to use: the line turns red, and so does that part in the bar, in the graph and in the drawing.
Each of these comes after three seconds, and goes once the latency is 15% below the limit, so nothing flickers.

On the right are two more:

- **Where the picture comes from,** with its size: `4K direct`, `4K via OS Services` for one that OS Services captures and the JetKVM passes on, or `4K via HDMI`.
  While the JetKVM changes from one to the other, it says `4K via JetKVM`.
- **The pictures a second,** such as `60 of 60 fps`: those that your window showed, of those that the other computer's picture has.

## The way of the picture

Below the latency, a small drawing shows the way that the picture takes now, from the other computer on the left to yours on the right:

- **The thick line** is the way in use.
  Through a JetKVM, that stands in the middle, with **HDMI** or **USB** on the cable from the computer: HDMI when the JetKVM captures the picture, and USB when OS Services on the computer does.
  While the JetKVM changes from one to the other, the cable has no name.
  Where you know only the address of the JetKVM, that is below it, and the computer is called **Computer**.
- **A thin line** with **JetKVM standby** is the way that takes over when the direct one fails.
  **JetKVM offline** did not answer, and **JetKVM not ready** has another problem, which **Settings** names.
- **The yellow device** encodes the picture, and the purple one decodes it, as in the bar below.
- **Gray** is cut off, such as a JetKVM with **JetKVM offline**, or a computer whose screen is off.
- **Red** is in trouble, such as the line while the latency is over 100 ms because of the network.

The name on the line says which network it is:

| Name | What it is |
|---|---|
| **Local network** | your computer is in the same network |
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

**The name of the other computer,** while OS Services captures the picture there:

| Number | What it is | Red over |
|---|---|---|
| Encode | the encode part of the latency | 100 ms of latency, if this part is the slow one |

**Network:**

| Number | What it is | Red over |
|---|---|---|
| Bitrate | how much video arrives | |
| Round trip | to the other side and back | |
| Jitter | how unevenly the packets arrive | 5 ms |
| Loss | the share of packets that got lost | 1% |

**This computer,** or **This Mac:**

| Number | What it is | Red over |
|---|---|---|
| Decode | the decode part of the latency | 100 ms of latency, if this part is the slow one |
| CPU | the share of all your processor cores that the viewer takes | 50% |
| Dropped | pictures that arrived and were never shown | 1 a second |

**JetKVM,** which is there only with one, and needs [a broker](#numbers-of-the-jetkvm):

| Number | What it is | Red over |
|---|---|---|
| Load | how busy its processor was in the last minute | 100% |
| Temperature | of the JetKVM itself | 78 °C |
| Memory | the share that is in use | 90% |

## When the other computer is slow

- **Look at which encoder it uses.**
  [The log]({{< ref "/docs/run/logs.md" >}}) of OS Services there names it in the line that starts with `direct: capturing`.
  With `openh264`, the processor encodes, which takes long on a large screen.
  [Encoders]({{< ref "/docs/getting-started/encoders.md" >}}) says which graphics cards can do it.
- **Choose a lower resolution there.**
  Every picture then has fewer pixels to convert and encode.

## When the network is slow

- **From far away,** a long round trip is normal, and nothing on your computer makes it shorter.
- **Over Tailscale,** look at whether [the drawing](#the-way-of-the-picture) says **Tailscale · relay**, which is slower than a way straight to the other side.
- **On a Mac, with a JetKVM in the same local network,** the video may go through a VPN although it need not.
  **Network** then says so, and [a permission]({{< ref "/docs/jetkvm/connect.md#local-network-on-macos" >}}) can help.
- **Through a JetKVM that is far away,** a [lower rate]({{< ref "/docs/settings/picture.md#a-lower-rate-for-a-slow-path" >}}) can keep the picture and your input from falling behind.

## When your computer is slow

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

1. Turn on MQTT in the JetKVM's settings, with a broker that your computer reaches too.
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

This writes the stream's rates, latency and losses into a corner of the picture, with more of them than the side window has:

```sh
jetkvm-desktop --hud office
```
