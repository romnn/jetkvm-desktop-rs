//! Sends the pictures to the TV.

use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::moonlight::host::Host;
use crate::moonlight::packets::{Packetizer, Payload};
use crate::moonlight::port::Port;
use crate::moonlight::stream::Stream;
use crate::pictures::{Pictures, Unit};
use crate::{Codec, Picture};

/// How long a TV waits at least between two pictures it asks for to start at, at first and at
/// most.
///
/// Each one makes the JetKVM hold back its pictures until it sent it, which pauses the
/// computer's own view for some 300 ms, so a TV on a bad network may not do that all the time.
/// A TV that starts asks again soon, as it drops what arrives before its decoder is ready.
const FIRST_REFRESH: Duration = Duration::from_secs(1);
const LAST_REFRESH: Duration = Duration::from_secs(10);

/// How long the keyframe may take that whoever feeds the pictures asked for after a gap in them.
///
/// Asking for another one meanwhile would pause the computer's view a second time.
const SOURCE_REFRESH: Duration = Duration::from_secs(3);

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
    /// Whether the TV has every picture the next one builds on.
    current: bool,
    /// When it may ask for a picture to start at again, and how long it waits after that.
    next_refresh: Instant,
    refresh_pause: Duration,
}

impl Active {
    /// Notes what is missing before the next unit: at its source unless it is `contiguous`, or
    /// `after_drop` because the feed left out the one before.
    fn note_gaps(&mut self, contiguous: bool, after_drop: bool) {
        if !contiguous && self.current {
            self.next_refresh = self.next_refresh.max(Instant::now() + SOURCE_REFRESH);
        }
        self.current &= contiguous && !after_drop;
    }

    /// Asks for a picture to start at while the TV needs one, unless it asked just before.
    fn ask(&mut self, host: &Host<'_>) {
        let now = Instant::now();
        if self.port.is_ready() && !self.current && now >= self.next_refresh {
            self.next_refresh = now + self.refresh_pause;
            self.refresh_pause = (self.refresh_pause * 2).min(LAST_REFRESH);
            host.want_keyframe();
        }
    }
}

/// Sends the pictures to the TV until they change their codec.
pub(crate) async fn play(
    host: &Host<'_>,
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
        current: false,
        next_refresh: Instant::now(),
        refresh_pause: FIRST_REFRESH,
    };
    loop {
        tokio::select! {
            () = active.port.pinged() => active.ask(host),
            () = refresh.notified() => {
                active.current = false;
                active.ask(host);
            }
            unit = pictures.next() => {
                let Unit { picture, slices, after_drop } = unit;
                if picture.codec != active.codec {
                    host.set_codec(picture.codec);
                    tracing::warn!("the JetKVM changed its codec, which ends the TV's stream");
                    return;
                }
                active.note_gaps(picture.contiguous, after_drop);
                // Nothing the TV misses before it is ready counts as sent.
                if active.port.is_ready()
                    && let Some(slices) = slices.and_then(|start| picture.data.get(start..))
                {
                    let keyframe = picture.keyframe.then(|| pictures.keyframe(slices));
                    send(host, &mut active, &picture, keyframe.as_deref()).await;
                }
            }
        }
    }
}

/// Sends a picture, in the form of `keyframe` if it is one.
async fn send(host: &Host<'_>, active: &mut Active, picture: &Picture, keyframe: Option<&[u8]>) {
    active.current |= picture.keyframe;
    if !active.current {
        active.ask(host);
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
            active.current = false;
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
            active.current = false;
            return;
        }
    }
    tracing::trace!(
        datagrams = count,
        keyframe = picture.keyframe,
        packed_ms = format_args!("{:.2}", packed.as_secs_f64() * 1000.0),
        sent_ms = format_args!("{:.2}", picture.received.elapsed().as_secs_f64() * 1000.0),
        "sent a picture to the TV"
    );
}
