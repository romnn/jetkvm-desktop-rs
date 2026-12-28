# Connect to a computer

[The README](../README.md#connect-directly) has the first steps of both ways.
This page has the details.

## The window that lists the computers

```bash
jetkvm-desktop
```

- **Connections** are those of your [settings file](settings.md).
  One is **Not reachable** when neither of its addresses answers.
- **Found** has what answered since the window opened:
  - JetKVMs on your local network, at port 80.
    In a large network, the viewer asks only the 254 addresses around its own.
  - JetKVMs and computers in your Tailscale network, at the ports 80 and 8080.
    For that, `tailscale status --json` has to work on your computer.
- **The field at the bottom** takes any other address, such as one in another network or with
  another port.
  The [log of OS Services](https://github.com/romnn/os-services/blob/main/docs/troubleshooting.md#logs)
  names that of its computer.

The viewer looks again every 30 seconds.
What you turn off stays under **Found**, and the next search marks it **Not reachable**.
What is in both networks is there twice.

With `JETKVM_ADDRESS` set, the viewer connects there and does not open this window.

## Addresses

```bash
# A JetKVM, at port 80
jetkvm-desktop 192.168.1.50

# A JetKVM, by the address of its web page
jetkvm-desktop http://jetkvm.local/

# A computer that runs OS Services, at its Tailscale address
jetkvm-desktop 100.64.0.7:8080

# The same, by its name in the Tailscale network
jetkvm-desktop office.example.ts.net:8080

# A connection in the settings file
jetkvm-desktop office
```

The viewer speaks plain HTTP only, which a JetKVM serves by default, and refuses an `https://`
address.

## Directly

The other computer runs [this fork of OS Services](https://github.com/romnn/os-services).
[Its guide](https://github.com/romnn/os-services/blob/main/docs/direct.md) has every step for that
computer.
The original OS Services takes no direct connections.

- **It asks for no password.**
  Tailscale decides
  [who can connect](https://github.com/romnn/os-services/blob/main/docs/direct.md#who-can-connect).
- **You have to be signed in there,** so there is no picture of the BIOS or right after a restart.
- **The keyboard and the mouse** need one more step on a Wayland desktop, and a permission on a Mac.
  Until then, the settings say how to allow them.
- **A screen that sleeps** has no picture.
  A key or a mouse move wakes it.
- **On Windows,** you cannot do everything.
  There is no picture of the lock screen, or while Windows asks whether an app may make changes, and
  programs that run as an administrator take no input.
  Do not lock the computer from the viewer: someone has to unlock it there, or through a JetKVM.
  [The guide of OS Services](https://github.com/romnn/os-services/blob/main/docs/direct.md#what-to-know-on-windows)
  says how to keep it from locking itself.

## Through a JetKVM

- **In your own network,** the viewer finds it by itself.
- **From another network,** put
  [the JetKVM into your Tailscale network](https://jetkvm.com/docs/networking/tailscale).
  The viewer does not use JetKVM Cloud.

## Directly, with a JetKVM beside it

```bash
jetkvm-desktop 192.168.1.50 --direct 100.64.0.7:8080
```

One of the two is in use at a time, and has the picture, the sound, your input, the clipboard and
files.
Unless you choose, that is the direct one whenever it works.

The JetKVM takes over:

- when the direct connection breaks, or nothing has come over it for two seconds
- as long as OS Services does not run there, as in the BIOS and before you sign in
- while Windows is locked or asks whether an app may make changes, or another user has the screen
- when OS Services has not taken your keyboard and mouse for two seconds
- when another viewer connects directly

In the last two cases, the direct connection waits until you press <kbd>Reconnect</kbd> in the
settings.
Otherwise it comes back by itself, such as one to two seconds after somebody unlocks Windows.
Each change cancels file transfers and turns the microphone off, and the viewer says briefly which
connection it is.

The JetKVM does not take over for a Windows program that runs as an administrator, which you see but
cannot use directly.
Choose **JetKVM** under **Preferred** for that.

**Settings** in the side window has the rest under **Connection**:

- **Preferred** chooses the JetKVM by hand.
  This lasts until you change it back or close the viewer.
- **Direct** and **JetKVM** say how each connection is doing, and what is wrong with it.

A JetKVM with a password is **Locked** there at first.
Until you enter the password, there is no power control, and the viewer asks for it when the JetKVM
takes over.
To enter it before that, choose **JetKVM** under **Preferred**, enter the password in the viewer,
and choose **Direct** again.
The JetKVM then stays logged in.

## Versions

A direct connection needs the same major version of both programs, the first of the three numbers:

```bash
# On your computer
jetkvm-desktop --version

# On the other computer
ipkvm-os-services --version
```

Otherwise the viewer says which of the two to update, such as:

```text
OS Services on the target is version 2.1.0 and this viewer is 1.0.3. Update the viewer.
```

With a JetKVM beside it, the viewer uses that meanwhile, and the settings have the message.
After you update OS Services, press <kbd>Reconnect</kbd>.

## The password of a JetKVM

The window asks for it, and logs in once.
The viewer keeps the login until you close it, and asks again when the JetKVM ends the login or
somebody logs in with a browser.

The password travels unencrypted, as it does from a browser over HTTP.
The picture, the sound and your input are encrypted.

## When somebody else connects

A JetKVM and OS Services each serve one viewer or browser at a time, and the last one to connect
wins.
Someone at the JetKVM still sees and controls the computer while you are connected directly.
The picture then stops, and <kbd>Reconnect</kbd> takes the computer back.
With both addresses, the viewer uses the other connection meanwhile.

## Local Network on macOS

macOS lets a program reach your local network only with a permission.
It belongs to the app that you start the viewer in, such as your terminal, under **System Settings →
Privacy & Security → Local Network**.

- **If connecting fails with "No route to host" in tmux,** start the viewer outside tmux.
  A tmux server that was started outside your terminal cannot get the permission.
- **If the picture is slow at the JetKVM's Tailscale address,** or one in another VPN, although you
  are in the same local network, the permission may be missing.
  The video then goes through the VPN, and **Metrics** in the side window says so.
  Allow the app, then connect again.
