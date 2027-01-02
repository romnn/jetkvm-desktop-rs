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
> Two real TVs have been tried: an LG TV over AirPlay, and an Apple TV in its Moonlight app, there only with a test clip.
> Nobody has used Google Cast with a real TV yet.

With both ways:

- **Keep the viewer open,** as the picture passes through it.
  You can minimize it.
- **One TV plays at a time,** and the last one to start takes over.
- **The button has a color** while a TV plays, and <kbd>Stop</kbd> beside the TV ends it.
- **<kbd>Forget</kbd>** in the list unpairs all TVs.

## Without an app on the TV

1. Wait until the TV appears in the list.
   You can turn it on now, as the viewer keeps looking for TVs.
2. Choose <kbd>Play</kbd> beside it.
3. If the TV shows a PIN, enter it above the list.

What to know:

- **The picture is late,** together with its sound: some tenths of a second, less on an Apple TV than on others.
- **This computer is silent while the TV plays.**
  Turn **Mute this computer** off in the list of the TVs to hear the sound on both.
- **If the sound does not match the picture,** [tell the viewer by how much](#sound-that-does-not-match-the-picture).
- **After a hiccup of the connection,** some sound may be missing, as the TV goes on with what is new.
- **These TVs take only H.264.**
  If the viewer gets H.265, it connects once more, which interrupts the picture for a moment and ends file transfers.
- **A TV with an AirPlay password** does not work.
  One with a PIN does.
- **With Google Cast,** [Chromium's test receiver](https://chromium.googlesource.com/openscreen) played 1080p at 60 pictures a second and 4K at 30, with the sound.

### Sound that does not match the picture

Some TVs play the sound later than the picture that it belongs to, such as an LG TV by more than a third of a second.
The viewer has a test that finds out by how much, for a TV that plays [without an app](#without-an-app-on-the-tv):

1. Play on the TV.
2. Press the TV button in the side window again, and **Start** beside **Sound calibration**.
   The TV flashes and beeps every two seconds.
3. Press **−** or **+** until each beep comes with its flash.
4. Press **Save**, which puts the number into [your settings file]({{< ref "/docs/settings/file.md" >}}).
   **Copy** has the lines for it instead, for a file that you keep with a dotfile manager.
5. Press **End**, which brings the stream back.

In the settings file it looks like this, under the name that the TV has in the list:

```toml {title="~/.config/jetkvm-desktop/config.toml"}
[tvs."Living Room"]
sound-lag = 370 # milliseconds
```

The viewer then shows the picture on this TV as much later.
A negative number is for a TV that plays the sound too early.

#### Measure it with a phone

A video of the TV says the number without listening, and more exactly:

1. **Set your phone to 60 pictures a second.**
   It also works with 30, only less exactly.
   - iPhone: **Settings** > **Camera** > **Record Video** > **1080p HD at 60 fps**.
   - Android: in the settings of the camera app, often under **Video** or **Resolution**, choose 1080p (FHD) with 60 fps.
2. **Start the test** as above, and leave − and + alone while you film.
   The TV also shows QR codes, which say the time of the test.
3. **Film for 20 seconds.**
   - Have the whole TV in the picture, as large as it fits.
   - Hold the phone still, or lean it against something.
   - Stay close enough to hear the beeps well, and keep the room quiet.
   - Leave some light on, as a phone blurs in the dark.
   - Use the normal video mode, without slow motion and without zoom.
4. **Copy the video to this computer,** best with a cable, AirDrop or a cloud folder.
   A messenger makes it smaller and often cuts it to 30 pictures a second, which still works.
5. **Have the viewer read it:**

```sh
jetkvm-desktop measure-tv ~/Downloads/video.mp4
```

It prints the number, and how far apart the beeps lie.
Two videos of the same TV can differ by 10 ms, which nobody hears.

It reads the videos of iPhones and Android phones, old ones included, and needs nothing else installed.
The downloads and the Homebrew cask have this command.
A viewer that you [build yourself]({{< ref "/docs/getting-started/install.md#build-from-source" >}}) has it with `--features calibration`, which makes it about 10 MB larger.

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
   Enter it above the list.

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
