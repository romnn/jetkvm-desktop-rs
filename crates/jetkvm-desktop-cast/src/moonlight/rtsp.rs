//! The setup of a stream a paired TV has launched.
//!
//! Moonlight's RTSP leaves out what the standard requires, such as absolute addresses, so the
//! general parsers refuse it; the few parts of a request that matter are read here.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::IpAddr;
use std::time::Duration;

use indoc::formatdoc;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

use crate::Codec;
use crate::moonlight::host::{Format, Host, Pending};
use crate::moonlight::packets::PACKET_SIZES;
use crate::moonlight::stream::Launched;
use crate::moonlight::{AUDIO_PORT, CONTROL_PORT, VIDEO_PORT};
use crate::playback::Order;

/// The most bytes of a request.
const REQUEST: u64 = 64 * 1024;
/// How long a TV may take for a request.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The encryption of the control, video and audio streams.
const ENCRYPT_CONTROL: u32 = 1;
const ENCRYPT_VIDEO: u32 = 2;
const ENCRYPT_AUDIO: u32 = 4;
const ENCRYPT_ALL: u32 = ENCRYPT_CONTROL | ENCRYPT_VIDEO | ENCRYPT_AUDIO;

/// Sets up streams until it is dropped, one request at a time, each on a connection of its own,
/// and orders those that are to play.
pub(crate) async fn serve(
    host: &Host<'_>,
    listener: &TcpListener,
    orders: mpsc::UnboundedSender<Order>,
) -> Infallible {
    loop {
        match listener.accept().await {
            // Only a paired TV can have launched a stream, over HTTPS; nobody else gets to talk.
            Ok((_, peer)) if host.with_pending(peer.ip(), |_, _| ()).is_none() => {
                tracing::debug!(%peer, "refused to set up a stream nobody launched");
            }
            Ok((stream, peer)) => {
                let answered = answer(host, &orders, stream, peer.ip());
                let answered = tokio::time::timeout(TIMEOUT, answered);
                match answered.await {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => tracing::debug!(%err, "setting up a TV's stream failed"),
                    Err(_) => tracing::debug!("a TV took too long to set up its stream"),
                }
            }
            Err(err) => {
                tracing::debug!(%err, "accepting a TV's connection failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// What a request asks.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    method: String,
    target: String,
    /// The number the answer repeats.
    sequence: String,
    body: String,
}

impl Request {
    /// Reads a request, or returns `None` while `text` holds only a part of one.
    fn parse(text: &str) -> Option<Self> {
        let (head, body) = text.split_once("\r\n\r\n")?;
        let mut lines = head.lines();
        let mut start = lines.next()?.split(' ');
        let (method, target) = (start.next()?, start.next()?);
        let headers: HashMap<_, _> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim()))
            .collect();
        let length = headers
            .get("content-length")
            .and_then(|length| length.parse().ok())
            .unwrap_or(0);
        Some(Self {
            method: method.to_owned(),
            target: target.to_owned(),
            sequence: headers.get("cseq").copied().unwrap_or("0").to_owned(),
            body: body.get(..length)?.to_owned(),
        })
    }
}

async fn answer(
    host: &Host<'_>,
    orders: &mpsc::UnboundedSender<Order>,
    mut stream: TcpStream,
    tv: IpAddr,
) -> std::io::Result<()> {
    let mut received = Vec::new();
    let request = loop {
        let mut limited = (&mut stream).take(REQUEST - received.len() as u64);
        if limited.read_buf(&mut received).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(request) = Request::parse(&String::from_utf8_lossy(&received)) {
            break request;
        }
    };
    tracing::debug!(%tv, method = request.method, target = request.target, "a TV sets up");
    let answer = if request.method == "PLAY" {
        Answer {
            refused: !play(host, orders, tv).await,
            ..Answer::default()
        }
    } else {
        host.with_pending(tv, |pending, codec| set_up(pending, &request, codec))
            .unwrap_or_else(Answer::refusal)
    };
    stream
        .write_all(answer.text(&request.sequence).as_bytes())
        .await?;
    // The TV takes the end of the connection for the end of the answer.
    stream.shutdown().await
}

/// Orders the stream the TV at `tv` has set up; returns whether it is there for the TV.
async fn play(host: &Host<'_>, orders: &mpsc::UnboundedSender<Order>, tv: IpAddr) -> bool {
    let Some(stream) = host.take_set_up(tv) else {
        return false;
    };
    let (playing, played) = oneshot::channel();
    let launched = Order::Launched(Launched { stream, playing });
    orders.send(launched).is_ok() && played.await.is_ok()
}

/// What answers a request.
#[derive(Debug, Default)]
struct Answer {
    refused: bool,
    headers: Vec<String>,
    body: String,
}

impl Answer {
    fn refusal() -> Self {
        Self {
            refused: true,
            ..Self::default()
        }
    }

    fn text(self, sequence: &str) -> String {
        let status = if self.refused {
            "400 Bad Request"
        } else {
            "200 OK"
        };
        let mut lines = vec![format!("RTSP/1.0 {status}"), format!("CSeq: {sequence}")];
        lines.extend(self.headers);
        lines.push(format!("Content-Length: {}", self.body.len()));
        lines.extend([String::new(), self.body]);
        lines.join("\r\n")
    }
}

/// Takes the next step to the stream that is `pending`, of video in `codec`.
fn set_up(pending: &mut Pending, request: &Request, codec: Option<Codec>) -> Answer {
    let ok = |headers| Answer {
        headers,
        ..Answer::default()
    };
    let launch = &pending.launch;
    match request.method.as_str() {
        "OPTIONS" => ok(vec![
            "Public: OPTIONS DESCRIBE SETUP ANNOUNCE PLAY".to_owned(),
        ]),
        "DESCRIBE" => Answer {
            body: describe(codec),
            ..Answer::default()
        },
        "SETUP" => {
            let stream = request.target.trim_start_matches("streamid=");
            let text = |ping: &[u8]| String::from_utf8_lossy(ping).into_owned();
            let (port, header, value) = match stream.split('/').next() {
                Some("video") => (VIDEO_PORT, "Ping-Payload", text(&launch.video_ping)),
                Some("audio") => (AUDIO_PORT, "Ping-Payload", text(&launch.audio_ping)),
                Some("control") => (CONTROL_PORT, "Connect-Data", launch.connect.to_string()),
                _ => return Answer::refusal(),
            };
            ok(vec![
                "Session: JetKVM;timeout = 90".to_owned(),
                format!("Transport: server_port={port}"),
                format!("X-SS-{header}: {value}"),
            ])
        }
        "ANNOUNCE" => match announced(&request.body, codec) {
            Ok(format) => {
                pending.format = Some(format);
                Answer::default()
            }
            Err(reason) => {
                tracing::warn!(tv = %launch.tv, reason, "the TV cannot play the stream");
                Answer::refusal()
            }
        },
        _ => Answer::refusal(),
    }
}

/// What the TV may choose from, in the terms of its protocol.
fn describe(codec: Option<Codec>) -> String {
    // The TV recognizes H.265 by its parameter sets, and expects H.264 without them.
    let parameter_sets = if codec == Some(Codec::H264) {
        ""
    } else {
        "sprop-parameter-sets=AAAAAU"
    };
    formatdoc! {"
        a=x-ss-general.featureFlags:0
        a=x-ss-general.encryptionSupported:{ENCRYPT_ALL}
        a=x-ss-general.encryptionRequested:{ENCRYPT_ALL}
        {parameter_sets}
    "}
}

/// Reads what the TV wants, and checks that it is what there is.
fn announced(body: &str, codec: Option<Codec>) -> Result<Format, &'static str> {
    let attributes: HashMap<_, _> = body
        .lines()
        .filter_map(|line| line.strip_prefix("a=")?.split_once(':'))
        .map(|(name, value)| (name, value.trim()))
        .collect();
    let number = |name: &str| attributes.get(name).and_then(|value| value.parse().ok());
    let wanted = match number("x-nv-vqos[0].bitStreamFormat") {
        Some(0) => Codec::H264,
        Some(1) => Codec::H265,
        _ => return Err("it asks for a codec this computer does not know"),
    };
    if codec.is_some_and(|codec| codec != wanted) {
        return Err("it does not play the codec the JetKVM sends");
    }
    if number("x-ss-general.encryptionEnabled").unwrap_or(0) & ENCRYPT_ALL != ENCRYPT_ALL {
        return Err("its Moonlight is too old to encrypt the stream");
    }
    let size = |name| number(name).and_then(|value| usize::try_from(value).ok());
    Ok(Format {
        codec: wanted,
        packet_size: size("x-nv-video[0].packetSize")
            .filter(|size| PACKET_SIZES.contains(size))
            .ok_or("it wants packets of an impossible size")?,
        minimum_parity: size("x-nv-vqos[0].fec.minRequiredFecPackets").unwrap_or(0),
        // The two durations Moonlight uses.
        sound_ms: number("x-nv-aqos.packetDuration")
            .filter(|duration| matches!(duration, 5 | 10))
            .ok_or("it wants sound in packets of another length")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A request is read only once all of it has arrived.
    #[test]
    fn a_request_is_read_whole() {
        let text = [
            "ANNOUNCE streamid=control/13/0 RTSP/1.0",
            "CSeq: 6",
            "Content-length: 4",
            "",
            "a=b\n",
        ]
        .join("\r\n");
        assert_that!(
            Request::parse(&text),
            some(eq(&Request {
                method: "ANNOUNCE".into(),
                target: "streamid=control/13/0".into(),
                sequence: "6".into(),
                body: "a=b\n".into(),
            }))
        );
        for end in [10, 40, text.len() - 1] {
            assert_that!(Request::parse(&text[..end]), none());
        }
    }

    fn announcement(format: u32, encryption: u32) -> String {
        [
            "v=0",
            "a=x-nv-video[0].packetSize:1024 ",
            &format!("a=x-nv-vqos[0].bitStreamFormat:{format} "),
            &format!("a=x-ss-general.encryptionEnabled:{encryption} "),
            "a=x-nv-aqos.packetDuration:5 ",
            "a=x-nv-vqos[0].fec.minRequiredFecPackets:2 ",
        ]
        .join("\r\n")
    }

    /// A TV gets the stream only in the codec there is, and only encrypted.
    #[test]
    fn a_tv_must_take_what_there_is() {
        assert_that!(
            announced(&announcement(1, 7), Some(Codec::H265)),
            ok(eq(Format {
                codec: Codec::H265,
                packet_size: 1024,
                minimum_parity: 2,
                sound_ms: 5,
            }))
        );
        assert_that!(
            announced(&announcement(0, 7), Some(Codec::H265)),
            err(contains_substring("codec"))
        );
        let huge = announcement(1, 7).replace("1024", "9000");
        assert_that!(
            announced(&huge, Some(Codec::H265)),
            err(contains_substring("size"))
        );
        for unencrypted in [0, ENCRYPT_CONTROL, ENCRYPT_CONTROL | ENCRYPT_AUDIO] {
            assert_that!(
                announced(&announcement(1, unencrypted), Some(Codec::H265)),
                err(contains_substring("encrypt"))
            );
        }
    }
}
