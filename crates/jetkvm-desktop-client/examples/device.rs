//! A stand-in for a JetKVM, to try the app without one: it sends a video file in a loop.
//!
//! ```text
//! cargo run --example device -p jetkvm-desktop-client -- <clip.h265> [frames per second] [address]
//! ```
//!
//! It serves one client at a time, at `127.0.0.1:8080` unless told otherwise, ignores its input and
//! refuses its calls.
//! The file is Annex B with an access unit delimiter before every picture and a keyframe only at
//! its start, as from this command:
//!
//! ```text
//! ffmpeg -f lavfi -i testsrc2=size=3840x2160:rate=60:duration=4 -pix_fmt yuv420p -c:v libx265 \
//!     -x265-params aud=1:bframes=0:keyint=-1:repeat-headers=1 clip.h265
//! ```

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use color_eyre::eyre::{self, OptionExt as _};
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use str0m::change::SdpOffer;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio_tungstenite::tungstenite::Message;

/// The start code and header of an H.265 access unit delimiter.
const DELIMITER: [u8; 6] = [0, 0, 0, 1, 0x46, 0x01];

/// The answer to the client's HID handshake: its type and the protocol's version.
const HANDSHAKE: [u8; 2] = [0x01, 0x01];

/// The clock of video in RTP.
const VIDEO_CLOCK: u64 = 90_000;

/// How many pictures go out per second unless told otherwise.
const RATE: NonZeroU32 = NonZeroU32::new(60).unwrap();

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    let mut arguments = std::env::args().skip(1);
    let clip = arguments.next().ok_or_eyre("name an H.265 file to send")?;
    let rate = arguments.next().map_or(Ok(RATE), |rate| rate.parse())?;
    let address = arguments.next().unwrap_or_else(|| "127.0.0.1:8080".into());
    let pictures = pictures(&std::fs::read(clip)?);
    eyre::ensure!(
        !pictures.is_empty(),
        "the file has no access unit delimiters"
    );
    let listener = TcpListener::bind(&address).await?;
    println!(
        "sending {} pictures at {rate} fps, at {address}",
        pictures.len()
    );
    loop {
        let (stream, client) = listener.accept().await?;
        println!("{client} connected");
        let ended = serve(stream, &pictures, rate).await;
        println!("{client} left: {ended:?}");
    }
}

/// Splits the file before every access unit delimiter.
fn pictures(clip: &[u8]) -> Vec<Arc<[u8]>> {
    let mut starts: Vec<_> = clip
        .windows(DELIMITER.len())
        .enumerate()
        .filter(|(_, bytes)| *bytes == DELIMITER)
        .map(|(start, _)| start)
        .collect();
    starts.push(clip.len());
    starts
        .windows(2)
        .filter_map(|bounds| match bounds {
            &[start, end] => clip.get(start..end).map(Arc::from),
            _ => None,
        })
        .collect()
}

/// Answers the client's offer, then sends the pictures until the client is gone.
async fn serve(stream: TcpStream, pictures: &[Arc<[u8]>], rate: NonZeroU32) -> eyre::Result<()> {
    let udp = UdpSocket::bind((stream.local_addr()?.ip(), 0)).await?;
    let local = udp.local_addr()?;
    let mut signaling = tokio_tungstenite::accept_async(stream).await?;
    let metadata = json!({"type": "device-metadata", "data": {"deviceVersion": "0.0.0"}});
    signaling.send(Message::text(metadata.to_string())).await?;

    let mut rtc = Rtc::builder()
        .clear_codecs()
        .enable_h265(true)
        .build(Instant::now());
    rtc.add_local_candidate(Candidate::host(local, "udp")?);

    let mut video: Option<Mid> = None;
    let mut connected = false;
    let mut next_picture = 0;
    let mut sent: u64 = 0;
    let mut clock = tokio::time::interval(Duration::from_secs(1) / rate.get());
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut buffer = vec![0; 2000];
    loop {
        let wake = loop {
            match rtc.poll_output()? {
                Output::Timeout(wake) => break wake,
                Output::Transmit(packet) => {
                    udp.send_to(&packet.contents, packet.destination).await?;
                }
                Output::Event(Event::Connected) => connected = true,
                Output::Event(Event::MediaAdded(media)) if media.kind == MediaKind::Video => {
                    video = Some(media.mid);
                }
                // The file has a keyframe only at its start.
                Output::Event(Event::KeyframeRequest(_)) => next_picture = 0,
                Output::Event(Event::ChannelData(data)) => {
                    let answer = if data.binary {
                        (data.data.first() == HANDSHAKE.first()).then(|| HANDSHAKE.to_vec())
                    } else {
                        refusal(&data.data)
                    };
                    if let Some(answer) = answer
                        && let Some(mut channel) = rtc.channel(data.id)
                    {
                        channel.write(data.binary, &answer)?;
                    }
                }
                Output::Event(_) => {}
            }
        };
        if !rtc.is_alive() {
            return Ok(());
        }
        tokio::select! {
            () = tokio::time::sleep_until(wake.into()) => {
                rtc.handle_input(Input::Timeout(Instant::now()))?;
            }
            received = udp.recv_from(&mut buffer) => {
                let (length, source) = received?;
                let contents = buffer.get(..length).unwrap_or_default().try_into()?;
                let packet = Receive { proto: Protocol::Udp, source, destination: local, contents };
                rtc.handle_input(Input::Receive(Instant::now(), packet))?;
            }
            _ = clock.tick(), if connected => {
                let Some(writer) = video.and_then(|video| rtc.writer(video)) else {
                    continue;
                };
                let payload_type = writer
                    .payload_params()
                    .find(|params| params.spec().codec == Codec::H265)
                    .map(PayloadParams::pt);
                if let (Some(payload_type), Some(picture)) =
                    (payload_type, pictures.get(next_picture))
                {
                    let time = MediaTime::from_90khz(sent * VIDEO_CLOCK / u64::from(rate.get()));
                    writer.write(payload_type, Instant::now(), time, Arc::clone(picture))?;
                    sent += 1;
                    next_picture = (next_picture + 1) % pictures.len();
                }
            }
            message = signaling.next() => {
                let Some(message) = message else {
                    return Ok(());
                };
                if let Message::Text(signal) = message?
                    && let Some(answer) = on_signal(&mut rtc, &signal)?
                {
                    signaling.send(Message::text(answer)).await?;
                }
            }
        }
    }
}

/// Takes the client's offer, which it returns the answer to, or one of its candidates.
fn on_signal(rtc: &mut Rtc, signal: &str) -> eyre::Result<Option<String>> {
    let signal: Value = serde_json::from_str(signal)?;
    if let Some(offer) = signal.pointer("/data/sd").and_then(Value::as_str) {
        let offer: Value = serde_json::from_slice(&BASE64.decode(offer)?)?;
        let offer = offer.get("sdp").and_then(Value::as_str);
        let offer = SdpOffer::from_sdp_string(offer.ok_or_eyre("the offer has no sdp")?)?;
        let answer = rtc.sdp_api().accept_offer(offer)?.to_sdp_string();
        let answer = json!({"type": "answer", "sdp": answer}).to_string();
        let answer = json!({"type": "answer", "data": BASE64.encode(answer)});
        return Ok(Some(answer.to_string()));
    }
    let candidate = signal.pointer("/data/candidate").and_then(Value::as_str);
    if let Some(candidate) = candidate.filter(|candidate| !candidate.is_empty()) {
        rtc.add_remote_candidate(Candidate::from_sdp_string(candidate)?);
    }
    Ok(None)
}

/// Answers a JSON-RPC call the way the firmware does for a method it does not know.
fn refusal(call: &[u8]) -> Option<Vec<u8>> {
    let call: Value = serde_json::from_slice(call).ok()?;
    let error = json!({"code": -32601, "message": "Method not found"});
    Some(
        json!({"jsonrpc": "2.0", "id": call.get("id")?, "error": error})
            .to_string()
            .into_bytes(),
    )
}
