---
title: Power and Wake-on-LAN
weight: 2
description: "Switch the other computer on and off through a JetKVM, with its ATX or DC extension or Wake-on-LAN, in the side window or from a script."
---

# Power and Wake-on-LAN

The **Power** tab of the side window switches the other computer on and off.
On macOS, the **Power** menu in the menu bar does too.
The JetKVM needs an extension for that, or a computer that takes Wake-on-LAN.

The settings of the JetKVM itself stay on its web page.
A [direct connection to Linux]({{< ref "/docs/use/power.md" >}}) has its own controls.

## What you can do

- **With the ATX extension:**
  - <kbd>Power</kbd> presses the power button.
    Depending on its state, the computer starts, goes to sleep or shuts down.
  - <kbd>Reset</kbd> presses the reset button.
  - <kbd>Force Off</kbd> holds the power button for 5 seconds.
    On some computers, this starts one that is off.
- **With the DC extension:** <kbd>Power On</kbd> and <kbd>Power Off</kbd> switch the supply.
- **With Wake-on-LAN** in the JetKVM's settings: <kbd>Wake</kbd> for each computer there.

Every action asks first, with <kbd>Cancel</kbd> chosen, so <kbd>Enter</kbd> cancels.
None has a keyboard shortcut.

Check the JetKVM address in the confirmation before you continue.
The viewer cannot tell which computer the JetKVM is wired to, even when you see a picture over a direct connection.

## What it says afterwards

- **_sent_** means that the JetKVM took the command, not that the computer did.
- **_outcome unknown_** means that the JetKVM did not answer.
  Look at the computer before you try again.
- **The state of the power** is what the JetKVM reports, which can be old.
  With Wake-on-LAN, there is none.
- **After a change in the JetKVM's settings,** connect again.

## From a terminal or a script

```sh
# Asks first
jetkvm-desktop machine power-button jetkvm

# Does not ask, for a script
jetkvm-desktop machine wake jetkvm --device nas --yes
```

The commands are `power-button`, `force-off`, `reset`, `dc-on`, `dc-off` and `wake`.
Each takes an address, or the name of a connection in [the settings file]({{< ref "/docs/settings/file.md" >}}).

- **Without a terminal,** they need `--yes`, and `wake` then needs `--device` too.
- **If the JetKVM has a password,** they take it from [a file]({{< ref "/docs/jetkvm/connect.md#without-typing-it" >}}), which a script needs, or ask for it in the terminal.
- **If this viewer has [a password of its own]({{< ref "/docs/direct/who-can-connect.md#a-password-for-the-viewer-itself" >}}),** they ask for that first, and no longer run unattended, not even with `--yes`.
- **They take the place of a window** that shows the same JetKVM, even if you then cancel.
