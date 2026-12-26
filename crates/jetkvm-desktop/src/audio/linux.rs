//! Audio output on Linux, through the user's sound server over the PulseAudio protocol,
//! which PulseAudio and PipeWire both speak.
//!
//! The client speaks the protocol itself, so it links no audio library, and plays through
//! the sound server instead of taking the hardware from it.
//! The default sink qualifies only as an ALSA card of this computer on PCI, or on a USB device
//! whose identity sysfs gives, and the stream is pinned to that sink and checked after it opens.
//! The sound server may run on another computer, behind a forwarded socket, so its card
//! numbers count only when the card's long name, which the kernel writes with the card's
//! bus address, matches this computer's card of that number.

use std::ffi::CStr;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{ChannelMap, PlaybackStreamParams, SampleFormat, SampleSpec};
use pulseaudio::{AsPlaybackSource as _, Client, PlaybackStream};
use socket2::{Domain, SockAddr, Socket, Type};

use super::playout::Feed;
use super::safety::{Descriptor, Endpoint, Hardware, SafeEndpoint, UsbIds, usb_id};

/// How long connecting to the sound server, and each request to it, may take.
const SERVER_TIMEOUT: Duration = Duration::from_secs(2);

/// How much audio the sound server buffers for the stream, beside the playback buffer.
const SERVER_BUFFER: Duration = Duration::from_millis(20);

/// How much the sound server asks for at least at a time.
const SERVER_REQUEST: Duration = Duration::from_millis(5);

/// A sink, by its index on the sound server.
pub type EndpointKey = u32;

/// A playback stream, which plays until dropped.
pub struct Stream {
    #[expect(dead_code, reason = "dropping the stream ends it on the sound server")]
    stream: PlaybackStream,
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
        let Some(name) = server.default_sink_name else {
            return Ok(None);
        };
        let sink = wait(self.client.sink_info_by_name(name))?;
        let name = sink
            .description
            .as_deref()
            .unwrap_or(&sink.name)
            .to_string_lossy()
            .into_owned();
        let property = |key: &CStr| {
            sink.props
                .get_bytes(key)
                .and_then(|value| CStr::from_bytes_until_nul(value).ok())
                .and_then(|value| value.to_str().ok())
        };
        let card = property(c"alsa.card")
            .zip(property(c"alsa.long_card_name"))
            .map(|(number, long_name)| SinkCard { number, long_name });
        // Without the card list, no card counts as this computer's.
        let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
        Ok(Some(Endpoint {
            key: sink.index,
            name,
            rate: sink.sample_spec.sample_rate,
            hardware: classify(card, Path::new("/sys"), &cards),
        }))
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

/// The ALSA card a sink plays on, as the sound server describes it.
#[derive(Debug, Clone, Copy)]
struct SinkCard<'a> {
    number: &'a str,
    /// The kernel's long name of the card, such as `HDA Intel PCH at 0xf7f10000 irq 32`.
    long_name: &'a str,
}

/// Decides what sound hardware of this computer a sink on `card` plays on: a card that
/// `cards`, this computer's `/proc/asound/cards`, lists under the same number and long name,
/// and whose device under `sysfs` is on PCI, or on a USB device, which identifies it.
fn classify(card: Option<SinkCard<'_>>, sysfs: &Path, cards: &str) -> Hardware {
    let Some(SinkCard {
        number: card,
        long_name,
    }) = card
    else {
        return Hardware::Other(
            "it is no sound card, such as a virtual, network or Bluetooth output".into(),
        );
    };
    if local_long_name(cards, card) != Some(long_name) {
        return Hardware::Other(format!(
            "its sound card {card} is not this computer's, so the sound server may run on \
             another computer"
        ));
    }
    let device = sysfs.join("class/sound").join(format!("card{card}/device"));
    let Ok(device) = std::fs::canonicalize(&device) else {
        return Hardware::Other(format!("its sound card {card} is not in sysfs"));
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
            || Hardware::Other("its USB device could not be identified".into()),
            Hardware::LocalUsb,
        );
    }
    // Platform devices include virtual cards, such as a loopback card.
    match subsystem(&device).as_deref() {
        Some("pci") => Hardware::LocalNotUsb,
        other => Hardware::Other(format!(
            "its sound card is on the {} bus",
            other.unwrap_or("unknown")
        )),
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
        10 [NVidia         ]: HDA-Intel - HDA NVidia
                              HDA NVidia at 0x98080000 irq 185
    "};

    /// The sink `card` as this computer's sound server describes it.
    fn local(card: &str) -> SinkCard<'_> {
        let long_name = local_long_name(CARDS, card).unwrap_or("missing");
        SinkCard {
            number: card,
            long_name,
        }
    }

    /// Lays out a sysfs tree with a PCI card 0, a platform card 1, a card 2 on an interface of
    /// a JetKVM, a card 3 on a bus of its own, and a card 4 on an interface of a speaker
    /// behind a hub.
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
        device("pci0000:00/0000:00:1f.3", &pci)?;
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

    /// A card on PCI is hardware off USB, and a card on USB is the USB device its interface
    /// belongs to; one on the platform bus, such as a loopback card, on another bus, missing
    /// from sysfs, or no card at all is neither.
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
        assert_that!(
            classify(Some(local("0")), sysfs, CARDS),
            eq(&Hardware::LocalNotUsb)
        );
        assert_that!(
            classify(Some(local("1")), sysfs, CARDS),
            matches_pattern!(Hardware::Other(contains_substring("platform")))
        );

        // The JetKVM on the root hub, and the speaker behind a hub, not the hub
        assert_that!(
            classify(Some(local("2")), sysfs, CARDS),
            eq(&usb(0x1d6b, 0x0104, "JetKVM"))
        );
        assert_that!(
            classify(Some(local("4")), sysfs, CARDS),
            eq(&usb(0x2717, 0x5086, "Acme"))
        );

        // A speaker that cannot be read, or not seen on USB, is not taken for the hub above it
        let speaker = sysfs.join("devices/pci0000:00/0000:00:14.0/usb1/1-6/1-6.2");
        let unidentified = Hardware::Other("its USB device could not be identified".into());
        std::fs::rename(speaker.join("idVendor"), speaker.join("idVendor.hidden"))?;
        assert_that!(classify(Some(local("4")), sysfs, CARDS), eq(&unidentified));
        std::fs::rename(speaker.join("idVendor.hidden"), speaker.join("idVendor"))?;
        std::fs::remove_file(speaker.join("subsystem"))?;
        assert_that!(classify(Some(local("4")), sysfs, CARDS), eq(&unidentified));

        assert_that!(
            classify(Some(local("3")), sysfs, CARDS),
            matches_pattern!(Hardware::Other(contains_substring("acme")))
        );
        assert_that!(
            classify(Some(local("10")), sysfs, CARDS),
            matches_pattern!(Hardware::Other(contains_substring("not in sysfs")))
        );
        assert_that!(
            classify(None, sysfs, CARDS),
            matches_pattern!(Hardware::Other(contains_substring("no sound card")))
        );
        Ok(())
    }

    /// A sound server on another computer, whose card 0 is a JetKVM, cannot pass for this
    /// computer's PCI card 0; nor can any card without the list of this computer's cards.
    #[test]
    fn another_computers_card_does_not_count() -> eyre::Result<()> {
        let root = sysfs()?;
        let remote = Some(SinkCard {
            number: "0",
            long_name: "JetKVM USB Emulation Device at usb-xhci-hcd.0.auto-1, high speed",
        });
        assert_that!(
            classify(remote, root.path(), CARDS),
            matches_pattern!(Hardware::Other(contains_substring("another computer")))
        );
        assert_that!(
            classify(Some(local("0")), root.path(), ""),
            matches_pattern!(Hardware::Other(contains_substring("another computer")))
        );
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
        assert_that!(local_long_name(CARDS, "5"), none());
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
