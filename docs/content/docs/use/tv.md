---
title: Stream to a TV
weight: 7
description: "Play the other computer's picture and sound on a TV, with AirPlay or Google Cast, or in the Moonlight app with less delay."
---

# Stream to a TV

A TV can play the other computer's picture and sound.
Choose the screen with the waves beside the latency in **Metrics**, or **View → Stream to a TV…** on a Mac.
There are two ways:

- **[Without an app on the TV](#without-an-app-on-the-tv),** on an Apple TV, a Chromecast, or a TV with Google TV or AirPlay built in
- **[With the Moonlight app](#with-the-moonlight-app),** which has less delay

> [!NOTE]
> On a real TV, only the Moonlight app of an Apple TV has been tried, with its PIN and a test clip.
> Nobody has played the viewer's own picture on a TV yet, or used AirPlay or Google Cast with one.

With both ways:

- **Keep the viewer open,** as the picture passes through it.
  You can minimize it.
- **One TV plays at a time,** and the last one to start takes over.
- **The button has a color** while a TV plays, and <kbd>Stop</kbd> beside the TV ends it.
- **Your TV can still be off** when you open the list, as it appears there soon after you turn it on.
- **<kbd>Forget</kbd>** in the list unpairs all TVs.

## Without an app on the TV

1. Wait until the TV appears in the list.
2. Choose <kbd>Play</kbd> beside it.
3. If the TV shows a PIN, enter it below the list.

What to know:

- **The picture is late:** about a quarter of a second over AirPlay ([measured by the authors of tvpipe](https://github.com/romnn/jetkvm-desktop-rs/blob/main/adr/0024-tvs-without-an-app-through-tvpipe.md#consequences), the library behind this), and about 0.3 seconds with Google Cast.
- **These TVs take only H.264.**
  If the viewer gets H.265, it connects once more, which interrupts the picture for a moment and ends file transfers.
- **A TV with an AirPlay password** does not work.
  One with a PIN does.
- **With Google Cast,** [Chromium's test receiver](https://chromium.googlesource.com/openscreen) played 1080p at 60 pictures a second and 4K at 30, with the sound.

### A TV that insists on FairPlay

Some TVs may insist on Apple's FairPlay, which the releases do not have.
An Apple TV 4K with tvOS 27 played without it, when [tvpipe](https://github.com/mitsuhiko/tvpipe) was tried by itself.

You can [build the viewer]({{< ref "/docs/getting-started/install.md#build-from-source" >}}) with it, as LGPL code:

```sh
cargo install --locked --features fairplay \
  --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
```

## With the Moonlight app

The free [Moonlight](https://moonlight-stream.org) app is available for Apple TV, Google TV, and Fire TV devices that run Android.

1. Open the list of TVs in the viewer, and leave it open until the TV plays.
   Moonlight finds the viewer only while the list is open or a TV plays.
2. Install Moonlight on the TV, and open it on the same network.
3. Choose **jetkvm-desktop**, which appears by itself.
4. The first time, the TV shows a PIN.
   Enter it below the list.

What to know:

- **Set the size in Moonlight** to that of the picture or larger, with the same frame rate, H.265 (HEVC) for 4K, and stereo sound.
  The TV gets the picture as the viewer does, and an Android TV may refuse one that is larger than set there.
- **Moonlight controls nothing:** a remote or a gamepad does not reach the other computer.
- **Only TVs that you paired** can play it, and the picture and the sound are encrypted.

### When Moonlight does not find or pair

- **If the TV calls a correct PIN wrong,** pair again.
  Moonlight for Linux refused about one in seventeen, and the next try has a new one.
- **If the TV does not find the viewer,** the firewall of this computer may be in the way.
  It has to let these ports in: TCP 47984, 47989 and 48010, and UDP 5353 and 47998 to 48000.
- **[Sunshine](https://github.com/SunshineStream/Sunshine)** uses the same ports, so only one of the two can run on this computer.
  The list names a port that another program has.
