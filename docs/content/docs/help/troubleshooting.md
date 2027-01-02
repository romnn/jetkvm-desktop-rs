---
title: Troubleshooting
weight: 1
description: "What to do about what you see in the viewer: no connection, no picture, a broken or late picture, no input, no sound, a clipboard or a file that does not arrive."
---

# Troubleshooting

Find what you see, or what the viewer says.
**Settings** in [the side window]({{< ref "/docs/use/keyboard-and-mouse.md#the-side-window" >}}) also says why something does not work.

If you have a message from the log of OS Services, go to [the messages of a direct connection]({{< ref "/docs/help/direct-messages.md" >}}) or [those behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md" >}}).
The second page is also for a JetKVM that you use in a browser.

## The viewer does not connect

The viewer tries again by itself, after at most 10 seconds, except where it shows a button such as <kbd>Reconnect</kbd>, or where you have to change a file first.

### The computer is not in the list

Enter its name at the bottom of the window:

- **Directly over Tailscale,** that is its name there, such as `office`.
- **Directly at home,** the other computer has to [allow the local network]({{< ref "/docs/direct/local-network.md#if-the-other-computer-is-not-in-the-list" >}}) first.
- **Through a JetKVM,** it is the address at which its web page opens in a browser.

[The list]({{< ref "/docs/use/choose.md#the-list" >}}) says where the viewer looks.

### "The list cannot be read"

This is about the file with the computers that you paired, `paired.toml`, which the line below names.
Above a list with other computers, and when you start one by its name, the viewer says only that line, "Reading the paired computers in … failed", and why:

- **"Other users can get at it",** on Linux and a Mac, as after a copy.
  Then this is enough:

  ```sh
  chmod 600 ~/.local/share/jetkvm-desktop/paired.toml
  ```

- **"TOML parse error at line 1, column 13",** or anything else: the file is damaged.
  Delete it, and pair with your computers again.

Then start the viewer anew, as it reads the file only when it starts.
Until you do, a JetKVM and the computers whose `key` is in [your settings]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}) still work, from the list or by their name or address.

### "The addresses of office belong to desk and to couch"

The addresses in `direct` of this connection belong to two computers that you paired, and the viewer does not guess which one you mean.
Until `key` says so, neither of the two is in the list by itself.
Write [the `key`]({{< ref "/docs/direct/without-codes.md#the-keys" >}}) of the right one into the connection, and start the viewer anew.
A JetKVM in the same connection works meanwhile.

### "… is ambiguous"

The name or address matches more than one choice.
It may be an address that two connections in your settings have, or the address of a connection and the name of another computer that you paired.

The message says what starts each of them alone.
The exact name of a connection always means that connection, and where the message says that one has to be settled first, it says how.

With `--direct`, the viewer says "… does not belong to rack" when the address belongs to another connection, or to another computer than the one whose `key` the connection has.
It also says what starts each of the two.

"… is a computer, and --direct is for the computer beside a JetKVM" means that the first address is no JetKVM.
Give the JetKVM first, or leave out `--direct`.

### "Nothing called … was found"

This computer does not find [the name]({{< ref "/docs/use/choose.md#names" >}}):

- **Check the name,** which may be mistyped.
- **Check whether it is on.** In many home networks, a name is only found while the computer is on.
- **Check your own network,** without which this computer finds no name at all.
  For a name in your tailnet, Tailscale has to be connected on this computer.

The viewer goes on trying, and connects once it finds the name.
**Choose Another Computer** below the message opens [the list]({{< ref "/docs/use/choose.md#the-list" >}}) instead.

### "Neither a JetKVM nor OS Services answers"

Nothing at that address is a computer that the viewer can show.
With a port in the address, or with both addresses, it says "Failed to connect" instead.

- **Directly,** check that the other computer is on and awake.
  Someone must be signed in unless you [enabled access before sign-in on Linux]({{< ref "/docs/direct/sign-in-screen.md" >}}) or [on a Mac]({{< ref "/docs/direct/mac.md#before-you-sign-in" >}}).
  Then go on with [The viewer does not get through]({{< ref "/docs/help/direct-messages.md#the-viewer-does-not-get-through" >}}).
- **Through a JetKVM,** check that its web page opens in a browser on this computer.
- **With "No route to host" on a Mac,** the app that you started the viewer in may lack [the Local Network permission]({{< ref "/docs/jetkvm/connect.md#local-network-on-macos" >}}).

### "The connection setup stalled for 10s"

Mostly, a firewall is in the way, also with "Failed to connect: … deadline has elapsed":

- **On Windows,** look at the other computer whether its firewall asks about the program, and choose **Allow**.
  If it does not ask, [look at its rules]({{< ref "/docs/help/direct-messages.md#the-firewall-of-windows" >}}).
- **On another system,** go on with [The viewer does not get through]({{< ref "/docs/help/direct-messages.md#the-viewer-does-not-get-through" >}}).

### "laptop is connected to office"

Somebody else sees and controls that computer at the moment, or you do from another one.
**Take Over** connects you and disconnects `laptop`, and **Cancel** leaves everything as it is.

### "laptop took over"

The user of `laptop` was asked, and wanted the computer.
**Take Back** connects again, and asks first if somebody is still connected.

### "Another viewer took over"

Another viewer or a browser connected to the JetKVM, and the last one wins there.
**Take Back** takes the computer back without a question.

### "OS Services on the computer is version …"

The two programs have different major versions.
[Update]({{< ref "/docs/run/update.md#versions" >}}) the one that the message names, and press <kbd>Reconnect</kbd>.

### "aes256-gcm needs OS Services newer than 1.0.0 there"

The connection ended while its encryption was being set up, and you chose [this one]({{< ref "/docs/settings/reference.md#encryption" >}}) with `cipher` or `--cipher`.
The viewer cannot tell whether that is why, so look at [the version of OS Services]({{< ref "/docs/run/update.md#versions" >}}) on the other computer:

- **1.0.0** does not have it.
  [Update it]({{< ref "/docs/run/update.md#os-services" >}}), and the viewer connects by itself.
  Or choose another encryption, and start the viewer anew: the default is secure as well.
- **A newer one** has it, and something else ended the connection, such as the network.

### "No OS Services answers there"

The address after `--direct`, or `direct` in [the settings file]({{< ref "/docs/settings/file.md" >}}), is that of a JetKVM or of something else.
It has to be that of the computer itself, such as `office`.

### "A computer with OS Services answers there, not a JetKVM"

In the settings file, `address` is only for a JetKVM.
Write the address of the computer as `direct` instead.

### "Enter the viewer's password"

Somebody set [a password for the viewer]({{< ref "/docs/direct/who-can-connect.md#a-password-for-the-viewer-itself" >}}) on this computer.
It is not the one that another computer asks for.

- **"The password did not open the key":** type it once more.
  If it is certainly right, the key file is damaged, and only a backup of it helps.
  Nobody can recover a password that you forgot, but you can [start over]({{< ref "/docs/direct/who-can-connect.md#a-password-for-the-viewer-itself" >}}).
- **"This key asks for more memory than the viewer allows":** another program encrypted the file, or a newer version of the viewer, or it is damaged.
  Keep it until you know which.
  Use the newer version, or decrypt the file with [age](https://age-encryption.org) and set the password with `jetkvm-desktop --set-password`.
- **"The viewer on this computer has a password, which this command asks for on a terminal":** the command cannot run unattended while there is one.

### "The key of this viewer in … does not work"

The viewer does not start with such a file, not even for a JetKVM, and never replaces it.

- **"Other users can get at it":** as the message says, `chmod 600` ends that.
  Whoever read the key meanwhile can act as this viewer, so consider a new one.
- **"It is a link to a file that is not there":** put that file back, or delete the link for a new key.
- **"It is damaged" or "not a private key":** put the file back from a backup.
  Without one, [start over]({{< ref "/docs/direct/who-can-connect.md#a-password-for-the-viewer-itself" >}}) as with a forgotten password.
- **Another reason,** such as that there was no key yet and the disk is full, comes from the system.
  Where no key could be made, the viewer starts all the same, and connects only to a JetKVM.

### "… is a link, and a password would change nothing where it leads"

`--set-password` and `--remove-password` change only a file that is itself in [the viewer's folder]({{< ref "/docs/direct/who-can-connect.md#keys-and-files" >}}).
Otherwise the key would stay unencrypted at the other place.
Move the file there in place of the link, and run the command again.

### "Enter the password of office"

The owner of `office` set [a password for viewers]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}).
It is not the one for signing in there, unless they chose the same.

- **"Wrong password":** type it once more.
  If you forgot it, set a new one on `office`.
- **"Too many wrong passwords":** `office` checks the next one only after a while.
  The viewer says how long, and then tries the password that you typed last.
  To type another one instead, press **Cancel** and then <kbd>Enter Password</kbd>.

### "The computer requires a password" and "The password did not work"

The viewer connected by itself, as after a restart of the other computer, and does not have [the password for viewers]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}), or somebody has changed it since you entered it.
Press <kbd>Enter Password</kbd>.
With a JetKVM, that button is in the side window, in **Settings**, beside **Direct**.

A command under `jetkvm-desktop machine` says this when a script runs it, as it asks only in a terminal.

### "This computer asks for a password. Update jetkvm-desktop to connect"

This viewer is too old for a computer with a password for viewers.
[Update it]({{< ref "/docs/run/update.md" >}}).

### The password of a JetKVM is refused

- **"Wrong password"** under **Enter the JetKVM's password** is about the one of its web page, not that of the other computer.
- **"The password file did not work"** means that the JetKVM refused what [the file]({{< ref "/docs/jetkvm/connect.md#without-typing-it" >}}) says.
  Correct it, and start the viewer again.
- **"Reading the password in … failed"** says why the viewer could not use that file, such as that other users may read it.
- **"Too many failed attempts"** means that the JetKVM takes no password for a while.
  The viewer says for how many seconds, if the JetKVM does.

## The code and the pairing

[Who can connect]({{< ref "/docs/direct/who-can-connect.md#pair-a-viewer" >}}) has the command that shows a code on the other computer, for each system.

### "Enter the code from office"

This viewer and `office` do not know each other yet.
Show a code there, and type it here.
After **Cancel**, the viewer says **Not paired**, and <kbd>Pair</kbd> asks again.

### "office does not answer"

Look whether `office` is awake and in the same network, then enter the code again.
If it is no longer valid, the viewer says so, and you show another one there.

### "Not paired with office"

You see `office` through its JetKVM, as the viewer cannot connect directly before the two are paired.
[Use both ways]({{< ref "/docs/jetkvm/both.md" >}}) says how to pair them from the side window.

### "Wrong code"

Type it once more.
A code has three tries.

### "No code is valid now"

Show another one on the other computer.
A code is over:

- two minutes after it was shown
- after three tries
- as soon as it has let in one viewer
- when the computer shows another one

If new codes are over at once, somebody else in the network may be using up their tries.
[Write the keys into the settings]({{< ref "/docs/direct/without-codes.md" >}}) then, which needs no code.

### "The service for viewers does not run here"

The command `--pair` says this on the other computer.
[Start the service]({{< ref "/docs/run/start.md#restart" >}}) there, and run it again.

### "office does not know this viewer any more"

Somebody removed this viewer there, or deleted the list of viewers.
Show a code there, and type it here.

### "This may not be office"

The computer that answers has another key than the one that this viewer knows.
After **Cancel**, or while the picture comes through a JetKVM, it says "Something else may answer there", and <kbd>Reconnect</kbd> asks what to do.

- **If OS Services was set up anew there,** or [its key was deleted]({{< ref "/docs/direct/who-can-connect.md#a-viewer-that-you-no-longer-trust" >}}), this is expected.
  Choose **Pair Again**, and type a new code.
- **If another computer has the name or the address now,** choose **Cancel**, and look for the right one in the list.
- **If you know of no reason,** choose **Cancel**, and look at the other computer first.
  Somebody may answer in its place.

Where the key is in [your settings]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}), the viewer names the file instead of **Pair Again**.
Put the key there that [`--print-key`]({{< ref "/docs/direct/without-codes.md#the-keys" >}}) prints on the other computer.

### "The settings of OS Services on this computer have a mistake in line 4"

This is a sentence from the other computer, below the digits of the code or below **Disconnected**, and it is about the settings there.
Until somebody mends that line, [nobody from this file]({{< ref "/docs/settings/os-services.md#a-mistake-in-the-file" >}}) can connect.
A code still lets you in.

## There is no picture

### "No signal"

The other computer sends no video.
Press a key or move the mouse, which may wake its screen.
Through a JetKVM, also check the HDMI cable.

### "No picture"

The line below says why:

- **The computer is locked,** or Windows asks whether an app may make changes.
  Someone has to unlock it or answer [at that computer]({{< ref "/docs/direct/windows.md#what-does-not-work" >}}), or through a JetKVM.
  With [both ways]({{< ref "/docs/jetkvm/both.md" >}}), the viewer changes to the JetKVM.
- **Another user has the screen.**
  The picture comes back with your desktop.
- **"Choose a lower resolution on the computer":** the picture is larger than your graphics card can draw.
- **Anything else** has its fix in the messages [of a direct connection]({{< ref "/docs/help/direct-messages.md#what-the-log-says" >}}) or [behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md" >}}).

### "Waiting for a picture"

The viewer is connected, but no picture has come yet.
Over a direct connection, [the log of the other computer]({{< ref "/docs/help/direct-messages.md#what-the-log-says" >}}) says why.

## The picture is broken or late

### Broken, or the viewer ends by itself

Try it without [the graphics card's decoder]({{< ref "/docs/settings/picture.md#a-broken-decoder" >}}):

```sh
jetkvm-desktop --software-decoding office
```

### Late or jerky

**Metrics** in the side window says which part of the way is slow, and [Latency and metrics]({{< ref "/docs/use/metrics.md" >}}) what helps.

### Jagged, shimmering text

Choose [another scaling]({{< ref "/docs/settings/picture.md#scaling" >}}), such as `area`.

### The wrong monitor

[Several monitors]({{< ref "/docs/use/keyboard-and-mouse.md#several-monitors" >}}) says which one you see.

## The keyboard or the mouse does not work

- **"The computer takes no keyboard or mouse yet"** can mean that OS Services lacks a permission on [Linux]({{< ref "/docs/direct/linux.md" >}}) or [a Mac]({{< ref "/docs/direct/mac.md" >}}).
  On Windows, check whether [a program running as an administrator]({{< ref "/docs/direct/windows.md#programs-that-run-as-an-administrator" >}}) is in front.
- **"The mouse does not work on this display"** can mean the display is rotated under Wayland.
  At the [Linux sign-in screen]({{< ref "/docs/direct/sign-in-screen.md" >}}), use the keyboard if several displays are active.
- **One window on Windows takes nothing:** its program [runs as an administrator]({{< ref "/docs/direct/windows.md#what-does-not-work" >}}).
- **A shortcut stays on this computer:** [your own system takes it]({{< ref "/docs/use/keyboard-and-mouse.md#keyboard-and-mouse" >}}).
- **The wrong letters appear:** the viewer sends keys, so [the keyboard layout of the other computer]({{< ref "/docs/use/keyboard-and-mouse.md#keyboard-and-mouse" >}}) counts.

## There is no sound

- **A gray switch** can mean that the [viewer settings]({{< ref "/docs/settings/file.md#sound-and-microphone" >}}), `--no-audio` or OS Services on the other computer rules out sound.
  Check the line under **Stream** in the side window.
- **"The computer sends no audio"** can mean the other computer has no audio output connected.
  On a direct connection, sound can start when the output returns.
  On a JetKVM, turn the audio on under **Audio & Camera** on its web page.
- **"Through the JetKVM, you hear only what the computer plays to the JetKVM's sound card":** the direct connection is not in use, and the other computer may still play to the output of OS Services.
  Choose the JetKVM's sound card there, or [find out why the direct connection is missing]({{< ref "/docs/help/direct-messages.md#the-viewer-does-not-get-through" >}}).
- **"Audio is silent" or "Audio is off for this connection":** the message goes on with the reason.
  Sound and microphone stay off when the viewer shows this computer.
- **It plays on the wrong output:** choose the right one as the default of your system, and connect again.
- **It is only quiet:** [turn this computer up]({{< ref "/docs/use/sound-and-microphone.md#sound" >}}).

There is no microphone switch [on a direct connection to Windows]({{< ref "/docs/use/sound-and-microphone.md#directly-to-windows" >}}).
For other connections, see [where there is a switch]({{< ref "/docs/use/sound-and-microphone.md#where-there-is-a-switch" >}}).

## The clipboard or a file does not arrive

- **"Copied text not shared":** it is [too long]({{< ref "/docs/use/clipboard-and-files.md#long-and-formatted-text" >}}), or it did not come over.
  While [files are copied]({{< ref "/docs/use/clipboard-and-files.md#get-files-and-folders" >}}), nothing else does: click into the viewer and leave it again afterwards.
- **"Copied password not shared":** your password manager marked it as secret, and [a setting]({{< ref "/docs/use/clipboard-and-files.md#what-is-not-shared" >}}) allows you to paste it with the keyboard.
- **"Not pasted":** the viewer left a paste out that would have pasted [something older]({{< ref "/docs/use/clipboard-and-files.md#when-a-paste-is-left-out" >}}).
- **"The clipboard is not shared":** GNOME has no clipboard for programs without a window unless Xwayland is installed, [on either computer]({{< ref "/docs/use/clipboard-and-files.md#what-to-know" >}}).
- If **Paste here** is missing, check the [connection, versions and file permission]({{< ref "/docs/use/clipboard-and-files.md#get-files-and-folders" >}}).
- If **"Files not saved"** appears, look under **Settings → Files**. [Copy a smaller selection]({{< ref "/docs/use/clipboard-and-files.md#get-files-and-folders" >}}) without links and try again.
- **"File not sent":** **Files** in the settings of the side window says why.

Through a JetKVM, both need OS Services behind it.
**OS Services** in the settings says [how far that is]({{< ref "/docs/behind-jetkvm#turn-it-on" >}}).

## The settings

- **"Reading the settings in … failed":** the message shows the line, such as for a value that the viewer cannot read:

  ```text
  TOML parse error at line 1, column 11
    |
  1 | scaling = "sharp"
    |           ^^^^^^^
  unknown variant `sharp`, expected one of `bilinear`, `area`, `bicubic`, `lanczos`
  ```

  [All settings and options]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}) lists every key and its values.

- **A setting is ignored, or "this version does not know these settings and ignores them" in the log:** the viewer ignores any key that it does not know, such as one of a newer version or a mistyped one, and names it there.
  Version 1.0.0 does not start with such a key.

- **"Your changes are not saved in …":** the file is read-only, or something else keeps the viewer from writing it, as the message says.
  The settings count until you close the viewer.

## The TV

- **No TV appears, or a PIN is refused:** see [Moonlight]({{< ref "/docs/use/tv.md#when-moonlight-does-not-find-or-pair" >}}).
- **"The TV requires FairPlay, which this build does not have":** [build the viewer with it]({{< ref "/docs/use/tv.md#a-tv-that-insists-on-fairplay" >}}).

## Report a problem

Start the viewer in a terminal with its log:

```sh
RUST_LOG=info,jetkvm_desktop=debug jetkvm-desktop office
```

Then [open an issue](https://github.com/romnn/jetkvm-desktop-rs/issues) with what you did, what you saw, the output of `jetkvm-desktop --version`, and the log.
For a direct connection, [the log of the other computer]({{< ref "/docs/run/logs.md" >}}) helps too.
A log can name your computers and their addresses, so remove what you do not want to publish.
