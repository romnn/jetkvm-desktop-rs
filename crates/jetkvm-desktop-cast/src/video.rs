//! Sends the pictures to the TV.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use tokio::sync::{Notify, mpsc};

use crate::host::Host;
use crate::packets::{Packetizer, Payload};
use crate::port::Port;
use crate::stream::Stream;
use crate::{Codec, Fed, Picture};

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

/// The pictures from the feed, and the parameter sets they build on.
pub(crate) struct Pictures {
    fed: mpsc::Receiver<Fed<Picture>>,
    /// The codec of the newest one.
    pub(crate) codec: Option<Codec>,
    sets: ParameterSets,
    /// The number of the picture that follows on the last one from the feed.
    next: u64,
}

impl Pictures {
    pub(crate) fn new(fed: mpsc::Receiver<Fed<Picture>>) -> Self {
        Self {
            fed,
            codec: None,
            sets: ParameterSets::default(),
            next: 0,
        }
    }

    /// Takes the next picture from the feed, which is left out unless it is sent.
    pub(crate) async fn next(&mut self, host: &Host<'_>) -> Unit {
        let Some(Fed {
            number,
            item: picture,
        }) = self.fed.recv().await
        else {
            // Whoever feeds it is gone, and the thread about to end.
            return std::future::pending().await;
        };
        let after_drop = number != self.next;
        self.next = number + 1;
        if self.codec.replace(picture.codec) != Some(picture.codec) {
            self.sets = ParameterSets::default();
            host.set_codec(picture.codec);
        }
        Unit {
            slices: self.sets.take_in(&picture.data, picture.codec),
            picture,
            after_drop,
        }
    }
}

/// The next unit from the feed.
pub(crate) struct Unit {
    picture: Picture,
    /// Where its first slice begins, unless it has none and shows nothing.
    slices: Option<usize>,
    /// Whether the feed left out the one before, as it does while the thread is behind.
    after_drop: bool,
}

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
            unit = pictures.next(host) => {
                let Unit { picture, slices, after_drop } = unit;
                if picture.codec != active.codec {
                    tracing::warn!("the JetKVM changed its codec, which ends the TV's stream");
                    return;
                }
                active.note_gaps(picture.contiguous, after_drop);
                // Nothing the TV misses before it is ready counts as sent.
                if active.port.is_ready()
                    && let Some(slices) = slices.and_then(|start| picture.data.get(start..))
                {
                    let keyframe = picture.keyframe.then(|| pictures.sets.keyframe(slices));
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

/// The start code in front of each unit.
const START: [u8; 4] = [0, 0, 0, 1];

/// The newest parameter sets of the video, by the type of their units.
///
/// Moonlight takes a picture for a keyframe only when it begins with its parameter sets, and
/// when the first datagram also holds the start of the picture itself.
/// They may arrive as a unit of their own before the keyframe, and some encoders put a delimiter
/// in front, or a long note about themselves in between.
#[derive(Debug, Default)]
struct ParameterSets(BTreeMap<u8, Vec<u8>>);

impl ParameterSets {
    /// Takes in the sets of an access unit, and returns where the header of its first slice is,
    /// or `None` when it has no picture.
    fn take_in(&mut self, unit: &[u8], codec: Codec) -> Option<usize> {
        // Start codes also come without the first zero.
        let next = |from: usize| {
            let mut runs = unit.get(from..)?.windows(3);
            Some(from + runs.position(|bytes| bytes == [0, 0, 1])? + 3)
        };
        let mut newest = BTreeMap::<u8, Vec<u8>>::new();
        let mut start = next(0);
        let slices = loop {
            let Some(begin) = start else {
                break None;
            };
            let header = unit.get(begin).copied().unwrap_or(0);
            let (kind, sets, pictures) = match codec {
                Codec::H264 => (header & 0x1f, 7..=8, 1..=5),
                Codec::H265 => (header >> 1 & 0x3f, 32..=34, 0..=31),
            };
            if pictures.contains(&kind) {
                break Some(begin);
            }
            start = next(begin);
            if sets.contains(&kind) {
                let end = start.map_or(unit.len(), |next| next - 3);
                let set = newest.entry(kind).or_default();
                set.extend(START);
                set.extend(unit.get(begin..end).unwrap_or_default());
                // The first zero of a longer start code, which no unit ends with.
                while set.pop_if(|last| *last == 0).is_some() {}
            }
        };
        self.0.extend(newest);
        slices
    }

    /// Returns the keyframe with `slices` as Moonlight needs it.
    fn keyframe(&self, slices: &[u8]) -> Vec<u8> {
        let mut unit = self.0.values().flatten().copied().collect::<Vec<_>>();
        unit.extend(START);
        unit.extend(slices);
        unit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Takes in `units`, and returns the last one as a keyframe.
    fn keyframe(units: &[&[u8]], codec: Codec) -> Option<Vec<u8>> {
        let mut sets = ParameterSets::default();
        let slices = units.iter().map(|unit| sets.take_in(unit, codec));
        let start = slices.last()??;
        Some(sets.keyframe(units.last()?.get(start..)?))
    }

    /// What an encoder adds before a keyframe's picture goes, apart from the parameter sets, and
    /// every unit in front has a long start code.
    #[test]
    fn a_keyframe_begins_with_its_parameter_sets_and_its_picture() {
        // A delimiter, two parameter sets, a note, and two slices.
        let h265 = [
            0, 0, 0, 1, 0x46, 1, 0x50, 0, 0, 0, 1, 0x40, 1, 7, 0, 0, 1, 0x42, 1, 8, 0, 0, 1, 0x4e,
            1, 5, 5, 0, 0, 1, 0x28, 1, 9, 0, 0, 0, 1, 0x28, 1, 9,
        ];
        let plain = [
            0, 0, 0, 1, 0x40, 1, 7, 0, 0, 0, 1, 0x42, 1, 8, 0, 0, 0, 1, 0x28, 1, 9, 0, 0, 0, 1,
            0x28, 1, 9,
        ];
        assert_that!(keyframe(&[&h265], Codec::H265), some(eq(&plain)));
        assert_that!(keyframe(&[&plain], Codec::H265), some(eq(&plain)));

        let h264 = [
            0, 0, 1, 9, 0xf0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 6, 5, 0, 0, 1, 0x65, 3,
        ];
        let plain = [
            0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3,
        ];
        assert_that!(keyframe(&[&h264], Codec::H264), some(eq(&plain)));
    }

    /// The parameter sets may come before the keyframe, and a new one replaces only its own kind.
    #[test]
    fn a_keyframe_gets_the_newest_parameter_sets() {
        let sets = [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2];
        let newer = [0, 0, 0, 1, 0x68, 4];
        let picture = [0, 0, 0, 1, 0x65, 3];
        assert_that!(
            keyframe(&[&sets, &newer, &picture], Codec::H264),
            some(eq(&[
                0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 4, 0, 0, 0, 1, 0x65, 3
            ]))
        );
        // Without a slice there is nothing to show.
        assert_that!(keyframe(&[&picture, &sets], Codec::H264), none());
        assert_that!(keyframe(&[&[]], Codec::H264), none());
    }
}
