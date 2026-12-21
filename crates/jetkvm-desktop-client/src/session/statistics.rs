//! The session's statistics, which it collects only when its options ask for them.
//!
//! str0m reports them about once a second; the session adds the access units it received
//! and dropped, which str0m does not see, and publishes one snapshot per report in a cell
//! that [`Session::new_statistics`](super::Session::new_statistics) reads.

use std::time::{Duration, Instant};

use str0m::stats::{MediaIngressStats, PeerStats};
use tokio::sync::watch;

/// The clock rate of RTP video timestamps, in which receivers measure jitter.
const VIDEO_CLOCK_HZ: f64 = 90_000.0;

/// The session's statistics as of its newest report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Statistics {
    /// The round-trip time of the newest ICE connectivity check on the selected candidate
    /// pair, or `None` before one completed.
    pub ice_round_trip: Option<Duration>,
    /// The video's statistics, or `None` before str0m first reported on its stream.
    pub video: Option<VideoStatistics>,
}

/// The video's statistics at one moment, as totals since the session started.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoStatistics {
    /// When str0m took them.
    pub at: Instant,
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
    /// What the last receiver report the session sent measured, or `None` before the first.
    pub receiver_report: Option<ReceiverReport>,
}

/// What a receiver report about the video measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReceiverReport {
    /// The fraction of the video's packets lost since the report before.
    pub loss: f32,
    /// The interarrival jitter of the video's packets.
    pub jitter: Duration,
}

/// What the session collects for its [`Statistics`], and the cell it publishes them in.
#[derive(Debug)]
pub(super) struct Collector {
    pub(super) received: u64,
    pub(super) dropped: u64,
    statistics: Statistics,
    /// Whether a report arrived since the last snapshot was published.
    reported: bool,
    published: watch::Sender<Option<Statistics>>,
}

impl Collector {
    pub(super) fn new(published: watch::Sender<Option<Statistics>>) -> Self {
        Self {
            received: 0,
            dropped: 0,
            statistics: Statistics {
                ice_round_trip: None,
                video: None,
            },
            reported: false,
            published,
        }
    }

    /// Takes the round-trip time from str0m's peer report.
    ///
    /// Its own `rtt` comes from transport-wide congestion feedback on what this side sends,
    /// which a receive-only session never has, so the ICE checks' round trip is used.
    pub(super) fn on_peer(&mut self, peer: &PeerStats) {
        self.statistics.ice_round_trip = peer
            .selected_candidate_pair
            .as_ref()
            .and_then(|pair| pair.current_round_trip_time);
        self.reported = true;
    }

    /// Takes str0m's report on the video's incoming stream, with the session's counts as of
    /// now.
    pub(super) fn on_video(&mut self, video: &MediaIngressStats) {
        // str0m fills loss and jitter in together, from each receiver report it sends.
        let receiver_report = video.loss.map(|loss| ReceiverReport {
            loss,
            jitter: Duration::from_secs_f64(f64::from(video.jitter) / VIDEO_CLOCK_HZ),
        });
        self.statistics.video = Some(VideoStatistics {
            at: video.timestamp,
            bytes: video.bytes,
            received: self.received,
            dropped: self.dropped,
            nacks_sent: video.nacks,
            plis_sent: video.plis,
            receiver_report,
        });
        self.reported = true;
    }

    /// Publishes the statistics once str0m has emitted every report of the moment, so the
    /// peer and media reports of one moment form one snapshot.
    pub(super) fn publish(&mut self) {
        if std::mem::take(&mut self.reported) {
            self.published.send_replace(Some(self.statistics));
        }
    }
}
