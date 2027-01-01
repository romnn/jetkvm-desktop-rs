//! Audio output and the microphone on Linux, through the user's sound server over the PulseAudio
//! protocol, which PulseAudio and PipeWire both speak.
//!
//! The client speaks the protocol itself, so it links no audio library, and plays through
//! the sound server instead of taking the hardware from it.
//! Each stream is pinned to its sink or source and checked after it opens.

use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{
    ChannelMap, PlaybackStreamParams, RecordStreamParams, SampleFormat, SampleSpec, SourceInfo,
};
use pulseaudio::{AsPlaybackSource as _, Client, PlaybackStream, RecordStream};
use socket2::{Domain, SockAddr, Socket, Type};

use super::Endpoint;
use super::microphone::{Input, Sink};
use super::playout::Feed;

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

    /// Returns the default sink.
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
        }))
    }

    /// Returns the default source.
    ///
    /// # Errors
    ///
    /// Fails when the default source repeats an output instead of recording a microphone.
    pub fn default_microphone(&self) -> eyre::Result<Option<Endpoint<Source>>> {
        let server = wait(self.client.server_info())?;
        let Some(name) = server.default_source_name else {
            return Ok(None);
        };
        let source = wait(self.client.source_info_by_name(name))?;
        let repeats = repeats_output(&source);
        let microphone = microphone(&source);
        eyre::ensure!(
            !repeats,
            "this computer has no microphone but {}, which repeats what it plays",
            microphone.name
        );
        Ok(Some(microphone))
    }

    /// Returns every source that records a microphone.
    pub fn microphones(&self) -> eyre::Result<Vec<Endpoint<Source>>> {
        let sources = wait(self.client.list_sources())?;
        let recording = sources.iter().filter(|source| !repeats_output(source));
        Ok(recording.map(microphone).collect())
    }

    /// Prepares to record the first channel of `microphone`, pinned to its source, into `sink`.
    ///
    /// # Errors
    ///
    /// Fails when the sound server took another source.
    pub fn record(self, microphone: &Endpoint<Source>, mut sink: Sink) -> eyre::Result<Recording> {
        let Endpoint { key, rate, .. } = microphone;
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
    pub fn open(&self, endpoint: &Endpoint<EndpointKey>, mut feed: Feed) -> eyre::Result<Stream> {
        let Endpoint { key, rate, .. } = endpoint;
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

/// Whether a source is the monitor of a sink.
fn repeats_output(source: &SourceInfo) -> bool {
    source.monitor_of_sink_index.is_some() || source.monitor_of_sink_name.is_some()
}

fn microphone(source: &SourceInfo) -> Endpoint<Source> {
    let name = source.description.as_deref().unwrap_or(&source.name);
    Endpoint {
        key: Source {
            index: source.index,
            channels: source.sample_spec.channels,
            map: source.channel_map,
        },
        name: name.to_string_lossy().into_owned(),
        rate: RECORDING_RATE,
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use pulseaudio::protocol::{self, AuthReply, Command, SetClientNameReply};
    use std::io::BufReader;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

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
