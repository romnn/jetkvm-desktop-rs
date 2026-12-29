//! Sends the pictures to the TV.

use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::moonlight::packets::{Packetizer, Payload};
use crate::moonlight::port::Port;
use crate::moonlight::stream::Stream;
use crate::pictures::{Pictures, Unit};
use crate::refresh::Refresh;
use crate::report::Report;
use crate::{Codec, Picture};

/// How many datagrams go out at once before the network gets a moment to pass them on, as a
/// burst of a whole keyframe overflows the queue of a Wi-Fi access point.
const BURST: usize = 64;
const BURST_PAUSE: Duration = Duration::from_millis(1);

/// The stream being sent.
struct Active {
    codec: Codec,
    port: Port,
    packetizer: Packetizer,
    started: Instant,
    refresh: Refresh,
}

impl Active {
    /// Asks for a picture to start at while the TV needs one, unless it asked just before.
    fn ask(&mut self, report: &Report<'_>) {
        if self.port.is_ready() && self.refresh.is_due() {
            report.want_keyframe();
        }
    }
}

/// Sends the pictures to the TV until they change their codec.
pub(crate) async fn play(
    report: &Report<'_>,
    stream: &Stream,
    port: Port,
    pictures: &mut Pictures,
    refresh: &Notify,
) {
    let Stream { launch, format } = stream;
    let packetizer = Packetizer::new(&launch.key, format.packet_size, format.minimum_parity);
    let Some(packetizer) = packetizer else {
        return;
    };
    let mut active = Active {
        codec: format.codec,
        port,
        packetizer,
        started: Instant::now(),
        refresh: Refresh::new(),
    };
    loop {
        tokio::select! {
            () = active.port.pinged() => active.ask(report),
            () = refresh.notified() => {
                active.refresh.lose();
                active.ask(report);
            }
            unit = pictures.next() => {
                let Unit { picture, slices, after_drop } = unit;
                if picture.codec != active.codec {
                    tracing::warn!("the JetKVM changed its codec, which ends the TV's stream");
                    return;
                }
                active.refresh.note_gaps(picture.contiguous, after_drop);
                // Nothing the TV misses before it is ready counts as sent.
                if active.port.is_ready()
                    && let Some(slices) = slices.and_then(|start| picture.data.get(start..))
                {
                    let keyframe = picture.keyframe.then(|| pictures.keyframe(slices));
                    send(report, &mut active, &picture, keyframe.as_deref()).await;
                }
            }
        }
    }
}

/// Sends a picture, in the form of `keyframe` if it is one.
async fn send(
    report: &Report<'_>,
    active: &mut Active,
    picture: &Picture,
    keyframe: Option<&[u8]>,
) {
    if picture.keyframe {
        active.refresh.start();
    }
    if !active.refresh.is_current() {
        active.ask(report);
        return;
    }
    let since = picture.received.saturating_duration_since(active.started);
    let ticks = since.as_micros() * 9 / 100;
    let payload = Payload {
        data: keyframe.unwrap_or(&picture.data),
        keyframe: picture.keyframe,
        // The clock wraps, as RTP's does.
        timestamp: u32::try_from(ticks & u128::from(u32::MAX)).unwrap_or(0),
    };
    let datagrams = match active.packetizer.picture(payload) {
        Ok(datagrams) => datagrams,
        Err(err) => {
            tracing::warn!(%err, bytes = picture.data.len(), "a picture does not reach the TV");
            active.refresh.lose();
            return;
        }
    };
    let count = datagrams.len();
    let packed = picture.received.elapsed();
    for (index, datagram) in datagrams.iter().enumerate() {
        if index > 0 && index % BURST == 0 {
            tokio::time::sleep(BURST_PAUSE).await;
        }
        if let Err(err) = active.port.send(datagram).await {
            tracing::debug!(%err, "sending to the TV failed");
            active.refresh.lose();
            return;
        }
    }
    if picture.keyframe {
        report.started(picture.received);
    }
    tracing::trace!(
        datagrams = count,
        keyframe = picture.keyframe,
        packed_ms = format_args!("{:.2}", packed.as_secs_f64() * 1000.0),
        sent_ms = format_args!("{:.2}", picture.received.elapsed().as_secs_f64() * 1000.0),
        "sent a picture to the TV"
    );
}
