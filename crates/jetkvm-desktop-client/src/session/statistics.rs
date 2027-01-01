//! The session's statistics, which it collects only when its options ask for them.
//!
//! str0m reports them about once a second; the session adds the access units it received
//! and dropped, which str0m does not see, and publishes one snapshot per report in a cell
//! that [`Session::statistics`](super::Session::statistics) returns.

use std::io::{Error, ErrorKind};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use str0m::stats::{MediaIngressStats, PeerStats};
use tokio::sync::watch;

use super::way::Way;

/// The clock rate of RTP video timestamps, in which receivers measure jitter.
const VIDEO_CLOCK_HZ: f64 = 90_000.0;

/// What may bring the session to the local network, for the user to read.
///
/// The side window has room for two lines.
const LOCAL_NETWORK_HINT: &str = "No video came through the local network. Allow your app in macOS, \
    except for Terminal and SSH.";

/// The session's statistics as of its newest report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Statistics {
    /// The device's address that the session runs to, or `None` before one was found.
    pub remote: Option<IpAddr>,
    /// The round-trip time of the newest ICE connectivity check on the selected candidate
    /// pair, or `None` before one completed.
    pub ice_round_trip: Option<Duration>,
    /// How long the way from the device takes at least, by an estimate, or `None` before a check
    /// completed.
    ///
    /// [`EncodedFrame::delay`](super::EncodedFrame::delay) has what each picture took longer.
    pub free_way: Option<Duration>,
    /// What the user can do about an address of the device that macOS let no packet through to,
    /// while the session runs over another one.
    pub network_hint: Option<&'static str>,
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
    way: Way,
    /// The addresses at both ends of that way, and how many checks it had answered.
    checked: Option<([SocketAddr; 2], u64)>,
    /// The device's address that a packet last found no route to.
    unreachable: Option<SocketAddr>,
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
                remote: None,
                ice_round_trip: None,
                free_way: None,
                network_hint: None,
                video: None,
            },
            way: Way::new(),
            checked: None,
            unreachable: None,
            reported: false,
            published,
        }
    }

    /// Takes that sending to the device's address `destination` failed.
    pub(super) fn on_send_failed(&mut self, destination: SocketAddr, error: &Error) {
        // What macOS answers until the user allows the local network
        if error.kind() == ErrorKind::HostUnreachable {
            self.unreachable = Some(destination);
        }
    }

    /// Returns the hint for a session that runs to the device's address `path`.
    fn hint(&self, path: SocketAddr) -> Option<&'static str> {
        let other = self.unreachable.filter(|address| *address != path);
        other.map(|_| LOCAL_NETWORK_HINT)
    }

    /// Takes the round-trip time and the path from str0m's peer report.
    ///
    /// Its own `rtt` comes from transport-wide congestion feedback on what this side sends,
    /// which a receive-only session never has, so the ICE checks' round trip is used.
    pub(super) fn on_peer(&mut self, peer: &PeerStats) {
        let pair = peer.selected_candidate_pair.as_ref();
        self.statistics.remote = pair.map(|pair| pair.remote.addr.ip());
        self.statistics.ice_round_trip = pair.and_then(|pair| pair.current_round_trip_time);
        if let Some(pair) = pair
            && let Some(round_trip) = pair.current_round_trip_time
        {
            let ends = [pair.local.addr, pair.remote.addr];
            let checked = Some((ends, pair.responses_received));
            let before = std::mem::replace(&mut self.checked, checked);
            if before.is_some_and(|(before, _)| before != ends) {
                self.way = Way::new();
            }
            // Each report has the newest check again.
            if before != checked {
                self.way.measured(peer.timestamp, round_trip);
            }
        }
        self.statistics.free_way = self.way.free();
        let hint = pair.and_then(|pair| self.hint(pair.remote.addr));
        if let (Some(hint), None) = (hint, self.statistics.network_hint) {
            tracing::warn!("{hint}");
        }
        self.statistics.network_hint = hint;
        self.reported = true;
    }

    /// Counts a picture that arrived, and returns how much longer it took than a free way, as
    /// [`Way::delay`] does.
    pub(super) fn on_picture(
        &mut self,
        first_read: Instant,
        arrived: Instant,
        left_at: Option<u64>,
    ) -> Duration {
        self.received += 1;
        self.way.delay(first_read, arrived, left_at)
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Only the error of a missing permission counts, and only for an address that the session
    /// does not run to itself.
    #[gtest]
    fn a_blocked_address_beside_the_path_gives_a_hint() -> googletest::Result<()> {
        let (local, vpn) = ("192.168.7.50:5000".parse()?, "100.64.0.50:5000".parse()?);
        let (published, _) = watch::channel(None);
        let mut collector = Collector::new(published);
        collector.on_send_failed(local, &ErrorKind::NetworkUnreachable.into());
        expect_that!(collector.hint(vpn), none());
        collector.on_send_failed(local, &ErrorKind::HostUnreachable.into());
        expect_that!(collector.hint(vpn), some(eq(LOCAL_NETWORK_HINT)));
        expect_that!(collector.hint(local), none());
        Ok(())
    }
}
