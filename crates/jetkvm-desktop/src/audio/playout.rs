//! The playback buffer: one adaptive reserve of decoded audio between the network and the
//! output.
//!
//! The player decodes each packet at once and writes it, resampled to the output's rate by
//! a short sinc filter, into a ring that the output's callback reads.
//! What the ring holds when a packet arrives is the reserve that covers network jitter, and
//! also the latency the buffer adds, so the player keeps it near a target:
//!
//! - A stream that starts, or resumes after the device was silent, is primed with silence
//!   up to the target.
//! - A packet lost in a short gap is replaced by silence as long as the gap, less the
//!   silence the output already played while it waited.
//! - The target grows by 20 ms when the output ran dry in a running stream, and shrinks by
//!   5 ms after 20 seconds without that, between 20 ms and 100 ms.
//! - The device's and the output's sample clocks differ slightly, so the resampling ratio
//!   follows the smoothed reserve by at most ±0.1%, and audio too far behind is skipped.
//!   Skipping also ends the delay after a stall whose audio arrives in a burst.
//!   Audio that comes later for good just plays later.
//! - A packet that waited longer than the largest reserve since it arrived, as while the
//!   player stalled, is dropped before decoding, and the stream starts over after it.
//!
//! The callback moves samples and updates atomics without allocating, logging or waiting.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio};
use rtrb::{Consumer, Producer, RingBuffer};
use rubato::ResamplerConstructionError;

use super::SessionAudio;
use super::codec::Decoder;
use super::echo::RenderStream;
use super::resample::Resampler;

/// The gain of playback, about −12 dB, so the target's audio starts at a moderate volume.
const GAIN: f32 = 0.25;

/// The reserve a stream starts with.
const START_TARGET: Duration = Duration::from_millis(40);

/// The smallest reserve.
const MIN_TARGET: Duration = Duration::from_millis(20);

/// The largest reserve, which is also the longest a packet may have waited since it
/// arrived and still be played.
const MAX_TARGET: Duration = Duration::from_millis(100);

/// How much audio the ring holds at most.
/// A stalled network hands over what it held at once, and what does not fit is the newest.
const RING: Duration = Duration::from_secs(1);

/// How much the reserve grows after the output ran dry in a running stream.
const TARGET_STEP_UP: Duration = Duration::from_millis(20);

/// How much the reserve shrinks after [`STABLE`] without running dry.
const TARGET_STEP_DOWN: Duration = Duration::from_millis(5);

/// How long the output must not run dry before the reserve shrinks.
const STABLE: Duration = Duration::from_secs(20);

/// How far beyond the target the smoothed reserve may grow before the oldest audio is
/// skipped down to the target.
const SKIP_MARGIN: Duration = Duration::from_millis(20);

/// The longest loss concealed with silence; a longer one starts the stream over.
const MAX_CONCEALED: Duration = Duration::from_millis(100);

/// How far behind the timeline a packet may be and still count as late; one further back
/// starts the stream over, as from a device whose clock started again.
const MAX_LATE: Duration = Duration::from_secs(1);

/// The weight of each new reserve measurement in the smoothed reserve.
const SMOOTHING: f64 = 1.0 / 16.0;

/// How far the resampling ratio may stray from the nominal one to follow the output's clock.
const MAX_ADJUSTMENT: f64 = 0.001;

/// How strongly the ratio follows the reserve's distance from the target: 10 ms away
/// reaches the largest adjustment.
const ADJUSTMENT_PER_SECOND: f64 = MAX_ADJUSTMENT / 0.010;

/// What the player and the output's callback share, all of it atomic.
///
/// Frames are counted from the stream's start: the player writes them in order, and the
/// callback takes them in order.
#[derive(Debug, Default)]
pub struct Shared {
    /// Frames the callback took from the ring, played or skipped.
    taken: AtomicU64,
    /// The frame the callback is to skip to, dropping every one before it unplayed.
    skip_to: AtomicU64,
    /// Frames the callback skipped.
    skipped: AtomicU64,
    /// Frames of silence the callback played because the ring was empty.
    starved: AtomicU64,
    /// How often the output has asked for frames since it opened.
    requests: AtomicU64,
    /// Whether the callback plays silence instead of the audio, which it still drains.
    muted: AtomicBool,
    /// Whether the output reported a failure.
    failed: AtomicBool,
}

impl Shared {
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    /// Records that the output failed, for the player to report and act on; safe to call
    /// from the output's real-time thread.
    #[cfg_attr(
        not(windows),
        expect(
            dead_code,
            reason = "only the Windows output reports failures by callback"
        )
    )]
    pub fn fail(&self) {
        self.failed.store(true, Ordering::Relaxed);
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }
}

/// The output's end of the ring, which its callback fills each period from.
pub struct Feed {
    stereo: Consumer<[f32; 2]>,
    shared: Arc<Shared>,
    reference: Option<(Arc<SessionAudio>, RenderStream)>,
    /// Frames taken from the ring, as `Shared::taken` publishes them.
    taken: u64,
    /// Output frames written since this feed opened, for detecting reference drops.
    played: u64,
}

impl Feed {
    pub fn with_reference(mut self, audio: Arc<SessionAudio>, rate: u32, opened: Instant) -> Self {
        self.reference = Some((audio, RenderStream { rate, opened }));
        self
    }

    /// The state this feed shares with the player.
    #[cfg_attr(
        not(windows),
        expect(
            dead_code,
            reason = "only the Windows output reports failures by callback"
        )
    )]
    pub fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    /// Fills `output`, interleaved with `channels` channels, with the next frames through
    /// `convert`; silence where the ring runs out.
    ///
    /// The first two channels are left and right, and any others stay silent.
    /// A single one plays both.
    ///
    /// Every sample of `output` is written, a partial frame at its end included, and none
    /// is read.
    pub fn fill<T: Copy>(&mut self, output: &mut [T], channels: usize, convert: impl Fn(f32) -> T) {
        let channels = channels.max(1);
        let frames = output.len() / channels;
        if frames > 0 {
            self.shared.requests.fetch_add(1, Ordering::Relaxed);
        }

        // Audio the player found too far behind goes first, unplayed; the frame to skip to
        // is absolute, so a request that comes after the callback moved on drops only what
        // is still before it.
        let behind = self
            .shared
            .skip_to
            .load(Ordering::Relaxed)
            .saturating_sub(self.taken);
        let skip = usize::try_from(behind)
            .unwrap_or(usize::MAX)
            .min(self.stereo.slots());
        if let Ok(skipped) = self.stereo.read_chunk(skip) {
            skipped.commit_all();
            self.shared
                .skipped
                .fetch_add(skip as u64, Ordering::Relaxed);
        }

        let gain = if self.shared.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            GAIN
        };
        let available = self.stereo.slots().min(frames);
        let mut stereo = self.stereo.read_chunk(available).ok().into_iter().flatten();
        let mut starved = 0_u64;
        let next = || {
            stereo.next().unwrap_or_else(|| {
                starved += 1;
                [0.0; 2]
            })
        };
        let first_frame = self.played;
        self.played += frames as u64;
        let reference = self
            .reference
            .as_ref()
            .and_then(|(audio, stream)| audio.echo.writer(*stream, first_frame));
        if let Some(mut writer) = reference {
            write_output(output, channels, gain, convert, next, |frame| {
                writer.push(frame);
            });
        } else {
            write_output(output, channels, gain, convert, next, |_| {});
        }
        self.taken += (skip + available) as u64;
        self.shared.taken.store(self.taken, Ordering::Relaxed);
        if starved > 0 {
            self.shared.starved.fetch_add(starved, Ordering::Relaxed);
        }
    }
}

fn write_output<T: Copy>(
    output: &mut [T],
    channels: usize,
    gain: f32,
    convert: impl Fn(f32) -> T,
    mut next: impl FnMut() -> [f32; 2],
    mut reference: impl FnMut([f32; 2]),
) {
    let mut frames = output.chunks_exact_mut(channels);
    for frame in &mut frames {
        let [left, right] = next();
        if let [only] = frame {
            let mono = f32::midpoint(left, right) * gain;
            *only = convert(mono);
            reference([mono, mono]);
        } else {
            let stereo = [left * gain, right * gain];
            let samples = stereo.into_iter().chain(std::iter::repeat(0.0));
            for (output, sample) in frame.iter_mut().zip(samples) {
                *output = convert(sample);
            }
            reference(stereo);
        }
    }
    frames.into_remainder().fill(convert(0.0));
}

/// How the playback buffer fared, for the status and the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Times the output ran dry in a running stream.
    pub underruns: u64,
    /// Frames of silence played in place of lost packets.
    pub concealed: u64,
    /// Frames skipped because they were too far behind.
    pub skipped: u64,
    /// Packets dropped because their place on the timeline had already been played.
    pub late: u64,
    /// Packets dropped because they waited too long since they arrived.
    pub stale: u64,
    /// Times a stream started, or resumed after the device was silent, a long loss or
    /// stale packets.
    pub starts: u64,
    /// Frames lost because the ring was full.
    pub overflowed: u64,
}

/// Where a packet falls relative to the audio already written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    /// The first packet, or one after the device was silent or a loss too long to conceal:
    /// the stream starts over.
    Start,
    /// The packet that was due.
    Next,
    /// A packet after a loss of this many input samples.
    AfterLoss(u64),
}

/// The player's end of the ring, which keeps the reserve near its target.
pub struct Playout {
    ring: Producer<[f32; 2]>,
    shared: Arc<Shared>,
    /// The output's frames per second.
    rate: u32,
    /// Frames written to the ring since the stream's start.
    written: u64,
    decoder: Decoder,
    resampler: Resampler,
    /// Where the next packet is due on the input timeline, while a stream plays.
    next: Option<u64>,
    /// The reserve aimed at, in output frames, within the bounds.
    target: u64,
    /// The reserve as packets arrive, smoothed, in output frames.
    level: f64,
    /// Since when the output has not run dry in a running stream.
    stable_since: Instant,
    /// The callback's starved frames counted so far.
    starved_seen: u64,
    /// Decoded frames of the current packet, kept to reuse its allocation.
    decoded: Vec<[f32; 2]>,
    counts: Counts,
}

impl Playout {
    /// Prepares conversion and the buffer for an output that plays `rate` frames per second.
    pub fn new(
        codec: AudioCodec,
        rate: u32,
        muted: bool,
        now: Instant,
    ) -> Result<(Self, Feed), ResamplerConstructionError> {
        let resampler = Resampler::new(codec.sample_rate(), rate)?;
        let capacity = usize::try_from(frames(RING, rate)).unwrap_or(usize::MAX);
        let (ring, stereo) = RingBuffer::new(capacity);
        let shared = Arc::new(Shared::default());
        shared.set_muted(muted);
        let playout = Self {
            ring,
            shared: Arc::clone(&shared),
            rate,
            written: 0,
            decoder: Decoder::new(codec),
            resampler,
            next: None,
            target: frames(START_TARGET, rate),
            level: 0.0,
            stable_since: now,
            starved_seen: 0,
            decoded: Vec::new(),
            counts: Counts::default(),
        };
        let feed = Feed {
            stereo,
            shared,
            reference: None,
            taken: 0,
            played: 0,
        };
        Ok((playout, feed))
    }

    /// The state the buffer shares with the output's callback.
    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    pub fn counts(&self) -> Counts {
        Counts {
            skipped: self.shared.skipped.load(Ordering::Relaxed),
            ..self.counts
        }
    }

    /// The reserve aimed at.
    pub fn target(&self) -> Duration {
        duration(self.target, self.rate)
    }

    /// The smoothed reserve.
    pub fn level(&self) -> Duration {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the reserve is a positive number of frames far below u64's range"
        )]
        let level = self.level.max(0.0) as u64;
        duration(level, self.rate)
    }

    /// Decodes `packet` and writes it to the ring, which the packet's time on the stream
    /// decides how.
    pub fn push(
        &mut self,
        packet: &EncodedAudio,
        now: Instant,
    ) -> Result<(), ResamplerConstructionError> {
        // The reserve counts from the packet's arrival, so time it waited in str0m's
        // reordering window or in the queue to the player counts as reserve already used.
        let waited = now.saturating_duration_since(packet.received);
        if waited > MAX_TARGET {
            // Played now, it would come later than any reserve allows; what follows it
            // starts the stream over.
            self.counts.stale += 1;
            self.next = None;
            return Ok(());
        }
        let waited = frames(waited, self.rate);
        let starved_total = self.shared.starved.load(Ordering::Relaxed);
        let starved = starved_total.saturating_sub(self.starved_seen);
        self.starved_seen = starved_total;

        let codec = packet.codec;
        let input_rate = codec.sample_rate();
        if self.decoder.codec() != codec {
            self.resampler = Resampler::new(input_rate, self.rate)?;
            self.decoder = Decoder::new(codec);
            self.next = None;
        }
        // A late packet never reaches the decoder, whose state follows the stream.
        let Some(placement) = place(self.next, packet, input_rate) else {
            self.counts.late += 1;
            return Ok(());
        };
        self.decoded.clear();
        self.decoder.decode(&packet.data, &mut self.decoded);

        match placement {
            Placement::Start => {
                self.counts.starts += 1;
                self.resampler.reset();
                self.prime(waited);
            }
            Placement::Next if starved > 0 => {
                // The output ran dry waiting for a packet that was due: the reserve was too
                // small for this network's jitter.
                self.counts.underruns += 1;
                self.target = (self.target + frames(TARGET_STEP_UP, self.rate))
                    .min(frames(MAX_TARGET, self.rate));
                self.stable_since = now;
            }
            Placement::Next => {}
            Placement::AfterLoss(missing) => {
                // The output already played silence for part of the gap while it waited.
                let silence = (missing * u64::from(self.rate) / u64::from(input_rate))
                    .saturating_sub(starved);
                self.counts.concealed += silence;
                self.write_silence(silence);
            }
        }
        self.regulate(waited, now);
        let Self {
            resampler,
            decoded,
            ring,
            counts,
            written,
            ..
        } = self;
        resampler.process(decoded, |frame| {
            if ring.push(frame).is_ok() {
                *written += 1;
            } else {
                counts.overflowed += 1;
            }
        });
        self.next = Some(packet.position + self.decoded.len() as u64);
        Ok(())
    }

    /// Fills the ring with silence up to the target, less the frames the packet `waited`
    /// since it arrived, or skips what lies beyond.
    fn prime(&mut self, waited: u64) {
        let occupancy = self.occupancy();
        let aim = self.target.saturating_sub(waited);
        if occupancy < aim {
            self.write_silence(aim - occupancy);
        } else {
            self.skip_to(aim);
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "the target is a few thousand frames, far below f64's exact range"
        )]
        let target = self.target as f64;
        self.level = target;
    }

    /// Measures the reserve as a packet that `waited` frames since it arrived is about to be
    /// written, and trims the target, the resampling ratio and the reserve after it.
    fn regulate(&mut self, waited: u64, now: Instant) {
        if now.duration_since(self.stable_since) >= STABLE {
            self.target = self
                .target
                .saturating_sub(frames(TARGET_STEP_DOWN, self.rate))
                .max(frames(MIN_TARGET, self.rate));
            self.stable_since = now;
        }

        #[expect(
            clippy::cast_precision_loss,
            reason = "frame counts of the ring are far below f64's exact range"
        )]
        let (occupancy, target, margin) = (
            (self.occupancy() + waited) as f64,
            self.target as f64,
            frames(SKIP_MARGIN, self.rate) as f64,
        );
        self.level += (occupancy - self.level) * SMOOTHING;
        if self.level > target + margin {
            // Too far behind for the ratio to catch up soon: the oldest audio goes.
            self.skip_to(self.target.saturating_sub(waited));
            self.level = target;
        }
        let distance = (self.level - target) / f64::from(self.rate);
        let adjustment = (distance * ADJUSTMENT_PER_SECOND).clamp(-MAX_ADJUSTMENT, MAX_ADJUSTMENT);
        self.resampler.set_adjustment(adjustment);
    }

    /// Returns the frames written that the callback will still play.
    fn occupancy(&self) -> u64 {
        let taken = self.shared.taken.load(Ordering::Relaxed);
        let skip_to = self.shared.skip_to.load(Ordering::Relaxed);
        self.written.saturating_sub(taken.max(skip_to))
    }

    fn write_silence(&mut self, frames: u64) {
        for _ in 0..frames {
            if self.ring.push([0.0; 2]).is_ok() {
                self.written += 1;
            } else {
                self.counts.overflowed += 1;
            }
        }
    }

    /// Asks the callback to skip the oldest audio, leaving the newest `kept` frames written
    /// so far.
    fn skip_to(&self, kept: u64) {
        self.shared
            .skip_to
            .fetch_max(self.written.saturating_sub(kept), Ordering::Relaxed);
    }
}

/// Decides where `packet` falls when the next one is due at `next`, for a codec of
/// `input_rate` samples per second; `None` when its place was played already.
///
/// The device moves its clock on after more than 100 ms of silence while its sequence
/// numbers stay contiguous, so a jump without missing packets is resumed audio.
fn place(next: Option<u64>, packet: &EncodedAudio, input_rate: u32) -> Option<Placement> {
    let Some(next) = next else {
        return Some(Placement::Start);
    };
    let position = packet.position;
    if position < next {
        let late = next - position <= frames(MAX_LATE, input_rate);
        return (!late).then_some(Placement::Start);
    }
    let missing = position - next;
    Some(if missing == 0 {
        Placement::Next
    } else if packet.contiguous || missing > frames(MAX_CONCEALED, input_rate) {
        Placement::Start
    } else {
        Placement::AfterLoss(missing)
    })
}

/// The frames `duration` lasts at `rate` frames per second.
fn frames(duration: Duration, rate: u32) -> u64 {
    u64::try_from(duration.as_micros() * u128::from(rate) / 1_000_000).unwrap_or(u64::MAX)
}

/// How long `frames` last at `rate` frames per second.
fn duration(frames: u64, rate: u32) -> Duration {
    Duration::from_micros(frames * 1_000_000 / u64::from(rate.max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The output's rate in the simulations.
    const OUTPUT_RATE: u32 = 48_000;

    /// The frames a simulated callback asks for unless a test says otherwise, 10 ms.
    const PERIOD: usize = 480;

    /// The samples of one 20 ms PCMU packet, which is also its step on the timeline.
    const PACKET: u64 = 160;

    /// What happens to the packet the device sends `index`-th, 20 ms after the one before.
    #[derive(Debug, Clone, Copy)]
    enum Fate {
        /// It arrives after this many milliseconds on the network, and the player takes it
        /// at once.
        Arrives(f64),
        /// It arrives after `network` milliseconds, and the player takes it `waiting`
        /// milliseconds later, as when str0m or the player held it.
        Waits { network: f64, waiting: f64 },
        /// It never arrives.
        Lost,
        /// The device sends nothing then: its audio was silent.
        Silent,
    }

    /// How long after the device sent a packet it plays: its time on the network and
    /// waiting for the player, and behind the audio in front of it.
    #[derive(Debug, Clone, Copy)]
    struct Measured {
        /// When the player took the packet, in seconds.
        time: f64,
        /// The wait, in milliseconds.
        delay: f64,
        /// The target as the player took it, in milliseconds.
        target: f64,
    }

    /// A packet as the player takes it, with its times in nanoseconds.
    #[derive(Debug, Clone, Copy)]
    struct Delivery {
        sent: f64,
        arrived: f64,
        taken: f64,
        position: u64,
        contiguous: bool,
    }

    /// Replays a stream against a playback buffer and an output whose clock runs `drift`
    /// parts per million fast, all in simulated time.
    struct Simulation {
        start: Instant,
        playout: Playout,
        feed: Feed,
        /// The frames each callback asks for, by its count, which sets when the next comes.
        periods: Box<dyn Fn(u64) -> usize>,
        callbacks: u64,
        /// Nanoseconds one frame lasts on the output's clock, in the device's time.
        frame_time: f64,
        next_callback: f64,
        output: Vec<f32>,
        measured: Vec<Measured>,
    }

    impl Simulation {
        fn new(drift_ppm: f64) -> Result<Self, ResamplerConstructionError> {
            Self::with_periods(drift_ppm, |_| PERIOD)
        }

        fn with_periods(
            drift_ppm: f64,
            periods: impl Fn(u64) -> usize + 'static,
        ) -> Result<Self, ResamplerConstructionError> {
            let start = Instant::now();
            let (playout, feed) = Playout::new(AudioCodec::Pcmu, OUTPUT_RATE, false, start)?;
            Ok(Self {
                start,
                playout,
                feed,
                periods: Box::new(periods),
                callbacks: 0,
                frame_time: 1e9 / f64::from(OUTPUT_RATE) / (1.0 + drift_ppm / 1_000_000.0),
                next_callback: 0.0,
                output: Vec::new(),
                measured: Vec::new(),
            })
        }

        /// Runs the output's callbacks up to `time` nanoseconds.
        fn advance_to(&mut self, time: f64) {
            while self.next_callback <= time {
                let frames = (self.periods)(self.callbacks);
                self.callbacks += 1;
                self.output.resize(frames, 0.0);
                self.feed.fill(&mut self.output, 1, |sample| sample);
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "a period is far below f64's exact range"
                )]
                let period = frames as f64 * self.frame_time;
                self.next_callback += period;
            }
        }

        /// Sends `packets` from timeline position `first` with the fate `fate` gives each,
        /// and hands them to the player in the order it takes them.
        fn stream(&mut self, packets: u64, first: u64, fate: impl Fn(u64) -> Fate) {
            // The device numbers only the packets it sends, so a silent stretch skips no
            // sequence number, while its clock moves on.
            let mut deliveries = Vec::new();
            let mut sequence = 0_u64;
            for index in 0..packets {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "packet counts are far below f64's exact range"
                )]
                let sent = index as f64 * 20_000_000.0;
                let (network, waiting) = match fate(index) {
                    Fate::Arrives(network) => (network, 0.0),
                    Fate::Waits { network, waiting } => (network, waiting),
                    Fate::Lost => {
                        sequence += 1;
                        continue;
                    }
                    Fate::Silent => continue,
                };
                let arrived = sent + network * 1e6;
                deliveries.push((
                    sequence,
                    Delivery {
                        sent,
                        arrived,
                        taken: arrived + waiting * 1e6,
                        position: first + index * PACKET,
                        contiguous: false,
                    },
                ));
                sequence += 1;
            }
            deliveries.sort_by(|(_, left), (_, right)| left.taken.total_cmp(&right.taken));
            let mut newest: Option<u64> = None;
            for (sequence, delivery) in deliveries {
                let contiguous = newest.is_none_or(|newest| sequence == newest + 1);
                newest = Some(newest.map_or(sequence, |newest| newest.max(sequence)));
                self.deliver(Delivery {
                    contiguous,
                    ..delivery
                });
            }
        }

        /// Hands the buffer one packet.
        fn deliver(&mut self, delivery: Delivery) {
            let Delivery {
                sent,
                arrived,
                taken,
                position,
                contiguous,
            } = delivery;
            self.advance_to(taken);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "simulated times are positive and far below u64's range"
            )]
            let instant = |time: f64| self.start + Duration::from_nanos(time as u64);
            let packet = EncodedAudio {
                codec: AudioCodec::Pcmu,
                data: vec![0xff; 160].into(),
                position,
                contiguous,
                received: instant(arrived),
            };
            let written = self.playout.written;
            assert_that!(self.playout.push(&packet, instant(taken)), ok(anything()));
            // The packet's own 20 ms, if it was written at all, lie behind the audio in
            // front of it, concealment and priming included.
            if self.playout.written - written >= 950 {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "frame counts are far below f64's exact range"
                )]
                let front = self.playout.occupancy().saturating_sub(960) as f64;
                self.measured.push(Measured {
                    time: taken / 1e9,
                    delay: front / 48.0 + (taken - sent) / 1e6,
                    target: self.playout.target().as_secs_f64() * 1000.0,
                });
            }
        }

        /// The furthest the delay strayed below and above the target from `from` seconds
        /// on, in milliseconds.
        fn distance_from_target(&self, from: f64) -> (f64, f64) {
            self.measured
                .iter()
                .filter(|measured| measured.time >= from)
                .fold((0.0, 0.0), |(below, above), measured| {
                    let distance = measured.delay - measured.target;
                    (f64::min(below, distance), f64::max(above, distance))
                })
        }

        /// The longest delay from `from` seconds on, in milliseconds.
        fn longest_delay(&self, from: f64) -> f64 {
            self.measured
                .iter()
                .filter(|measured| measured.time >= from)
                .map(|measured| measured.delay)
                .fold(0.0, f64::max)
        }
    }

    /// A deterministic pseudo-random number in `0.0..1.0` for packet `index`.
    fn noise(index: u64, seed: u64) -> f64 {
        let mixed = (index ^ seed)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .rotate_left(29)
            .wrapping_mul(0xbf58_476d_1ce4_e5b9);
        #[expect(
            clippy::cast_precision_loss,
            reason = "53 bits of the hash make an exact fraction"
        )]
        let fraction = (mixed >> 11) as f64 / (1_u64 << 53) as f64;
        fraction
    }

    /// Writes `frames` samples of `value` into the ring, as the player would.
    fn write(playout: &mut Playout, frames: u64, value: f32) {
        for _ in 0..frames {
            assert_that!(playout.ring.push([value; 2]), ok(anything()));
            playout.written += 1;
        }
    }

    /// The output callback drains the ring while muted, plays at the gain otherwise, skips
    /// what it is asked to, and plays silence and counts it when the ring runs out.
    #[test]
    fn the_callback_drains_mutes_skips_and_starves() -> googletest::Result<()> {
        let (mut playout, mut feed) =
            Playout::new(AudioCodec::Pcmu, OUTPUT_RATE, true, Instant::now())?;
        write(&mut playout, 4, 1.0);
        let mut output = [9.0_f32; 4];

        // Muted: two frames of two channels play silence, and leave the ring.
        feed.fill(&mut output, 2, |sample| sample);
        assert_that!(output, eq([0.0; 4]));
        assert_that!(playout.occupancy(), eq(2));

        // Unmuted, at the gain, after one frame is skipped; the last frame starves.
        playout.shared().set_muted(false);
        playout.skip_to(1);
        let mut output = [9.0_f32; 4];
        feed.fill(&mut output, 2, |sample| sample);
        assert_that!(output, eq([GAIN, GAIN, 0.0, 0.0]));
        assert_that!(playout.shared().starved.load(Ordering::Relaxed), eq(1));
        assert_that!(playout.shared().requests(), eq(2));
        assert_that!(playout.counts().skipped, eq(1));
        Ok(())
    }

    /// Left and right go to the first two channels, and others stay silent; an output of one
    /// channel plays both sides.
    #[test]
    fn the_callback_keeps_left_and_right_apart() -> googletest::Result<()> {
        let play = |channels: usize| -> Result<_, ResamplerConstructionError> {
            let (mut playout, mut feed) =
                Playout::new(AudioCodec::Pcmu, OUTPUT_RATE, false, Instant::now())?;
            assert_that!(playout.ring.push([1.0, 0.5]), ok(anything()));
            let mut output = vec![9.0_f32; channels];
            feed.fill(&mut output, channels, |sample| sample);
            Ok(output)
        };
        assert_that!(play(1)?, eq(&[0.75 * GAIN]));
        assert_that!(play(2)?, eq(&[GAIN, 0.5 * GAIN]));
        assert_that!(play(4)?, eq(&[GAIN, 0.5 * GAIN, 0.0, 0.0]));
        Ok(())
    }

    #[test]
    fn an_output_with_no_sample_rate_cannot_start() {
        let output = Playout::new(AudioCodec::Opus, 0, false, Instant::now());
        assert_that!(output.is_err(), eq(true));
    }

    /// The callback writes every sample it is handed, a partial frame at the end included,
    /// so an output whose storage starts uninitialized is filled in full.
    #[test]
    fn the_callback_writes_every_sample() -> googletest::Result<()> {
        let (mut playout, mut feed) =
            Playout::new(AudioCodec::Pcmu, OUTPUT_RATE, false, Instant::now())?;
        write(&mut playout, 1, 1.0);
        let mut output = [None; 5];
        feed.fill(&mut output, 2, Some);
        assert_that!(
            output,
            eq([Some(GAIN), Some(GAIN), Some(0.0), Some(0.0), Some(0.0)])
        );
        Ok(())
    }

    /// A skip the player asked for against what it last saw drops only the audio still
    /// before the frame it named, and counts what was dropped, however much the callback
    /// played meanwhile.
    #[test]
    fn a_skip_drops_only_what_is_still_behind() -> googletest::Result<()> {
        let (mut playout, mut feed) =
            Playout::new(AudioCodec::Pcmu, OUTPUT_RATE, false, Instant::now())?;
        write(&mut playout, 10, 1.0);
        let mut output = [0.0_f32; 5];
        feed.fill(&mut output, 1, |sample| sample);

        // The player keeps the newest 4 of the 10 frames: 1 of them is still to be skipped.
        playout.skip_to(4);
        assert_that!(playout.occupancy(), eq(4));
        let mut output = [9.0_f32; 4];
        feed.fill(&mut output, 1, |sample| sample);
        assert_that!(playout.counts().skipped, eq(1));
        assert_that!(output, eq([GAIN; 4]));

        // Asked for once the callback is past it, the skip drops nothing.
        write(&mut playout, 10, 1.0);
        let mut output = [0.0_f32; 8];
        feed.fill(&mut output, 1, |sample| sample);
        playout.skip_to(4);
        assert_that!(playout.occupancy(), eq(2));
        let mut output = [9.0_f32; 2];
        feed.fill(&mut output, 1, |sample| sample);
        assert_that!(output, eq([GAIN; 2]));
        assert_that!(playout.counts().skipped, eq(1));
        Ok(())
    }

    /// A target that a large or irregular output period pushes up stays within its bounds,
    /// and the stream plays without the reserve running away.
    #[test]
    fn large_and_irregular_periods_keep_the_target_bounded() -> googletest::Result<()> {
        for (name, period) in [
            // One request of 120 ms, longer than the largest target
            (
                "oversized",
                Box::new(|callback: u64| if callback == 300 { 5_760 } else { PERIOD })
                    as Box<dyn Fn(u64) -> usize>,
            ),
            // Requests of 5 ms, and of 35 ms every fifth time
            (
                "irregular",
                Box::new(|callback: u64| 240 + 1_440 * usize::from(callback.is_multiple_of(5))),
            ),
        ] {
            let mut simulation = Simulation::with_periods(0.0, period)?;
            simulation.stream(1_500, 0, |_| Fate::Arrives(0.0));
            let target = simulation.playout.target();
            assert_that!(target, ge(MIN_TARGET), "{name}");
            assert_that!(target, le(MAX_TARGET), "{name}");
            assert_that!(simulation.longest_delay(10.0), le(160.0), "{name}");
        }
        Ok(())
    }

    /// Packets the player takes long after they arrived, as when it stalled while opening
    /// the output, are dropped instead of played late, and the stream starts over with the
    /// first fresh one.
    #[test]
    fn a_stalled_player_drops_stale_audio() -> googletest::Result<()> {
        let mut simulation = Simulation::new(0.0)?;
        simulation.stream(1_000, 0, |index| {
            if (300..320).contains(&index) {
                // Held until the player came back at 6.4 s
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "packet counts are far below f64's exact range"
                )]
                let waiting = 400.0 - (index - 300) as f64 * 20.0;
                Fate::Waits {
                    network: 0.0,
                    waiting,
                }
            } else {
                Fate::Arrives(0.0)
            }
        });

        let counts = simulation.playout.counts();
        // The packets that waited more than 100 ms
        assert_that!(counts.stale, eq(15));
        assert_that!(counts.starts, eq(2));
        // Nothing plays later than the largest target after the stall.
        assert_that!(
            simulation.longest_delay(6.3),
            le(MAX_TARGET.as_secs_f64() * 1000.0 + 20.0)
        );
        Ok(())
    }

    /// A clean stream starts at the target and stays within one output period of it, as
    /// the target shrinks to its least, without underruns.
    #[test]
    fn a_clean_stream_plays_at_the_target() -> googletest::Result<()> {
        let mut simulation = Simulation::new(0.0)?;
        simulation.stream(5_000, 0, |_| Fate::Arrives(0.0));

        let (below, above) = simulation.distance_from_target(1.0);
        assert_that!(below, ge(-10.0));
        assert_that!(above, le(10.0));
        let counts = simulation.playout.counts();
        assert_that!(counts.underruns, eq(0));
        assert_that!(counts.starts, eq(1));
        // A minute and a half without trouble shrinks the reserve to its least.
        assert_that!(simulation.playout.target(), eq(MIN_TARGET));
        Ok(())
    }

    /// An output clock that runs `drift` parts per million fast is followed by the ratio alone: the delay
    /// stays near the target, nothing is skipped and the output never runs dry.
    fn follows_clock_drift(drift: f64) -> googletest::Result<()> {
        let mut simulation = Simulation::new(drift)?;
        // Five minutes, long enough for 500 ppm to add 150 ms without correction.
        simulation.stream(15_000, 0, |_| Fate::Arrives(0.0));

        // The delay stays within one output period, plus the 5 ms off the target the
        // ratio needs to follow 500 ppm.
        let (below, above) = simulation.distance_from_target(60.0);
        let counts = simulation.playout.counts();
        assert_that!(below, ge(-20.0));
        assert_that!(above, le(20.0));
        assert_that!(counts.underruns, eq(0));
        assert_that!(counts.skipped, eq(0));
        Ok(())
    }

    // One test for each drift, so that they run beside each other: each takes long.

    #[test]
    fn a_clock_500_ppm_slow_is_followed_without_gaps_or_skips() -> googletest::Result<()> {
        follows_clock_drift(-500.0)
    }

    #[test]
    fn a_clock_100_ppm_slow_is_followed_without_gaps_or_skips() -> googletest::Result<()> {
        follows_clock_drift(-100.0)
    }

    #[test]
    fn a_clock_100_ppm_fast_is_followed_without_gaps_or_skips() -> googletest::Result<()> {
        follows_clock_drift(100.0)
    }

    #[test]
    fn a_clock_500_ppm_fast_is_followed_without_gaps_or_skips() -> googletest::Result<()> {
        follows_clock_drift(500.0)
    }

    /// Jitter of up to 30 ms plays without gaps at a bounded delay.
    #[test]
    fn jitter_plays_at_a_bounded_delay() -> googletest::Result<()> {
        // str0m hands packets over in order, so one held up holds up those behind it.
        let delays: Vec<f64> = (0..3_000)
            .scan(0.0, |previous: &mut f64, index| {
                *previous = f64::max(noise(index, 7) * 30.0, *previous - 20.0);
                Some(*previous)
            })
            .collect();
        let mut simulation = Simulation::new(0.0)?;
        simulation.stream(3_000, 0, |index| {
            Fate::Arrives(
                delays
                    .get(usize::try_from(index).unwrap_or(usize::MAX))
                    .copied()
                    .unwrap_or(0.0),
            )
        });

        let counts = simulation.playout.counts();
        assert_that!(counts.underruns, le(3));
        assert_that!(counts.concealed, eq(0));
        assert_that!(simulation.longest_delay(5.0), le(100.0));
        Ok(())
    }

    /// Lost packets are replaced by silence of their length, so the delay does not change,
    /// and a loss longer than 100 ms starts the stream over.
    #[test]
    fn losses_are_concealed_and_long_ones_restart() -> googletest::Result<()> {
        let mut simulation = Simulation::new(0.0)?;
        simulation.stream(1_500, 0, |index| {
            if noise(index, 3) < 0.05 || (700..710).contains(&index) {
                Fate::Lost
            } else {
                Fate::Arrives(0.0)
            }
        });

        let counts = simulation.playout.counts();
        // About 75 single losses of 20 ms each, at 48 kHz.
        assert_that!(counts.concealed, gt(40 * 960));
        // The ten packets in a row lost 200 ms, which starts over.
        assert_that!(counts.starts, eq(2));
        assert_that!(counts.underruns, eq(0));
        let (below, above) = simulation.distance_from_target(1.0);
        assert_that!(below, ge(-10.0));
        assert_that!(above, le(10.0));
        Ok(())
    }

    /// A packet the player takes after the one behind it is late, and its place is
    /// concealed, while the delay stays at the target.
    #[test]
    fn packets_overtaken_on_the_way_are_concealed() -> googletest::Result<()> {
        let mut simulation = Simulation::new(0.0)?;
        simulation.stream(1_500, 0, |index| match index % 100 {
            // Taken after the next two
            50 => Fate::Arrives(50.0),
            _ => Fate::Arrives(0.0),
        });

        let counts = simulation.playout.counts();
        assert_that!(counts.concealed, eq(15 * 960));
        assert_that!(counts.late, eq(15));
        assert_that!(counts.underruns, eq(0));
        let (below, above) = simulation.distance_from_target(1.0);
        assert_that!(below, ge(-10.0));
        assert_that!(above, le(10.0));
        Ok(())
    }

    /// A packet behind the timeline is late, unless it is so far behind that the device's
    /// clock started again, and a gap of contiguous packets is resumed audio.
    #[test]
    fn packets_are_placed_on_the_timeline() {
        let at = |position, contiguous| EncodedAudio {
            codec: AudioCodec::G722,
            data: vec![0; 160].into(),
            position,
            contiguous,
            received: Instant::now(),
        };
        let next = Some(16_000);
        assert_that!(
            place(None, &at(0, true), 16_000),
            some(eq(Placement::Start))
        );
        assert_that!(
            place(next, &at(16_000, true), 16_000),
            some(eq(Placement::Next))
        );
        // Played already: a duplicate, or a packet str0m let through late
        assert_that!(place(next, &at(15_680, false), 16_000), none());
        // More than a second back: the device's clock started again
        assert_that!(
            place(Some(48_000), &at(0, false), 16_000),
            some(eq(Placement::Start))
        );
        // 40 ms missing, or contiguous after the device's silence
        assert_that!(
            place(next, &at(16_640, false), 16_000),
            some(eq(Placement::AfterLoss(640)))
        );
        assert_that!(
            place(next, &at(16_640, true), 16_000),
            some(eq(Placement::Start))
        );
        // More than 100 ms missing
        assert_that!(
            place(next, &at(20_000, false), 16_000),
            some(eq(Placement::Start))
        );
    }

    /// After the network stalls for 300 ms and then delivers everything at once, the oldest
    /// audio is skipped, so playback goes on with fresh audio at the grown target.
    #[test]
    fn a_burst_after_a_stall_plays_fresh_audio() -> googletest::Result<()> {
        let mut simulation = Simulation::new(0.0)?;
        simulation.stream(1_500, 0, |index| {
            if (500..515).contains(&index) {
                // Sent from 10 s on, all released at 10.3 s.
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "packet counts are far below f64's exact range"
                )]
                let held = 300.0 - (index - 500) as f64 * 20.0;
                Fate::Arrives(held)
            } else {
                Fate::Arrives(0.0)
            }
        });

        let counts = simulation.playout.counts();
        assert_that!(counts.underruns, eq(1));
        assert_that!(counts.skipped, gt(10 * 960));
        assert_that!(counts.overflowed, eq(0));
        // A tenth of a second after the burst, the delay is the grown target, not the stall.
        assert_that!(simulation.longest_delay(10.4), le(80.0));
        let (below, above) = simulation.distance_from_target(10.5);
        assert_that!(below, ge(-10.0));
        assert_that!(above, le(10.0));
        Ok(())
    }

    /// When the device falls silent and resumes with its clock moved on, the stream
    /// starts over at the target without counting an underrun or growing the reserve.
    #[test]
    fn resumed_audio_after_silence_starts_over() -> googletest::Result<()> {
        let mut simulation = Simulation::new(0.0)?;
        simulation.stream(1_000, 0, |index| {
            if (300..400).contains(&index) {
                Fate::Silent
            } else {
                Fate::Arrives(0.0)
            }
        });

        let counts = simulation.playout.counts();
        assert_that!(counts.starts, eq(2));
        assert_that!(counts.underruns, eq(0));
        assert_that!(counts.concealed, eq(0));
        let (below, above) = simulation.distance_from_target(8.5);
        assert_that!(below, ge(-10.0));
        assert_that!(above, le(10.0));
        Ok(())
    }

    /// A timeline that passes where the 32-bit RTP timestamp wraps plays on as one stream,
    /// as str0m extends the timestamp.
    #[test]
    fn the_timeline_crosses_the_rtp_wrap() -> googletest::Result<()> {
        let mut simulation = Simulation::new(0.0)?;
        let first = u64::from(u32::MAX) - 100 * PACKET;
        simulation.stream(500, first, |_| Fate::Arrives(0.0));

        let counts = simulation.playout.counts();
        assert_that!(counts.starts, eq(1));
        assert_that!(counts.late, eq(0));
        assert_that!(counts.concealed, eq(0));
        Ok(())
    }

    /// A network that takes longer from one packet on, or does so again and again, costs no more
    /// sound than it got slower by, with jitter and an output whose clock runs fast.
    #[test]
    fn the_sound_goes_on_after_the_network_got_slower() -> googletest::Result<()> {
        for steps in [
            &[200.0][..],
            &[30.0, 60.0, 90.0, 120.0, 150.0],
            &[50.0, 100.0, 150.0, 200.0, 250.0, 300.0],
        ] {
            let mut simulation = Simulation::new(200.0)?;
            // Two seconds at each delay
            simulation.stream(steps.len() as u64 * 100 + 100, 0, |index| {
                let step = usize::try_from(index / 100).unwrap_or(0).checked_sub(1);
                let delay = step.and_then(|step| steps.get(step)).copied();
                Fate::Arrives(delay.unwrap_or(0.0) + noise(index, 7) * 10.0)
            });

            let counts = simulation.playout.counts();
            assert_that!(counts.skipped, eq(0), "{steps:?}");
            assert_that!(counts.overflowed, eq(0), "{steps:?}");
            let silent = simulation.playout.shared().starved.load(Ordering::Relaxed);
            let slower = steps.iter().copied().fold(0.0, f64::max);
            #[expect(
                clippy::cast_precision_loss,
                reason = "frame counts are far below f64's exact range"
            )]
            let silent = silent as f64 / 48.0;
            assert_that!(silent, le(slower), "{steps:?}");
        }
        Ok(())
    }
}
