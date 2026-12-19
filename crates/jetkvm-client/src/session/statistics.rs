//! The video's statistics, which a session collects only when its options ask for them.
//!
//! str0m reports them once a second; the session adds the access units it received and
//! dropped, which str0m does not see.

use std::time::{Duration, Instant};

use str0m::stats::{MediaIngressStats, PeerStats};

use super::VideoCodec;

/// The clock rate of RTP video timestamps, in which receivers measure jitter.
const VIDEO_CLOCK_HZ: f64 = 90_000.0;

/// The session's video statistics at one moment, as totals since the session started.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Statistics {
    /// When str0m took them.
    pub at: Instant,
    /// The codec of the newest access unit, if one arrived.
    pub codec: Option<VideoCodec>,
    /// Bytes of the video's RTP packets, retransmissions included.
    pub bytes: u64,
    /// Complete access units str0m handed over, before the decoder's queue admitted them.
    pub received: u64,
    /// Access units dropped because the decoder's queue was full.
    pub dropped: u64,
    /// NACKs the session sent to ask for lost packets again.
    pub nacks_sent: u64,
    /// PLIs the session sent to ask for a keyframe.
    pub plis_sent: u64,
    /// The interarrival jitter of the video's packets, from the last receiver report the
    /// session sent.
    pub jitter: Duration,
    /// The fraction of the video's packets lost, from the last receiver report the session
    /// sent, or `None` before the first.
    pub loss: Option<f32>,
    /// The round-trip time of the newest ICE connectivity check on the selected candidate
    /// pair, or `None` before one completed.
    pub ice_round_trip: Option<Duration>,
}

/// What the session counts itself, between str0m's reports.
#[derive(Debug, Default)]
pub(super) struct Counters {
    pub(super) codec: Option<VideoCodec>,
    pub(super) received: u64,
    pub(super) dropped: u64,
    /// From the peer report, which str0m emits just before the media reports of the same
    /// moment.
    ice_round_trip: Option<Duration>,
}

impl Counters {
    /// Takes the round-trip time from str0m's peer report.
    ///
    /// Its own `rtt` comes from transport-wide congestion feedback on what this side sends,
    /// which a receive-only session never has, so the ICE checks' round trip is used.
    pub(super) fn on_peer(&mut self, peer: &PeerStats) {
        self.ice_round_trip = peer
            .selected_candidate_pair
            .as_ref()
            .and_then(|pair| pair.current_round_trip_time);
    }

    /// Returns the statistics of str0m's report on the video's incoming stream.
    pub(super) fn statistics(&self, video: &MediaIngressStats) -> Statistics {
        Statistics {
            at: video.timestamp,
            codec: self.codec,
            bytes: video.bytes,
            received: self.received,
            dropped: self.dropped,
            nacks_sent: video.nacks,
            plis_sent: video.plis,
            jitter: Duration::from_secs_f64(f64::from(video.jitter) / VIDEO_CLOCK_HZ),
            loss: video.loss,
            ice_round_trip: self.ice_round_trip,
        }
    }
}
