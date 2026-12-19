//! Audio output on Linux, through the user's sound server over the PulseAudio protocol,
//! which PulseAudio and PipeWire both speak.
//!
//! The client speaks the protocol itself, so it links no audio library, and plays through
//! the sound server instead of taking the hardware from it.
//! The default sink qualifies only as an ALSA card on PCI or the platform bus, with no USB
//! device above it in sysfs, and the stream is pinned to that sink and checked after it
//! opens.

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
use super::safety::{Endpoint, Hardware, SafeEndpoint};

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

    /// Returns the default sink, with whether it is sound hardware of this computer off USB.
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
        let card = sink
            .props
            .get_bytes(c"alsa.card")
            .and_then(|value| CStr::from_bytes_until_nul(value).ok())
            .and_then(|value| value.to_str().ok());
        Ok(Some(Endpoint {
            key: sink.index,
            name,
            rate: sink.sample_spec.sample_rate,
            hardware: classify(card, Path::new("/sys")),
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
        let bytes_per_second = rate * 4;
        let bytes = |duration: Duration| {
            u32::try_from(u128::from(bytes_per_second) * duration.as_millis() / 1000)
                .unwrap_or(u32::MAX)
        };
        let params = PlaybackStreamParams {
            sample_spec: SampleSpec {
                format: SampleFormat::Float32Le,
                channels: 1,
                sample_rate: *rate,
            },
            channel_map: ChannelMap::mono(),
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
            let (frames, rest) = buffer.as_chunks_mut::<4>();
            feed.fill(frames, 1, f32::to_le_bytes);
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

/// Decides whether a sink on the ALSA card `card`, looked up under `sysfs`, is sound
/// hardware of this computer off USB: a card on PCI or the platform bus with no USB device
/// above it.
fn classify(card: Option<&str>, sysfs: &Path) -> Hardware {
    let Some(card) = card else {
        return Hardware::Other(
            "it is no sound card, such as a virtual, network or Bluetooth output".into(),
        );
    };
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
    if device
        .ancestors()
        .any(|directory| subsystem(directory).as_deref() == Some("usb"))
    {
        return Hardware::Other("it is on USB".into());
    }
    match subsystem(&device).as_deref() {
        Some("pci" | "platform") => Hardware::LocalNotUsb,
        other => Hardware::Other(format!(
            "its sound card is on the {} bus",
            other.unwrap_or("unknown")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use pulseaudio::protocol::{self, AuthReply, Command, SetClientNameReply};
    use std::io::BufReader;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    /// Lays out a sysfs tree with a PCI card 0, a platform card 1, a card 2 on a USB
    /// interface, and a card 3 on a bus of its own.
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
        let (pci, platform, usb, other) =
            (bus("pci")?, bus("platform")?, bus("usb")?, bus("acme")?);
        device("pci0000:00/0000:00:1f.3", &pci)?;
        device("platform/sound", &platform)?;
        device("pci0000:00/0000:00:14.0/usb1/1-4", &usb)?;
        device("pci0000:00/0000:00:14.0/usb1/1-4/1-4:1.0", &usb)?;
        device("acme/sound", &other)?;
        std::fs::create_dir_all(path.join("class/sound"))?;
        for (card, device) in [
            "pci0000:00/0000:00:1f.3",
            "platform/sound",
            "pci0000:00/0000:00:14.0/usb1/1-4/1-4:1.0",
            "acme/sound",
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

    /// Cards on PCI and the platform bus qualify; one on USB, on another bus, missing from
    /// sysfs, or no card at all does not.
    #[test]
    fn only_cards_on_pci_or_the_platform_bus_qualify() -> eyre::Result<()> {
        let root = sysfs()?;
        let sysfs = root.path();
        assert_that!(classify(Some("0"), sysfs), eq(&Hardware::LocalNotUsb));
        assert_that!(classify(Some("1"), sysfs), eq(&Hardware::LocalNotUsb));
        assert_that!(
            classify(Some("2"), sysfs),
            eq(&Hardware::Other("it is on USB".into()))
        );
        assert_that!(
            classify(Some("3"), sysfs),
            matches_pattern!(Hardware::Other(contains_substring("acme")))
        );
        assert_that!(
            classify(Some("9"), sysfs),
            matches_pattern!(Hardware::Other(contains_substring("not in sysfs")))
        );
        assert_that!(
            classify(None, sysfs),
            matches_pattern!(Hardware::Other(contains_substring("no sound card")))
        );
        Ok(())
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
        // Each reactor ends as soon as it sees its socket shut down.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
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
