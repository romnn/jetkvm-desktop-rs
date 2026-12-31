---
title: Who can connect
description: "Only a viewer that you paired with the computer can connect: how to pair one, how to ask for a password too, how to lock the viewer itself with one, how to see and remove viewers, and what a stranger in the network can learn and disturb."
weight: 1
---

# Who can connect

Only a viewer that you paired with the other computer can see and control it.
That holds in every network, in Tailscale too, and no setting turns it off.

You pair the two once: the other computer shows a code, and you type it into the viewer.
From then on, they recognize each other.

> [!WARNING]
> A paired viewer can do nearly all that you can do at that computer.
> So pair only viewers of people whom you would let sit at it.

It can:

- see the screen, type and click
- hear the sound, and on Linux talk to programs
- read and replace text on the clipboard, and send files
- with `allow-file-copy`, [get the files and folders on the clipboard]({{< ref "/docs/use/clipboard-and-files.md#get-files-and-folders" >}}), including anything copied before the viewer connected
- with [`allow-terminal`]({{< ref "/docs/use/terminal.md" >}}), open a shell as you, also while the screen is locked, and on Linux [restart, put to sleep or shut down the computer]({{< ref "/docs/use/power.md" >}})

Nothing on the screen of the other computer tells that a viewer is connected.
The [log]({{< ref "/docs/run/logs.md" >}}) has each connection.

## Pair a viewer

1. On the other computer, show a code.
   The setup shows the first one by itself, and this command another one, also over SSH:

   {{< tabs group="other-computer" >}}
   {{< tab name="linux" label="Linux" >}}

   ```sh
   # With Homebrew
   ipkvm-os-services --pair

   # With the AppImage
   ~/.local/share/ipkvm-os-services/app/AppRun --pair
   ```

   {{< /tab >}}
   {{< tab name="windows" label="Windows" >}}

   ```powershell
   & "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" --pair
   ```

   {{< /tab >}}
   {{< tab name="mac" label="Mac" >}}

   ```sh
   ipkvm-os-services --pair
   ```

   {{< /tab >}}
   {{< /tabs >}}

   It prints a code of eight digits, such as `4821 5093`, which is valid for two minutes, three tries and one viewer.

2. On this computer, start `jetkvm-desktop`, choose the other computer under **Found**, and type the code.

The picture appears, and next time one click connects.

- **From a terminal or a script,** this pairs without a window:

  ```sh
  jetkvm-desktop machine pair office 48215093
  ```

  It prints `paired with office`, or else why not, such as `the code is wrong`.
  With the address of the computer in the place of the name, the code goes to that address alone.
  If the `key` of `office` is in [your settings]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}), it pairs only with the computer that has that key.

- **For several computers of your own,** you can write the keys into the settings, and [need no code]({{< ref "/docs/direct/without-codes.md" >}}).

## Ask for a password too

A paired viewer connects without a password, so whoever sits at your unlocked laptop can use it.
Two passwords can prevent that.
There is neither until you set it, and each works without the other:

| | [The password for viewers](#ask-for-a-password-too) | [The password of the viewer](#a-password-for-the-viewer-itself) |
|---|---|---|
| **You set it** | on the other computer, with `ipkvm-os-services --set-password` | on this computer, with `jetkvm-desktop --set-password` |
| **Who needs it** | every viewer that connects to that computer | whoever starts this viewer, for whichever computer |
| **It is asked for** | each time that you connect directly | once, when the viewer starts |

This is how to set the first, for which both computers need a version newer than 1.1.0.

1. [Update OS Services]({{< ref "/docs/run/update.md#for-a-direct-connection" >}}) on the other computer, and start it again.
   An older copy that still runs knows nothing of the password, and goes on to let viewers in without it.
   That also counts for the copy that shows the sign-in screen, [on Linux]({{< ref "/docs/direct/sign-in-screen.md" >}}) and [on a Mac]({{< ref "/docs/direct/mac.md#before-you-sign-in" >}}).

2. Set the password there.
   On Linux and a Mac, this also works over SSH.
   On Windows, run it on the desktop, as it opens a window of its own:

   {{< tabs group="other-computer" >}}
   {{< tab name="linux" label="Linux" >}}

   ```sh
   # With Homebrew
   ipkvm-os-services --set-password

   # With the AppImage
   ~/.local/share/ipkvm-os-services/app/AppRun --set-password
   ```

   {{< /tab >}}
   {{< tab name="windows" label="Windows" >}}

   ```powershell
   & "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" --set-password
   ```

   {{< /tab >}}
   {{< tab name="mac" label="Mac" >}}

   ```sh
   ipkvm-os-services --set-password
   ```

   {{< /tab >}}
   {{< /tabs >}}

   It asks for the password twice and shows nothing of what you type.
   Whoever is connected at that moment is disconnected about a second later.

- **To change it,** run the same command again.
- **To need none any more,** run it with `--remove-password` in place of `--set-password`.
- **If you forgot it,** set a new one in the same way.
  Nobody has to pair again.

### When the viewer asks

{{< window "password" "The viewer asks for the password of office, with the buttons Connect and Cancel" >}}

It asks each time that you connect, and keeps the password only in memory:

- **After a break in the network or a restart of OS Services,** it connects again without asking.
- **It asks again** after you closed the viewer, went to another computer or chose the JetKVM.
- **When it connects by itself** and has no password, it does not ask.
  It says that the computer requires a password, or that the one it remembers did not work, and asks when you press <kbd>Enter Password</kbd>.
- **After five wrong passwords,** the next one has to wait: 5 seconds at first, then twice as long each time, up to 5 minutes.
  The viewer says how long, and goes on by itself.

[A command in the terminal]({{< ref "/docs/use/terminal.md" >}}) asks there.

### What it protects

It protects everything over a direct connection: the picture, your input, the clipboard, files, the shell and the sign-in screen.

It does not protect:

- **A laptop that you leave with the viewer open.**
  The viewer remembers the password until you close it, and connects again with it by itself.
  So close the viewer or lock your screen when you leave.
- **A JetKVM at that computer,** which is another way in.
  [Give it a password of its own]({{< ref "/docs/jetkvm/connect.md#the-password" >}}).
- **The account on the other computer.**
  This password is only for viewers, and does not change the one for signing in there.

## A password for the viewer itself

This locks the viewer on this computer, whichever computer you use it for, a JetKVM included:

```sh
jetkvm-desktop --set-password
```

It asks for the password twice and shows nothing of what you type.
Nobody has to pair again.

{{< window "viewer-password" "The viewer asks for its own password, with the button Unlock" >}}

From then on, the viewer asks each time that it starts, before it looks for computers or connects to one.
It stays unlocked until you close it.
[The commands in the terminal]({{< ref "/docs/settings/reference.md#on-the-command-line" >}}), `jetkvm-desktop machine` and `--print-key`, ask there each time, so they no longer run unattended.

- **To change it,** run the same command again.
- **To need none any more,** run `jetkvm-desktop --remove-password`.
  Both ask for the present password first.
- **If you forgot it,** nobody can recover it.
  To start over:

  1. [Remove this viewer](#see-and-remove-viewers) from every computer that a code paired it with.
  2. Delete [the file `key`](#keys-and-files) on this computer.
     The viewer makes a new one at its next start.
  3. Pair again.
     Where a computer has the old public key [in its settings]({{< ref "/docs/direct/without-codes.md" >}}), put the new one in its place, which `jetkvm-desktop --print-key` prints, or delete the old one and pair by a code.

The password encrypts the private key of the viewer, so a copy of the file is of no use without it.
It does not protect:

- **A viewer that is open.**
  Whoever sits down at it can use it, so close it or lock your screen when you leave.
- **A copy of the key from before you set the password.**
  If you fear that there is one, start over as above.
- **A JetKVM, from another program.**
  Its web page still opens, and so does the file with [its password]({{< ref "/docs/jetkvm/connect.md#without-typing-it" >}}).
- **The names, addresses and public keys** of your computers, in the settings and in `paired.toml`.
- **Your account on this computer.**
  Whoever controls it can wait until you type the password.

A version up to 1.1.0 cannot read the encrypted key: it still connects to a JetKVM, and to no computer directly.

## See and remove viewers

On the other computer, this lists who can connect:

```console
$ ipkvm-os-services --list-viewers
studio  pair_u7Xc…  from the settings
laptop  pair_Zk3p…  by a code
```

- **`by a code`:** remove it with its name.

  ```sh
  ipkvm-os-services --forget-viewer laptop
  ```

- **`from the settings`:** delete its line in [the settings of OS Services]({{< ref "/docs/settings/os-services.md" >}}).

A viewer that is connected at that moment is disconnected about a second later.

On Windows and with the AppImage, write [the full path of the program]({{< ref "/docs/run/start.md#where-the-program-is" >}}) in place of `ipkvm-os-services`.
To keep the list in a variable of a script for PowerShell, add `| Out-String`.

**In the viewer,** the cross beside a computer under **Saved** forgets that computer.
The computer still knows the viewer then, so remove it there too.

### A viewer that you no longer trust

A laptop that was stolen is one, or a computer where somebody else used a paired viewer.

1. Remove it, as above, on every computer that knows it.

2. Give each of those computers a new key.
   Whoever could type there, or had a shell, can have copied the old one, and could pretend to be that computer.
   Delete the key and start the service again, which makes a new one.
   [The password for viewers](#ask-for-a-password-too) is deleted with it.
   If you had one, run `--set-password` in between, which then makes the key and the password together:

   {{< tabs group="other-computer" >}}
   {{< tab name="linux" label="Linux" >}}

   ```sh
   rm ~/.local/share/ipkvm-os-services/key
   systemctl --user restart ipkvm-os-services-direct
   ```

   {{< /tab >}}
   {{< tab name="windows" label="Windows" >}}

   ```powershell
   Remove-Item "$env:LOCALAPPDATA\ipkvm-os-services\key"
   & "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" `
     --install-service --serve
   ```

   {{< /tab >}}
   {{< tab name="mac" label="Mac" >}}

   ```sh
   rm ~/Library/Application\ Support/ipkvm-os-services/key
   ipkvm-os-services --install-service --serve
   ```

   {{< /tab >}}
   {{< /tabs >}}

3. Pair your other viewers with it again.
   Each says **This may not be office**, as the key is another one: choose **Pair Again**.
   Where the key stands in [the viewer's settings]({{< ref "/docs/settings/reference.md#in-the-settings-file" >}}), change it there.

What the viewer has seen or copied before stays with whoever has it, so change the passwords that were within its reach.

## Keys and files

Each of the two programs makes a key pair for itself when it first needs one, and uses it for nothing else.
Neither touches your SSH keys.

- **The private key** proves who the program is, and stays in the file `key`.
  Whoever has a copy of it can act as that computer or viewer, so never copy it to another computer: each makes its own.
  [A password for the viewer itself](#a-password-for-the-viewer-itself) encrypts that of the viewer.
  That of OS Services also has what checks [the password for viewers](#ask-for-a-password-too), and not the password itself.
- **The public key** is a text such as `pair_u7Xc…`, and no secret.
  `--print-key` prints it, in both programs.

Each has a folder of its own, which only you can open:

| System | `jetkvm-desktop`, on this computer | OS Services, on the other one |
| --- | --- | --- |
| Linux | `~/.local/share/jetkvm-desktop` | `~/.local/share/ipkvm-os-services` |
| Mac | `~/.local/share/jetkvm-desktop` | `~/Library/Application Support/ipkvm-os-services` |
| Windows | `%APPDATA%\jetkvm-desktop` | `%LOCALAPPDATA%\ipkvm-os-services` |

- **`key`** is the private key.
  With a password, that of the viewer is an [age](https://age-encryption.org) file.
- **`paired.toml`** has whom a code paired.
  Only the program writes it.
- **`code`,** only for OS Services, is the last code that it showed.

What you write yourself stands in the settings, [of the viewer]({{< ref "/docs/settings/file.md" >}}) and [of OS Services]({{< ref "/docs/settings/os-services.md" >}}), which no program changes for this.

## What a stranger can learn and disturb

A stranger is anybody who reaches the service and is not paired.
In Tailscale, that is every computer in your network, with all programs and containers on it.
If you turned on [`reachable-from-local-network`]({{< ref "/docs/direct/local-network.md" >}}), it is every device in the same home, office or hotel network too.

**They learn:**

- that OS Services runs there, and its version
- the name of the computer and its public key, by which they recognize it in another network
- whether a code is valid at the moment

They are not told which viewers are paired, or whether one is connected.

**They can disturb,** for as long as they keep trying:

- No other viewer in the same network gets through while they hold all connections that the service takes there at a time.
  Whoever is connected already stays.
- Nobody in any network can pair with a code while they use up its three tries.
  Viewers [in the settings]({{< ref "/docs/direct/without-codes.md" >}}) need no code.

**They cannot** see, hear or control anything, show a dialog on the computer, or leave anything there but lines in its log.

### What remains

- **Guessing** has 3 chances in 100 million, for each code that the computer shows.
- **Somebody who listens in the local network** gets the names, the public keys and the addresses, and can break a connection with forged packets.
  They still see, hear and control nothing, as the picture, the sound and your input are encrypted, and what they hear of a pairing does not help them to find the code.
  Over Tailscale, they can neither read nor forge anything, as it encrypts all of it.
- **Somebody between the two computers** can break a connection, or have the viewer show a wrong reason.
  That lets nobody in.
- **Every program that runs as you,** on either computer, can read the keys, and so can whoever uses your account.
- **Whoever has your unlocked laptop,** or a copy of the viewer's key, gets in as you do.
  [A password for viewers](#ask-for-a-password-too) prevents that, and so does [one for the viewer itself](#a-password-for-the-viewer-itself) if it is not open and the copy is no older.
- **A JetKVM at the other computer** is another way in.
  Whoever connects to that sees and controls the computer at the same time, so [give it a password]({{< ref "/docs/jetkvm/connect.md#the-password" >}}).

[ADR 38](https://github.com/romnn/jetkvm-desktop-rs/blob/main/adr/0038-each-side-knows-the-other-by-its-key.md) specifies how the two programs do this, and [ADR 90](https://github.com/romnn/jetkvm-desktop-rs/blob/main/adr/0090-a-password-besides-the-key.md) how they check the password for viewers.
[ADR 91](https://github.com/romnn/jetkvm-desktop-rs/blob/main/adr/0091-a-password-for-the-viewer.md) is about the password of the viewer.

## In which networks

- **Tailscale:** the service listens at port 8080 of the computer's address there, and needs no setting.
- **The local network:** only with [`reachable-from-local-network`]({{< ref "/docs/direct/local-network.md" >}}), and then in every network that the computer joins, but only for the computers in the same one.

It takes no connections from the same computer or from web pages.
With Tailscale's [userspace networking](https://tailscale.com/docs/concepts/userspace-networking), which has no network interface, it only waits.

### Allow fewer computers in Tailscale

This is a second lock, and keeps the strangers away too.
Tailscale's [access controls](https://tailscale.com/kb/1018/acls) decide which computers reach the service, and this rule allows only your own devices:

```json
{
  "grants": [
    { "src": ["autogroup:member"], "dst": ["autogroup:self"], "ip": ["8080"] }
  ]
}
```

Rules only add to each other, so two things belong into the same edit:

- **Remove the default rule, which allows everything.**
  This one has no effect until then.
- **Add rules for the other connections that you need,** such as SSH and a JetKVM, or you lock yourself out.

A device with a [tag](https://tailscale.com/kb/1068/tags) belongs to no user, so this rule leaves it out.
