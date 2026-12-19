//! Audio output on Linux, through the user's sound server over the PulseAudio protocol,
//! which PulseAudio and PipeWire both speak.
//!
//! The client speaks the protocol itself, so it links no audio library, and plays through
//! the sound server instead of taking the hardware from it.
//! An output is traced to its hardware through its ALSA card in sysfs, and the stream is
//! pinned to its sink, so a later change of the default cannot move it into a JetKVM.

use std::ffi::CStr;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use nusb::DeviceInfo;
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{ChannelMap, PlaybackStreamParams, SampleFormat, SampleSpec};
use pulseaudio::{AsPlaybackSource as _, Client, PlaybackStream};

use super::playout::Feed;
use super::safety::{Endpoint, Hardware, SafeEndpoint};
use super::usb::Attached;

/// How long a request to the sound server may take.
const SERVER_TIMEOUT: Duration = Duration::from_secs(2);

/// How much audio the sound server buffers for the stream, beside the playback buffer.
const SERVER_BUFFER: Duration = Duration::from_millis(20);

/// How much the sound server asks for at least at a time.
const SERVER_REQUEST: Duration = Duration::from_millis(5);

/// Where a USB device sits: its directory in sysfs, with every link resolved.
pub type UsbPlace = PathBuf;

/// A sink, by its index on the sound server the client is connected to.
pub struct EndpointKey {
    client: Client,
    index: u32,
}

/// Reads where `device` sits in sysfs.
pub fn usb_place(device: &DeviceInfo) -> Option<UsbPlace> {
    std::fs::canonicalize(device.sysfs_path()).ok()
}

/// A playback stream, which plays until dropped.
pub struct Stream {
    #[expect(dead_code, reason = "dropping the stream ends it on the sound server")]
    stream: PlaybackStream,
}

/// Returns the user's sound server's default sink, traced to its hardware among the
/// attached `usb` devices.
pub fn default_output(usb: &[&Attached]) -> eyre::Result<Option<Endpoint<EndpointKey>>> {
    let client = connect()?;
    let server = wait(client.server_info())?;
    let Some(name) = server.default_sink_name else {
        return Ok(None);
    };
    let sink = wait(client.sink_info_by_name(name))?;
    let property = |key: &CStr| {
        sink.props
            .get_bytes(key)
            .and_then(|value| CStr::from_bytes_until_nul(value).ok())
            .and_then(|value| value.to_str().ok())
    };
    let hardware = trace(
        property(c"alsa.card"),
        property(c"device.bus"),
        usb,
        Path::new("/sys"),
    );
    let name = sink
        .description
        .as_deref()
        .unwrap_or(&sink.name)
        .to_string_lossy()
        .into_owned();
    Ok(Some(Endpoint {
        key: EndpointKey {
            client,
            index: sink.index,
        },
        name,
        rate: sink.sample_spec.sample_rate,
        hardware,
    }))
}

/// Plays `feed` on `endpoint`, pinned to its sink.
pub fn open(endpoint: &SafeEndpoint<EndpointKey>, mut feed: Feed) -> eyre::Result<Stream> {
    let Endpoint {
        key: EndpointKey { client, index },
        rate,
        ..
    } = endpoint.endpoint();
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
        sink_index: Some(*index),
        buffer_attr: BufferAttr {
            target_length: bytes(SERVER_BUFFER),
            minimum_request_length: bytes(SERVER_REQUEST),
            ..BufferAttr::default()
        },
        flags: StreamFlags {
            // A stream that may not move cannot follow a new default into a JetKVM.
            no_move: true,
            adjust_latency: true,
            ..StreamFlags::default()
        },
        ..PlaybackStreamParams::default()
    };
    // The sound server's reactor thread calls this for every request, which asks for whole
    // frames, and it must never return 0, which would end the stream.
    let source = move |buffer: &mut [u8]| {
        let (frames, rest) = buffer.as_chunks_mut::<4>();
        feed.fill(frames, 1, f32::to_le_bytes);
        rest.fill(0);
        buffer.len()
    };
    let stream = wait(client.create_playback_stream(params, source.as_playback_source()))?;
    Ok(Stream { stream })
}

/// Connects to the user's sound server.
fn connect() -> eyre::Result<Client> {
    let path = pulseaudio::socket_path_from_env()
        .ok_or_eyre("no PulseAudio or PipeWire sound server runs for this user")?;
    let socket = UnixStream::connect(&path)
        .wrap_err_with(|| format!("failed to reach the sound server at {}", path.display()))?;
    // The handshake blocks on the socket, so a stuck server must not hold it forever.
    socket.set_read_timeout(Some(SERVER_TIMEOUT))?;
    socket.set_write_timeout(Some(SERVER_TIMEOUT))?;
    let cookie = pulseaudio::cookie_path_from_env().and_then(|path| std::fs::read(path).ok());
    Client::new_unix(c"jetkvm-desktop", socket, cookie)
        .wrap_err("the sound server refused the connection")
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

/// Traces a sink to its hardware: the ALSA card `card` it plays on, looked up under
/// `sysfs`, or the bus `bus` for a sink without one.
fn trace(card: Option<&str>, bus: Option<&str>, usb: &[&Attached], sysfs: &Path) -> Hardware {
    let Some(card) = card else {
        return match bus {
            Some("bluetooth") => Hardware::OtherBus,
            _ => {
                Hardware::Unresolved("it has no sound card, as a virtual or network output".into())
            }
        };
    };
    let Ok(path) = std::fs::canonicalize(sysfs.join("class/sound").join(format!("card{card}")))
    else {
        return Hardware::Unresolved(format!("its sound card {card} is not in sysfs"));
    };
    let device = usb.iter().find(|device| {
        device
            .place
            .as_ref()
            .is_some_and(|place| path.starts_with(place))
    });
    if let Some(device) = device {
        return Hardware::Usb(vec![device.descriptor.clone()]);
    }
    // A USB device's directory holds its vendor ID; nothing above the card does for one
    // on another bus.
    if path
        .ancestors()
        .any(|directory| directory.join("idVendor").is_file())
    {
        Hardware::Unresolved("its USB device is not among the attached ones".into())
    } else {
        Hardware::OtherBus
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::safety::{Descriptor, UsbIds};
    use googletest::prelude::*;

    /// Lays out a sysfs tree with a PCI card 0, a JetKVM's card 1 and a card 2 on a USB
    /// device nusb did not list.
    fn sysfs() -> eyre::Result<(tempfile::TempDir, Attached)> {
        let root = tempfile::tempdir()?;
        let devices = root.path().join("devices/pci0000:00");
        let cards = [
            devices.join("0000:00:1f.3/sound/card0"),
            devices.join("usb1/1-2/1-2:1.3/sound/card1"),
            devices.join("usb1/1-4/1-4:1.0/sound/card2"),
        ];
        std::fs::create_dir_all(root.path().join("class/sound"))?;
        for (index, card) in cards.iter().enumerate() {
            std::fs::create_dir_all(card)?;
            std::os::unix::fs::symlink(card, root.path().join(format!("class/sound/card{index}")))?;
        }
        std::fs::write(devices.join("usb1/1-2/idVendor"), "1d6b\n")?;
        std::fs::write(devices.join("usb1/1-4/idVendor"), "0499\n")?;
        let jetkvm = Attached {
            descriptor: Descriptor {
                ids: UsbIds {
                    vendor: 0x1d6b,
                    product: 0x0104,
                },
                manufacturer: Some("JetKVM".into()),
            },
            place: Some(std::fs::canonicalize(devices.join("usb1/1-2"))?),
        };
        Ok((root, jetkvm))
    }

    /// A card on a USB device is traced to that device, one on PCI to another bus, and one
    /// on a USB device nusb did not list stays unresolved.
    #[test]
    fn cards_are_traced_through_sysfs() -> eyre::Result<()> {
        let (root, jetkvm) = sysfs()?;
        let usb = [&jetkvm];
        assert_that!(
            trace(Some("1"), Some("usb"), &usb, root.path()),
            eq(&Hardware::Usb(vec![jetkvm.descriptor.clone()]))
        );
        assert_that!(
            trace(Some("0"), Some("pci"), &usb, root.path()),
            eq(&Hardware::OtherBus)
        );
        assert_that!(
            trace(Some("2"), Some("usb"), &usb, root.path()),
            matches_pattern!(Hardware::Unresolved(contains_substring("not among")))
        );
        assert_that!(
            trace(Some("9"), Some("usb"), &usb, root.path()),
            matches_pattern!(Hardware::Unresolved(contains_substring("not in sysfs")))
        );
        Ok(())
    }

    /// A sink without a card is a Bluetooth device or is unresolved, as a virtual sink is.
    #[test]
    fn sinks_without_a_card_are_bluetooth_or_unresolved() -> eyre::Result<()> {
        let (root, jetkvm) = sysfs()?;
        let usb = [&jetkvm];
        assert_that!(
            trace(None, Some("bluetooth"), &usb, root.path()),
            eq(&Hardware::OtherBus)
        );
        assert_that!(
            trace(None, None, &usb, root.path()),
            matches_pattern!(Hardware::Unresolved(contains_substring("virtual")))
        );
        Ok(())
    }
}
