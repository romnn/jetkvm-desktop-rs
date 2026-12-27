# What a JetKVM adds

The settings of the JetKVM itself stay in its web interface, except for the last one here.

## Power

The **Power** tab of the side window switches the other computer on and off.
On macOS, the **Machine** menu in the menu bar does too.
A JetKVM needs an extension for that, or a computer that takes Wake-on-LAN:

- **With the ATX extension:**
  - <kbd>Power</kbd> presses the power button.
    Depending on its state, the computer starts, goes to sleep or shuts down.
  - <kbd>Reset</kbd> presses the reset button.
  - <kbd>Force Off</kbd> holds the power button for 5 seconds.
    On some computers, this starts one that is off.
- **With the DC extension:** <kbd>Power On</kbd> and <kbd>Power Off</kbd> switch the supply.
- **With Wake-on-LAN** in the JetKVM's settings: <kbd>Wake</kbd> for each machine there.

Every action asks first, with <kbd>Cancel</kbd> chosen, so <kbd>Enter</kbd> cancels.
None has a keyboard shortcut.

- **_sent_** means that the JetKVM took the command, not that the computer did.
- **_outcome unknown_** means that the JetKVM did not answer.
  Look at the computer before you try again.
- **The state of the power** is what the JetKVM reports, which can be old.
  With Wake-on-LAN, there is none.
- **After a change in the JetKVM's settings,** connect again.

### From a terminal or a script

```bash
# Asks first
jetkvm-desktop machine power-button 192.168.1.50

# Does not ask, for a script
jetkvm-desktop machine wake 192.168.1.50 --device nas --yes
```

The commands are `power-button`, `force-off`, `reset`, `dc-on`, `dc-off` and `wake`.

- **Without a terminal,** they need `--yes`, and `wake` then needs `--device` too.
- **If the JetKVM has a password,** they ask for it in the terminal, so a script cannot use them.
- **They take the place of a window** that shows the same JetKVM, even if you then cancel.

## Temperature, load and memory

**Metrics** shows these of the JetKVM itself.
A JetKVM only tells them over MQTT, so they need a broker:

1. Turn on MQTT in the JetKVM's settings, with a broker that your computer reaches too.
2. Connect again.

The JetKVM reports every 15 seconds.

To read them from another address of the broker, or with a login, name it:

```bash
export JETKVM_MQTT_USERNAME=viewer
export JETKVM_MQTT_PASSWORD='the password'
jetkvm-desktop --mqtt-broker broker.example.com:1883 office
```

`JETKVM_MQTT_BROKER` and [`mqtt-broker`](settings.md) in your own settings file do the same.

- **The login goes only to a broker that you set in one of these ways,** never to the one from the
  JetKVM's settings.
- **MQTT over TLS is not supported,** so the login travels unencrypted.

## The rate of OS Services video

With [OS Services](https://github.com/jetkvm/os-services) on the other computer, a JetKVM can show
the picture that OS Services captures, instead of the one from HDMI.
**Target video** in the settings then sets the rate: **Automatic**, or 2.5 Mbit/s at 30 pictures a
second.

The lower one can keep the picture and your input from falling behind on a slow path, such as the
JetKVM's own Tailscale.
This is a setting of the JetKVM, so it stays until you change it, for its web interface too.
