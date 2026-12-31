---
title: Your own computers, without a code
description: "Write the keys of several computers of your own into the settings files, by hand or with a dotfile manager, so that nobody types a code: both files for three computers, how a new one joins, and a setting for one of them alone."
weight: 7
---

# Your own computers, without a code

A code pairs two computers by hand.
If you keep your settings in a dotfile manager or a script, write the public keys into them instead.
The files hold no secret, and each computer can connect as soon as it has them.

The example has three computers, `office`, `laptop` and `studio`, each of which sees and controls the others.
All three get the same two files.

## The keys

Install both programs on each computer, the viewer and [OS Services]({{< ref "/docs/direct" >}}).
Each has a key of its own, so there are two for each computer.

The viewer prints its public key with this:

```sh
jetkvm-desktop --print-key
```

OS Services prints its own:

{{< tabs group="other-computer" >}}
{{< tab name="linux" label="Linux" >}}

```sh
# With Homebrew
ipkvm-os-services --print-key

# With the AppImage
~/.local/share/ipkvm-os-services/app/AppRun --print-key
```

{{< /tab >}}
{{< tab name="windows" label="Windows" >}}

```powershell
& "$env:LOCALAPPDATA\IP-KVM OS Services\ipkvm-os-services.exe" --print-key
```

To keep the key in a variable of a script, add `| Out-String`.

{{< /tab >}}
{{< tab name="mac" label="Mac" >}}

```sh
ipkvm-os-services --print-key
```

{{< /tab >}}
{{< /tabs >}}

Neither program has to have run before.

A key is a text of 48 characters, which the files below shorten to `pair_u7Xc…`.

## The two files

The viewer's settings name the computers that it connects to:

```toml {title="~/.config/jetkvm-desktop/config.toml"}
# Each key is from `ipkvm-os-services --print-key` on that computer.
[connections.office]
direct = "office"
key = "pair_QHk2…"

[connections.laptop]
direct = "laptop"
key = "pair_9fLw…"

[connections.studio]
direct = "studio"
key = "pair_Tb0e…"
```

The settings of OS Services name the viewers that may connect:

```toml {title="~/.config/ipkvm-os-services/config.toml"}
# Each key is from `jetkvm-desktop --print-key` on that computer.
[viewers]
office = "pair_u7Xc…"
laptop = "pair_Zk3p…"
studio = "pair_m1Rv…"
```

On Windows, both are in `%APPDATA%` instead of `~/.config`.
If a script for PowerShell writes them, use `Set-Content -Encoding UTF8`: with `>`, Windows PowerShell writes UTF-16, which neither program reads.

A computer finds itself in both files too, which does no harm.

**If one of them has a JetKVM,** its block also gets the address of that as `address`, beside `direct` and `key` for the computer itself, to [use both ways]({{< ref "/docs/jetkvm/both.md" >}}).

## Start it

Start the service on each computer, as the page of [its system]({{< ref "/docs/direct" >}}) says.
It shows no code, as it knows its viewers already.
So bring the files first: without them, a script on Windows that has no console waits until somebody closes the window with the code.

On `laptop`, this now shows `office` at once:

```sh
jetkvm-desktop office
```

## Add a computer

1. Install both programs on it, and print its two keys.
2. Add its block to the viewer's settings, and its line to those of OS Services.
3. Bring the files to all computers, and start the service on the new one.

No service has to start again for this: each looks into its settings whenever a viewer comes.

## Take a computer out

Delete its block and its line, and bring the files to all computers.
If it is connected somewhere, it is disconnected about a second after the file has changed there.

If you no longer trust it, [give the others new keys]({{< ref "/docs/direct/who-can-connect.md#a-viewer-that-you-no-longer-trust" >}}) too.

## A setting for one computer alone

Only `studio` is to be reachable [from the local network]({{< ref "/docs/direct/local-network.md" >}}).
A dotfile manager writes that line only there, here [chezmoi](https://www.chezmoi.io) with a template:

```toml {title="dot_config/ipkvm-os-services/config.toml.tmpl"}
{{ if eq .chezmoi.hostname "studio" -}}
reachable-from-local-network = true

{{ end -}}
[viewers]
office = "pair_u7Xc…"
laptop = "pair_Zk3p…"
studio = "pair_m1Rv…"
```

- **The line stands above `[viewers]`,** as TOML counts everything below that to the viewers.
- **This one counts from the next start** of the service on `studio`, unlike the viewers.
- **The firewall of `studio`** has to [let viewers through]({{< ref "/docs/direct/local-network.md#set-it-up" >}}) too.

## What does not belong into the dotfiles

- **The file `key`** of each program.
  It is the private key, and copies of the same key share one identity.
- **The file `paired.toml`,** which the programs write themselves.

[Keys and files]({{< ref "/docs/direct/who-can-connect.md#keys-and-files" >}}) says where both are.
If a computer has [a password for viewers]({{< ref "/docs/direct/who-can-connect.md#ask-for-a-password-too" >}}), those from the settings need it too.
Codes go on working beside the files, for a computer that you do not manage this way.
