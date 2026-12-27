# TV

A TV can play the other computer's picture and sound.
Turn on **Stream to a TV** in the settings of the side window, and choose one of the two ways below.

On a real TV, only the Moonlight app of an Apple TV has been tried, with its PIN and a test clip.
Nobody has played the viewer's own picture on a TV yet, or used AirPlay or Google Cast with one.

## Without an app on the TV

This is for an Apple TV, a Chromecast, or a TV with Google TV or AirPlay built in.

1. Wait until the TV appears in the settings.
2. Choose **Play** beside it.
3. If the TV shows a PIN, enter it in the settings.

- **The picture is late:** about a quarter of a second over AirPlay
  ([measured by the authors of tvpipe](../adr/0024-tvs-without-an-app-through-tvpipe.md#consequences),
  the library behind this), and about 0.3 seconds with Google Cast.
- **These TVs take only H.264.**
  If the viewer gets H.265, it connects once more, which interrupts the picture for a moment and
  ends file transfers.
- **A TV with an AirPlay password** does not work.
  One with a PIN does.
- **Some TVs may insist on Apple's FairPlay,** which the releases do not have.
  An Apple TV 4K with tvOS 27 played without it, when [tvpipe](https://github.com/mitsuhiko/tvpipe)
  was tried by itself.
  You can [build the viewer](install.md#build-from-source) with it, as LGPL code:

  ```bash
  cargo install --locked --features fairplay \
    --git https://github.com/romnn/jetkvm-desktop-rs jetkvm-desktop
  ```

- **With Google Cast,** [Chromium's test receiver](https://chromium.googlesource.com/openscreen)
  played 1080p at 60 pictures a second and 4K at 30, with the sound.

## With the Moonlight app

This has less delay.
The free [Moonlight](https://moonlight-stream.org) app is available for Apple TV, Google TV, and
Fire TV devices that run Android.

1. Install Moonlight on the TV, and open it on the same network.
2. Choose **JetKVM**, which appears by itself.
   This is the viewer, whichever way it is connected.
3. The first time, the TV shows a PIN.
   Enter it in the settings of the side window.

- **Set the size in Moonlight** to that of the picture or larger, with the same frame rate, H.265
  (HEVC) for 4K, and stereo sound.
  The TV gets the picture as the viewer does, and an Android TV may refuse one that is larger than
  set there.
- **If the TV calls a correct PIN wrong,** pair again.
  Moonlight for Linux refused about one in seventeen, and the next try has a new one.
- **If the TV does not find the viewer,** the firewall of your computer may be in the way.
  It has to let these ports in: TCP 47984, 47989 and 48010, and UDP 5353 and 47998 to 48000.
- **[Sunshine](https://github.com/SunshineStream/Sunshine)** uses the same ports, so only one of the
  two can run on your computer.
  The settings name a port that another program has.
- **Moonlight controls nothing:** a remote or a gamepad does not reach the other computer.
- **Only TVs that you paired** can play it, and the picture and the sound are encrypted.

## Both

- **Keep the viewer open,** as the picture passes through it.
  You can minimize it.
- **One TV plays at a time,** and the last one to start takes over.
- **<kbd>Forget</kbd>** in the settings unpairs all TVs.
