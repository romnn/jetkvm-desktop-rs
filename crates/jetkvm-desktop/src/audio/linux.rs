//! Audio output and the microphone on Linux, through the user's sound server over the PulseAudio
//! protocol, which PulseAudio and PipeWire both speak.
//!
//! The client speaks the protocol itself, so it links no audio library, and plays through
//! the sound server instead of taking the hardware from it.
//! JetKVM sound needs a local PCI card, a known board output or an identified USB device.
//! The stream is pinned to that sink and checked after it opens.
//! The sound server may run on another computer, behind a forwarded socket, so its card
//! numbers count only when the card's long name matches this computer's card of that number.
//! The kernel writes the bus address into that name, but for a card behind a driver on the platform bus, whose
//! name says which computer model it is in; one of the same model has the same card there.

use std::ffi::CStr;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{
    ChannelMap, PlaybackStreamParams, Props, RecordStreamParams, SampleFormat, SampleSpec,
    SinkFlags, SourceFlags,
};
use pulseaudio::{AsPlaybackSource as _, Client, PlaybackStream, RecordStream};
use socket2::{Domain, SockAddr, Socket, Type};

use super::microphone::{Input, Sink};
use super::playout::Feed;
use super::safety::{Descriptor, Endpoint, Hardware, SafeEndpoint, UsbIds, usb_id};

/// How long connecting to the sound server, and each request to it, may take.
const SERVER_TIMEOUT: Duration = Duration::from_secs(2);

/// How much audio the sound server buffers for the stream, beside the playback buffer.
const SERVER_BUFFER: Duration = Duration::from_millis(20);

/// How much the sound server asks for at least at a time.
const SERVER_REQUEST: Duration = Duration::from_millis(5);

/// The rate of the recording, which the sound server converts the microphone's to.
const RECORDING_RATE: u32 = 48_000;

/// How much of the recording the sound server hands over at a time, one packet of Opus.
const FRAGMENT: Duration = Duration::from_millis(10);

/// The microphone that OS Services on this computer adds for a viewer of it.
const VIEWERS_MICROPHONE: &CStr = c"jetkvm-desktop";

/// A sink, by its index on the sound server.
pub type EndpointKey = u32;

/// A source on the sound server, with the channels it has.
pub struct Source {
    index: u32,
    channels: u8,
    map: ChannelMap,
}

/// A playback stream, which plays until dropped.
pub struct Stream {
    #[expect(dead_code, reason = "dropping the stream ends it on the sound server")]
    stream: PlaybackStream,
}

/// A recording, which holds its microphone until dropped.
pub struct Recording {
    /// `None` once it was deleted.
    stream: Option<RecordStream>,
    #[expect(dead_code, reason = "the recording ends with the connection")]
    system: System,
}

impl Input for Recording {
    fn start(&self) -> eyre::Result<()> {
        let stream = self.stream.as_ref().ok_or_eyre("it was deleted")?;
        wait(stream.uncork())
    }
}

impl Drop for Recording {
    /// Waits until the sound server has let go of the microphone.
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take()
            && let Err(err) = wait(stream.delete())
        {
            tracing::debug!(reason = %format!("{err:#}"), "the recording ended by itself");
        }
    }
}

/// Lets the user decide whether the app may use a microphone, where the system asks for that.
#[expect(
    clippy::unused_async,
    reason = "every platform shares this signature, and macOS asks the user"
)]
pub async fn permission() -> eyre::Result<()> {
    Ok(())
}

/// A connection to the user's sound server, which the player keeps while it runs.
pub struct System {
    client: Client,
    /// The connection's socket, shared with the client's reactor thread.
    socket: UnixStream,
}

impl Drop for System {
    /// Shuts the socket down, which ends the client's reactor thread: it sleeps until the
    /// socket has an event, and then reads its end and stops.
    /// Dropping the client alone would leave it asleep for as long as the server stays
    /// quiet.
    fn drop(&mut self) {
        if let Err(err) = self.socket.shutdown(Shutdown::Both) {
            tracing::debug!(%err, "shutting the sound server connection down failed");
        }
    }
}

impl System {
    /// Connects to the user's sound server.
    pub fn connect() -> eyre::Result<Self> {
        let path = pulseaudio::socket_path_from_env()
            .ok_or_eyre("no PulseAudio or PipeWire sound server runs for this user")?;
        connect_to(&path)
    }

    /// Returns the default sink, with the sound hardware of this computer it plays on.
    pub fn default_output(&self) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
        let server = wait(self.client.server_info())?;
        // The server supplies a dummy sink when it has nowhere to play the sound.
        let Some(name) = server
            .default_sink_name
            .filter(|name| name.as_c_str() != c"auto_null")
        else {
            return Ok(None);
        };
        let sink = wait(self.client.sink_info_by_name(name))?;
        let name = sink
            .description
            .as_deref()
            .unwrap_or(&sink.name)
            .to_string_lossy()
            .into_owned();
        Ok(Some(Endpoint {
            key: sink.index,
            name,
            rate: sink.sample_spec.sample_rate,
            hardware: hardware(&sink.props, sink.flags.contains(SinkFlags::HARDWARE)),
        }))
    }

    /// Returns the default source, with the sound hardware of this computer it belongs to.
    ///
    /// # Errors
    ///
    /// Fails when that is no microphone of this computer's user: when it repeats an output, or
    /// what a viewer of this computer says.
    pub fn default_microphone(&self) -> eyre::Result<Option<Endpoint<Source>>> {
        let server = wait(self.client.server_info())?;
        let Some(name) = server.default_source_name else {
            return Ok(None);
        };
        let source = wait(self.client.source_info_by_name(name))?;
        let name = source.description.as_deref().unwrap_or(&source.name);
        let name = name.to_string_lossy().into_owned();
        eyre::ensure!(
            source.monitor_of_sink_index.is_none() && source.monitor_of_sink_name.is_none(),
            "this computer has no microphone but {name}, which repeats what it plays"
        );
        eyre::ensure!(
            source.name.as_c_str() != VIEWERS_MICROPHONE,
            "this computer has no microphone but the one of its own viewer"
        );
        Ok(Some(Endpoint {
            key: Source {
                index: source.index,
                channels: source.sample_spec.channels,
                map: source.channel_map,
            },
            name,
            rate: RECORDING_RATE,
            hardware: hardware(&source.props, source.flags.contains(SourceFlags::HARDWARE)),
        }))
    }

    /// Prepares to record the first channel of `microphone`, pinned to its source, into `sink`.
    ///
    /// # Errors
    ///
    /// Fails when the sound server took another source.
    pub fn record(
        self,
        microphone: &SafeEndpoint<Source>,
        mut sink: Sink,
    ) -> eyre::Result<Recording> {
        let Endpoint { key, rate, .. } = microphone.endpoint();
        let Source {
            index,
            channels,
            map,
        } = key;
        // The sound server would mix them, and what is on the others may be no voice.
        let frame = usize::from(*channels) * size_of::<f32>();
        let frames = u128::from(*rate) * FRAGMENT.as_millis() / 1000;
        let rate = *rate;
        let params = RecordStreamParams {
            sample_spec: SampleSpec {
                format: SampleFormat::Float32Le,
                channels: *channels,
                sample_rate: rate,
            },
            channel_map: *map,
            source_index: Some(*index),
            buffer_attr: BufferAttr {
                fragment_size: u32::try_from(usize::try_from(frames)? * frame)?,
                ..BufferAttr::default()
            },
            flags: StreamFlags {
                // Without it, the recording of a microphone that is unplugged can go on with the
                // monitor of an output.
                no_move: true,
                adjust_latency: true,
                start_corked: true,
                ..StreamFlags::default()
            },
            ..RecordStreamParams::default()
        };
        let write = move |bytes: &[u8]| {
            let first = |frame: &[u8]| frame.first_chunk().copied().map_or(0.0, f32::from_le_bytes);
            sink.write(rate, None, bytes.chunks_exact(frame).map(first));
        };
        let stream = wait(self.client.create_record_stream(params, write))?;
        let source = stream.sink();
        let recording = Recording {
            stream: Some(stream),
            system: self,
        };
        eyre::ensure!(
            source == *index,
            "the sound server records from source {source} instead of source {index}"
        );
        Ok(recording)
    }

    /// Plays `feed` on `endpoint`, pinned to its sink.
    ///
    /// # Errors
    ///
    /// Fails, closing the stream, when the sound server put it on another sink.
    pub fn open(
        &self,
        endpoint: &SafeEndpoint<EndpointKey>,
        mut feed: Feed,
    ) -> eyre::Result<Stream> {
        let Endpoint { key, rate, .. } = endpoint.endpoint();
        // Whole frames of 8 bytes, or the server could begin a request between left and right.
        let bytes = |duration: Duration| {
            u32::try_from(u128::from(*rate) * duration.as_millis() / 1000 * 8).unwrap_or(u32::MAX)
        };
        let params = PlaybackStreamParams {
            sample_spec: SampleSpec {
                format: SampleFormat::Float32Le,
                channels: 2,
                sample_rate: *rate,
            },
            channel_map: ChannelMap::stereo(),
            sink_index: Some(*key),
            buffer_attr: BufferAttr {
                target_length: bytes(SERVER_BUFFER),
                minimum_request_length: bytes(SERVER_REQUEST),
                ..BufferAttr::default()
            },
            flags: StreamFlags {
                // The stream may not follow a later default onto another output.
                no_move: true,
                fail_on_suspend: true,
                adjust_latency: true,
                ..StreamFlags::default()
            },
            ..PlaybackStreamParams::default()
        };
        // The sound server's reactor thread calls this for every request, which asks for
        // whole frames, and it must never return 0, which would end the stream.
        let source = move |buffer: &mut [u8]| {
            let (samples, rest) = buffer.as_chunks_mut::<4>();
            feed.fill(samples, 2, f32::to_le_bytes);
            rest.fill(0);
            buffer.len()
        };
        let stream = wait(
            self.client
                .create_playback_stream(params, source.as_playback_source()),
        )?;
        // Dropping the stream on the way out deletes it on the server.
        eyre::ensure!(
            stream.sink() == *key,
            "the sound server opened the stream on sink {} instead of sink {key}",
            stream.sink()
        );
        Ok(Stream { stream })
    }
}

/// Connects to the sound server at `path`, within [`SERVER_TIMEOUT`] for the connection and
/// for each step of the handshake.
fn connect_to(path: &Path) -> eyre::Result<System> {
    let reach = || format!("failed to reach the sound server at {}", path.display());
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None).wrap_err_with(reach)?;
    socket
        .connect_timeout(&SockAddr::unix(path)?, SERVER_TIMEOUT)
        .wrap_err_with(reach)?;
    let socket = UnixStream::from(socket);
    // The handshake blocks on the socket, so a stuck server must not hold it forever.
    socket.set_read_timeout(Some(SERVER_TIMEOUT))?;
    socket.set_write_timeout(Some(SERVER_TIMEOUT))?;
    let shared = socket.try_clone()?;
    let cookie = pulseaudio::cookie_path_from_env().and_then(|path| std::fs::read(path).ok());
    let client = Client::new_unix(c"jetkvm-desktop", socket, cookie)
        .wrap_err("the sound server refused the connection")?;
    Ok(System {
        client,
        socket: shared,
    })
}

/// Waits for a request to the sound server, for [`SERVER_TIMEOUT`] at most, on the runtime
/// the player's thread entered.
fn wait<T>(request: impl Future<Output = Result<T, pulseaudio::ClientError>>) -> eyre::Result<T> {
    tokio::runtime::Handle::try_current()
        .wrap_err("the audio thread runs outside the runtime")?
        .block_on(tokio::time::timeout(SERVER_TIMEOUT, request))
        .map_err(|_| eyre::eyre!("the sound server did not answer within {SERVER_TIMEOUT:?}"))?
        .wrap_err("the sound server refused the request")
}

/// Reads from the `properties` of a sink or a source which sound hardware of this computer it is, if
/// the sound server says that it `is_hardware`.
///
/// PipeWire says so of everything without `node.virtual`, also where its class names it virtual.
fn hardware(properties: &Props, is_hardware: bool) -> Hardware {
    let property = |key: &CStr| {
        properties
            .get_bytes(key)
            .and_then(|value| CStr::from_bytes_until_nul(value).ok())
            .and_then(|value| value.to_str().ok())
    };
    let endpoint = Described {
        card: property(c"alsa.card"),
        card_name: property(c"alsa.long_card_name"),
        bus: property(c"device.bus"),
        is_hardware: is_hardware
            && !matches!(
                property(c"media.class"),
                Some("Audio/Source/Virtual" | "Audio/Sink/Virtual")
            ),
    };
    // Without the card list, no card counts as this computer's.
    let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
    classify(endpoint, Path::new("/sys"), &cards)
}

/// What the sound server says of a sink or a source.
#[derive(Debug, Clone, Copy)]
struct Described<'a> {
    /// The number of the ALSA card it is on.
    card: Option<&'a str>,
    /// The kernel's long name of that card, such as `HDA Intel PCH at 0xf7f10000 irq 32`.
    card_name: Option<&'a str>,
    /// The bus it is on, such as `pci`.
    bus: Option<&'a str>,
    is_hardware: bool,
}

/// Matches the server's card to `/proc/asound/cards` before looking up its device in sysfs.
fn classify(endpoint: Described<'_>, sysfs: &Path, cards: &str) -> Hardware {
    let Described {
        card,
        card_name,
        bus,
        is_hardware,
    } = endpoint;
    let unidentified = |reason| match bus {
        // On these it is no USB device, whichever computer it is attached to.
        Some("pci" | "bluetooth") => Hardware::Other(reason),
        _ => Hardware::Unidentified(reason),
    };
    let Some(card) = card else {
        return if bus == Some("bluetooth") && is_hardware {
            Hardware::Bluetooth
        } else if bus.is_none() && !is_hardware {
            Hardware::Other("it is no sound card, but a virtual or network device".into())
        } else {
            unidentified(format!(
                "it is no sound card, and on the {} bus",
                bus.unwrap_or("unknown")
            ))
        };
    };
    if !is_hardware {
        return unidentified("the sound server reports a virtual or network device".into());
    }
    if card_name.is_none() || local_long_name(cards, card) != card_name {
        return unidentified(format!(
            "its sound card {card} is not this computer's, so the sound server may run on \
             another computer"
        ));
    }
    let device = sysfs.join("class/sound").join(format!("card{card}/device"));
    let Ok(device) = std::fs::canonicalize(&device) else {
        return unidentified(format!("its sound card {card} is not in sysfs"));
    };
    let subsystem = |directory: &Path| {
        std::fs::read_link(directory.join("subsystem"))
            .ok()
            .and_then(|link| {
                link.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
    };
    let on_usb = |directory: &Path| subsystem(directory).as_deref() == Some("usb");
    if device.ancestors().any(on_usb) {
        // A USB sound card is an interface of the device it belongs to, such as `1-4:1.0` of
        // `1-4`, whose IDs identify it.
        // A card on USB in any other place is not identified, so no hub can stand in for it.
        let interface = on_usb(&device)
            && device
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains(':'));
        let owner = device.parent().filter(|owner| interface && on_usb(owner));
        return owner.and_then(usb_descriptor).map_or_else(
            || Hardware::Unidentified("its USB device could not be identified".into()),
            Hardware::LocalUsb,
        );
    }
    let on_pci = |directory: &Path| subsystem(directory).as_deref() == Some("pci");
    match subsystem(&device).as_deref() {
        Some("pci") => Hardware::LocalNotUsb,
        // A laptop's signal processor sits on PCI and its card on the platform bus below it.
        Some("platform") if device.ancestors().any(on_pci) => Hardware::LocalNotUsb,
        Some("platform") if matches!(bus, None | Some("platform")) && board_output(&device) => {
            Hardware::LocalNotUsb
        }
        Some(other) => Hardware::Other(format!("its sound card is on the {other} bus")),
        None => unidentified(format!(
            "sysfs does not say which bus its sound card {card} is on"
        )),
    }
}

/// A platform card can also be a loopback or a processor that sends sound over USB.
/// Only the card's own device tree node can identify a fixed output on the board.
fn board_output(device: &Path) -> bool {
    let node = device.join("of_node");
    let Ok(types) = std::fs::read(node.join("compatible")) else {
        return false;
    };
    // The first string identifies the hardware more precisely than the alternatives after it.
    match CStr::from_bytes_until_nul(&types).map(CStr::to_bytes) {
        Ok(
            b"brcm,bcm2835-audio"
            | b"brcm,bcm2835-hdmi"
            | b"brcm,bcm2711-hdmi0"
            | b"brcm,bcm2711-hdmi1"
            | b"brcm,bcm2712-hdmi0"
            | b"brcm,bcm2712-hdmi1",
        ) => true,
        Ok(b"simple-audio-card") => std::fs::read(node.join("simple-audio-card,format"))
            .is_ok_and(|format| format == b"i2s\0"),
        _ => false,
    }
}

/// Reads how the USB device at `device` in sysfs describes itself.
fn usb_descriptor(device: &Path) -> Option<Descriptor> {
    let read = |name: &str| std::fs::read_to_string(device.join(name)).ok();
    let id = |name: &str| read(name).and_then(|id| usb_id(id.trim()));
    Some(Descriptor {
        ids: UsbIds {
            vendor: id("idVendor")?,
            product: id("idProduct")?,
        },
        manufacturer: read("manufacturer").map(|manufacturer| manufacturer.trim().to_owned()),
    })
}

/// Returns the long name `cards`, the text of `/proc/asound/cards`, gives card `card`: the
/// line after the one that starts with its number.
fn local_long_name<'a>(cards: &'a str, card: &str) -> Option<&'a str> {
    let mut lines = cards.lines();
    lines.find(|line| {
        line.trim_start()
            .split_once(' ')
            .is_some_and(|(number, _)| number == card)
    })?;
    lines.next().map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use pulseaudio::protocol::{self, AuthReply, Command, SetClientNameReply};
    use std::io::BufReader;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    /// This computer's cards, as `/proc/asound/cards` lists those of [`sysfs`].
    const CARDS: &str = indoc::indoc! {"
         0 [PCH            ]: HDA-Intel - HDA Intel PCH
                              HDA Intel PCH at 0xf7f10000 irq 32
         1 [Loopback       ]: Loopback - Loopback
                              Loopback 1
         2 [Device         ]: USB-Audio - USB Emulation Device
                              JetKVM USB Emulation Device at usb-0000:00:14.0-4, high speed
         3 [Acme           ]: Acme - Acme
                              Acme 1
         4 [Speaker        ]: USB-Audio - Desktop Speaker
                              Acme Desktop Speaker at usb-0000:00:14.0-6.2, full speed
         5 [HDMI           ]: simple-card - Board HDMI
                              Board HDMI
         6 [Laptop         ]: Acme-Laptop - Acme-Laptop
                              Acme-Laptop-1
        10 [NVidia         ]: HDA-Intel - HDA NVidia
                              HDA NVidia at 0x98080000 irq 185
    "};

    /// The sink `card` as this computer's sound server describes it.
    fn local(card: &str) -> Described<'_> {
        Described {
            card: Some(card),
            card_name: Some(local_long_name(CARDS, card).unwrap_or("missing")),
            bus: None,
            is_hardware: true,
        }
    }

    /// Lays out a sysfs tree with a PCI card 0, a platform card 1, a card 2 on an interface of
    /// a JetKVM, a card 3 on a bus of its own, a card 4 on an interface of a speaker behind a hub, a
    /// card 5 of a board, and a card 6 of a driver for the PCI device of card 0.
    fn sysfs() -> eyre::Result<tempfile::TempDir> {
        let root = tempfile::tempdir()?;
        let path = root.path();
        let bus = |name: &str| -> eyre::Result<std::path::PathBuf> {
            let bus = path.join("bus").join(name);
            std::fs::create_dir_all(&bus)?;
            Ok(bus)
        };
        let device = |device: &str, subsystem: &std::path::Path| -> eyre::Result<()> {
            let device = path.join("devices").join(device);
            std::fs::create_dir_all(&device)?;
            std::os::unix::fs::symlink(subsystem, device.join("subsystem"))?;
            Ok(())
        };
        // A USB device's identity, as the kernel writes it with a trailing newline
        let usb_device = |device: &str, ids: [&str; 3]| -> eyre::Result<()> {
            let device = path.join("devices").join(device);
            for (name, value) in ["idVendor", "idProduct", "manufacturer"]
                .into_iter()
                .zip(ids)
            {
                std::fs::write(device.join(name), format!("{value}\n"))?;
            }
            Ok(())
        };
        let (pci, platform, usb, other) =
            (bus("pci")?, bus("platform")?, bus("usb")?, bus("acme")?);
        device("platform/hdmi-sound", &platform)?;
        device("pci0000:00/0000:00:1f.3", &pci)?;
        device("pci0000:00/0000:00:1f.3/acme-laptop", &platform)?;
        device("platform/sound", &platform)?;
        device("pci0000:00/0000:00:14.0/usb1", &usb)?;
        usb_device(
            "pci0000:00/0000:00:14.0/usb1",
            ["1d6b", "0003", "Linux xhci-hcd"],
        )?;
        device("pci0000:00/0000:00:14.0/usb1/1-4", &usb)?;
        usb_device(
            "pci0000:00/0000:00:14.0/usb1/1-4",
            ["1d6b", "0104", "JetKVM"],
        )?;
        device("pci0000:00/0000:00:14.0/usb1/1-4/1-4:1.0", &usb)?;
        device("acme/sound", &other)?;
        device("pci0000:00/0000:00:14.0/usb1/1-6", &usb)?;
        usb_device(
            "pci0000:00/0000:00:14.0/usb1/1-6",
            ["05e3", "0610", "GenesysLogic"],
        )?;
        device("pci0000:00/0000:00:14.0/usb1/1-6/1-6.2", &usb)?;
        usb_device(
            "pci0000:00/0000:00:14.0/usb1/1-6/1-6.2",
            ["2717", "5086", "Acme"],
        )?;
        device("pci0000:00/0000:00:14.0/usb1/1-6/1-6.2/1-6.2:1.0", &usb)?;
        std::fs::create_dir_all(path.join("class/sound"))?;
        for (card, device) in [
            "pci0000:00/0000:00:1f.3",
            "platform/sound",
            "pci0000:00/0000:00:14.0/usb1/1-4/1-4:1.0",
            "acme/sound",
            "pci0000:00/0000:00:14.0/usb1/1-6/1-6.2/1-6.2:1.0",
            "platform/hdmi-sound",
            "pci0000:00/0000:00:1f.3/acme-laptop",
        ]
        .into_iter()
        .enumerate()
        {
            let card = path.join(format!("class/sound/card{card}"));
            std::fs::create_dir_all(&card)?;
            std::os::unix::fs::symlink(path.join("devices").join(device), card.join("device"))?;
        }
        Ok(root)
    }

    /// A USB interface identifies its owner even below a PCI controller or a hub.
    /// The platform bus and the card's name alone say nothing about where the sound goes.
    #[test]
    fn cards_on_pci_or_usb_are_this_computers_hardware() -> eyre::Result<()> {
        let root = sysfs()?;
        let sysfs = root.path();
        let usb = |vendor, product, manufacturer: &str| {
            Hardware::LocalUsb(Descriptor {
                ids: UsbIds { vendor, product },
                manufacturer: Some(manufacturer.into()),
            })
        };
        for card in ["0", "6"] {
            assert_that!(
                classify(local(card), sysfs, CARDS),
                eq(&Hardware::LocalNotUsb)
            );
        }
        for card in ["1", "5"] {
            assert_that!(
                classify(local(card), sysfs, CARDS),
                matches_pattern!(Hardware::Other(contains_substring("platform")))
            );
        }

        // The JetKVM on the root hub, and the speaker behind a hub, not the hub
        assert_that!(
            classify(local("2"), sysfs, CARDS),
            eq(&usb(0x1d6b, 0x0104, "JetKVM"))
        );
        assert_that!(
            classify(local("4"), sysfs, CARDS),
            eq(&usb(0x2717, 0x5086, "Acme"))
        );

        // A speaker that cannot be read, or not seen on USB, is not taken for the hub above it
        let speaker = sysfs.join("devices/pci0000:00/0000:00:14.0/usb1/1-6/1-6.2");
        let unidentified = Hardware::Unidentified("its USB device could not be identified".into());
        std::fs::rename(speaker.join("idVendor"), speaker.join("idVendor.hidden"))?;
        assert_that!(classify(local("4"), sysfs, CARDS), eq(&unidentified));
        std::fs::rename(speaker.join("idVendor.hidden"), speaker.join("idVendor"))?;
        std::fs::remove_file(speaker.join("subsystem"))?;
        assert_that!(classify(local("4"), sysfs, CARDS), eq(&unidentified));

        assert_that!(
            classify(local("3"), sysfs, CARDS),
            matches_pattern!(Hardware::Other(contains_substring("acme")))
        );
        assert_that!(
            classify(local("10"), sysfs, CARDS),
            matches_pattern!(Hardware::Unidentified(contains_substring("not in sysfs")))
        );
        // The bus of the last cannot be read.
        std::fs::remove_file(sysfs.join("devices/acme/sound/subsystem"))?;
        assert_that!(
            classify(local("3"), sysfs, CARDS),
            matches_pattern!(Hardware::Unidentified(contains_substring("which bus")))
        );
        Ok(())
    }

    #[test]
    fn a_board_output_needs_a_known_link_to_the_hardware() -> eyre::Result<()> {
        let root = sysfs()?;
        let sysfs = root.path();
        let node = sysfs.join("devices/platform/hdmi-sound/of_node");
        std::fs::create_dir(&node)?;
        let compatible = node.join("compatible");
        let board = local("5");
        let identify = |endpoint| classify(endpoint, sysfs, CARDS);

        for unknown in [
            "brcm,bcm2711-hdmi0",
            "brcm,bcm2711-hdmi00\0",
            "acme,dsp\0brcm,bcm2711-hdmi0\0",
            "simple-audio-card\0",
        ] {
            std::fs::write(&compatible, unknown)?;
            assert_that!(identify(board), matches_pattern!(Hardware::Other(_)));
        }
        std::fs::write(&compatible, b"simple-audio-card\0")?;
        std::fs::write(node.join("simple-audio-card,format"), b"i2s\0")?;
        assert_that!(identify(board), eq(&Hardware::LocalNotUsb));
        std::fs::write(&compatible, b"brcm,bcm2712-hdmi1\0")?;
        assert_that!(
            identify(Described {
                bus: Some("platform"),
                ..board
            }),
            eq(&Hardware::LocalNotUsb)
        );

        // A virtual sink can inherit a card's properties, and a remote server can reuse its number.
        for suspect in [
            Described {
                is_hardware: false,
                ..board
            },
            Described {
                card_name: Some("Other card"),
                ..board
            },
            Described {
                bus: Some("usb"),
                ..board
            },
        ] {
            assert_that!(identify(suspect), not(eq(&Hardware::LocalNotUsb)));
        }
        Ok(())
    }

    /// PipeWire calls a virtual source hardware where only its class says what it is, as that of many
    /// filters does.
    #[test]
    fn a_virtual_source_is_no_hardware() {
        let source = |class: &CStr, bus: Option<&CStr>| {
            let mut properties = Props::new();
            properties.set_bytes(c"media.class", class.to_bytes_with_nul());
            if let Some(bus) = bus {
                properties.set_bytes(c"device.bus", bus.to_bytes_with_nul());
            }
            hardware(&properties, true)
        };
        assert_that!(
            source(c"Audio/Source/Virtual", None),
            matches_pattern!(Hardware::Other(anything()))
        );
        assert_that!(
            source(c"Audio/Source", None),
            matches_pattern!(Hardware::Unidentified(anything()))
        );
        assert_that!(
            source(c"Audio/Sink", Some(c"bluetooth")),
            eq(&Hardware::Bluetooth)
        );
        assert_that!(
            source(c"Audio/Sink/Virtual", Some(c"bluetooth")),
            matches_pattern!(Hardware::Other(anything()))
        );
    }

    /// Without a card, only what the sound server calls virtual, or puts on a bus that no JetKVM is on,
    /// is known to be no USB device.
    /// A physical Bluetooth endpoint is distinguished from virtual devices for echo cancellation.
    #[test]
    fn what_names_no_card_may_be_on_usb() -> eyre::Result<()> {
        let root = sysfs()?;
        for (bus, is_hardware, may_be_usb, is_bluetooth) in [
            (None, false, false, false),
            (None, true, true, false),
            (Some("usb"), true, true, false),
            (Some("usb"), false, true, false),
            (Some("bluetooth"), true, false, true),
            (Some("bluetooth"), false, false, false),
        ] {
            let endpoint = Described {
                card: None,
                card_name: None,
                bus,
                is_hardware,
            };
            let found = classify(endpoint, root.path(), CARDS);
            let expected = if is_bluetooth {
                matches!(found, Hardware::Bluetooth)
            } else if may_be_usb {
                matches!(found, Hardware::Unidentified(_))
            } else {
                matches!(found, Hardware::Other(_))
            };
            assert_that!(expected, eq(true), "{endpoint:?} is {found:?}");
        }
        Ok(())
    }

    /// A sound server on another computer, whose card 0 is a JetKVM, cannot pass for this
    /// computer's PCI card 0; nor can any card without the list of this computer's cards.
    #[test]
    fn another_computers_card_does_not_count() -> eyre::Result<()> {
        let root = sysfs()?;
        let remote = Described {
            card: Some("0"),
            card_name: Some("JetKVM USB Emulation Device at usb-xhci-hcd.0.auto-1, high speed"),
            bus: Some("usb"),
            is_hardware: true,
        };
        assert_that!(
            classify(remote, root.path(), CARDS),
            matches_pattern!(Hardware::Unidentified(contains_substring(
                "another computer"
            )))
        );
        // The sound server can know that it is on a bus that no JetKVM is on.
        for (bus, may_be_usb) in [(None, true), (Some("pci"), false)] {
            let found = classify(Described { bus, ..local("0") }, root.path(), "");
            assert_that!(found, not(eq(&Hardware::LocalNotUsb)));
            let unidentified = matches!(found, Hardware::Unidentified(_));
            assert_that!(unidentified, eq(may_be_usb), "{bus:?}");
        }
        Ok(())
    }

    /// Long names are found by the card's number, which may take two digits.
    #[test]
    fn long_names_are_found_by_number() {
        assert_that!(
            local_long_name(CARDS, "0"),
            some(eq("HDA Intel PCH at 0xf7f10000 irq 32"))
        );
        assert_that!(
            local_long_name(CARDS, "10"),
            some(eq("HDA NVidia at 0x98080000 irq 185"))
        );
        assert_that!(local_long_name(CARDS, "8"), none());
    }

    /// Accepts `connections` at `path` and completes each handshake, then keeps them open
    /// without a word until `stop` is sent.
    fn quiet_server(
        path: &Path,
        connections: usize,
        stop: mpsc::Receiver<()>,
    ) -> eyre::Result<std::thread::JoinHandle<eyre::Result<()>>> {
        let listener = UnixListener::bind(path)?;
        Ok(std::thread::spawn(move || {
            let mut open = Vec::new();
            for _ in 0..connections {
                let (socket, _) = listener.accept()?;
                let mut reader = BufReader::new(socket.try_clone()?);
                let mut writer = socket.try_clone()?;
                let version = protocol::MAX_VERSION;
                let (seq, _) = protocol::read_command_message(&mut reader, version)?;
                let auth = AuthReply {
                    version,
                    ..AuthReply::default()
                };
                protocol::write_reply_message(&mut writer, seq, &auth, version)?;
                let (seq, command) = protocol::read_command_message(&mut reader, version)?;
                let Command::SetClientName(_) = command else {
                    eyre::bail!("the client sent no name");
                };
                let name = SetClientNameReply { client_id: 1 };
                protocol::write_reply_message(&mut writer, seq, &name, version)?;
                open.push(socket);
            }
            // The test ending drops the sender, which stops the server too.
            stop.recv().ok();
            Ok(())
        }))
    }

    /// Counts this process's threads.
    fn threads() -> eyre::Result<usize> {
        Ok(std::fs::read_dir("/proc/self/task")?.count())
    }

    /// Connections dropped after the handshake leave no reactor thread behind, even with a
    /// server that keeps them open and never speaks again.
    #[test]
    fn dropped_connections_leave_no_threads() -> eyre::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("native");
        let (stop, stopped) = mpsc::channel();
        let server = quiet_server(&path, 5, stopped)?;
        let before = threads()?;
        for _ in 0..5 {
            let system = connect_to(&path)?;
            // The reactor goes to sleep once it has nothing to do, as on a connection in use.
            std::thread::sleep(Duration::from_millis(50));
            // ast-grep-ignore: no-explicit-drop
            drop(system);
        }
        // Each reactor ends as soon as it sees its socket shut down; the deadline only bounds
        // a failing run, so it allows for a runner too busy to schedule the reactors soon.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while threads()? > before && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_that!(threads()?, eq(before));
        stop.send(())?;
        server
            .join()
            .map_err(|_| eyre::eyre!("the server panicked"))??;
        Ok(())
    }
}
