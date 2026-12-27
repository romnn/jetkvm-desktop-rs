# Settings

## The settings file

It is `~/.config/jetkvm-desktop/config.toml`, or `%APPDATA%\jetkvm-desktop\config.toml` on Windows.
Where `XDG_CONFIG_HOME` is set, it takes the place of `~/.config`, on macOS too.

```toml
# For every connection
scaling = "bicubic"
always-on-top = true

# For this one, which `jetkvm-desktop office` starts
[connections.office]
# A JetKVM
address = "192.168.1.50"

# The computer that it is plugged into, for a direct connection
direct = "100.64.0.7:8080"

# Only here
scaling = "bilinear"

# A computer without a JetKVM
[connections.laptop]
address = "100.64.0.8:8080"
```

| Setting | Default | What it does |
|---|---|---|
| `scaling` | `"bilinear"` | [how the picture is fitted to the window](#scaling) |
| `audio` | `true` | `false` starts muted |
| `always-on-top` | `false` | keeps the side window on top, but not under Wayland |
| `side-window` | `true` | opens the side window at the start |
| `tv` | `false` | lets [a TV](tv.md) play the stream |
| `share-clipboard-passwords` | `false` | also sends [what is marked as secret](use.md#clipboard) on your clipboard |
| `software-decoding` | `false` | decodes the video on the CPU |
| `cipher` | `"aes128-cm"` | the cipher to prefer for the stream |
| `mqtt-broker` | the JetKVM's | [`host[:port]` of the broker](jetkvm.md#temperature-load-and-memory) |

- **A name** has only letters, digits, `-` and `_`.
  It wins over a computer that has the same name in your network.
- **An address** finds its connection too: `jetkvm-desktop 192.168.1.50` starts with the settings of
  `office`.
- **The `machine` commands** take a name as well.

### Which setting counts

The first of these that has it:

1. The command line, and the environment variables below
2. The connection
3. The settings for every connection

### What the side window saves

It saves the sound, the scaling, the TV and always on top.
They are saved for the connection, or if that is not in the file, for every connection.
Everything else in the file stays as you wrote it.
A file that is read-only is not changed, and the settings say so.

### Another file

```bash
jetkvm-desktop -c work.toml office
```

Without `-c`, a `jetkvm-desktop.toml` in the folder that you start the viewer in comes before your
own file.
Only one file is read.

Do not put a password in the file.
A `jetkvm-desktop.toml` in a folder may be someone else's.
Unless you name it with `-c`, a broker in it does not get your MQTT login, and it cannot turn on
`share-clipboard-passwords`.

## Options

| Option | What it does |
|---|---|
| `-c`, `--config <FILE>` | reads the settings from this file |
| `--direct <ADDRESS>` | [connects directly too](connect.md#directly-with-a-jetkvm-beside-it) |
| `--scaling <SCALING>` | [fits the picture to the window](#scaling) in this way |
| `--no-audio` | leaves out the sound and the microphone |
| `--software-decoding` | decodes the video on the CPU, [around a broken decoder](install.md#linux) |
| `--cipher <CIPHER>` | prefers `aes128-cm`, `aes128-gcm` or `aes256-gcm` |
| `--mqtt-broker <HOST[:PORT]>` | [reads the JetKVM's temperature](jetkvm.md#temperature-load-and-memory) there |
| `--hud` | writes the stream's rates, latency and losses over the picture |

`jetkvm-desktop --help` has all of them, and `jetkvm-desktop machine --help` the commands for
[power](jetkvm.md#from-a-terminal-or-a-script) and [the terminal](use.md#terminal).

The default cipher takes the least of a JetKVM's processor:
[about 10% less](../adr/0014-str0m-and-dimpl-come-from-forks.md) for each megabit than `aes128-gcm`,
and 13% less than `aes256-gcm`.

## Environment variables

| Variable | What it does |
|---|---|
| `JETKVM_ADDRESS` | the address or the connection to start with |
| `JETKVM_MQTT_BROKER` | the same as `--mqtt-broker` |
| `JETKVM_MQTT_USERNAME`, `JETKVM_MQTT_PASSWORD` | the login for that broker |
| `RUST_LOG` | what the viewer logs in the terminal, such as `info,jetkvm_desktop=debug` |

## Scaling

This is how a picture is fitted to a window of another size, from the cheapest to the sharpest.
In a window much smaller than the picture, `area` is smoother than the default, and costs little
more.

| Algorithm | A 4K picture in a small window | GPU time at 1920x1080 |
|---|---|---|
| `bilinear` (default) | jagged, shimmering text | 0.04 ms |
| `area` | smooth, without a halo | 0.12 to 0.16 ms |
| `bicubic` | sharper, a faint halo along hard edges | 0.7 to 0.9 ms |
| `lanczos` | sharpest, a stronger halo | 1.8 to 2.3 ms |

The times are those of
[one NVIDIA RTX 5060 Ti](../adr/0012-scaling-in-the-one-video-pass.md#measurements).
Where the CPU draws the windows, `bicubic` and `lanczos` take so long that each picture is late.
