//! When each access unit's packets arrived, for the latency log.
//!
//! While the latency log is on, the session reads the RTP timestamp of every video packet
//! before str0m takes it.
//! SRTP leaves the RTP header readable, and a retransmission carries the timestamp of the
//! packet it repairs, so the packets of one timestamp are exactly those of one access unit.
//! Audio packets are left out, as their timestamps run on another clock and would collide
//! with video's.

use std::collections::VecDeque;
use std::time::Instant;

use super::AUDIO_PAYLOAD_TYPES;

/// The tracing target of the latency log, which writes one `access unit` line at debug
/// level where each access unit's way to the screen ends.
///
/// A session collects what the log needs only while this target is enabled at debug level.
pub const LATENCY_LOG: &str = "jetkvm_latency";

/// How an access unit reached the decoder's queue.
#[derive(Debug, Clone, Copy)]
pub struct Intake {
    /// The RTP timestamp of its packets, in the 90 kHz video clock.
    pub rtp_time: u32,
    /// When the session read its last packet, a retransmission included.
    pub last_read: Instant,
    /// How many packets carried it, retransmissions included.
    pub packets: u32,
    /// Whether str0m found no packets missing before it.
    pub contiguous: bool,
}

/// When the last packet of one RTP timestamp arrived, and how many arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Arrival {
    pub(super) last: Instant,
    pub(super) packets: u32,
}

/// The arrivals of recent RTP timestamps whose access units str0m has not handed over.
#[derive(Debug, Default)]
pub(super) struct Arrivals {
    recent: VecDeque<(u32, Arrival)>,
}

/// Timestamps tracked at most, a second of video and its retransmissions; others, such as
/// those of a stream the session does not decode, fall out first.
const ARRIVALS_LIMIT: usize = 128;

impl Arrivals {
    /// Notes that a packet of `rtp_time` was read at `now`.
    pub(super) fn record(&mut self, rtp_time: u32, now: Instant) {
        if let Some((_, arrival)) = self
            .recent
            .iter_mut()
            .rev()
            .find(|(time, _)| *time == rtp_time)
        {
            arrival.last = now;
            arrival.packets += 1;
            return;
        }
        if self.recent.len() >= ARRIVALS_LIMIT {
            self.recent.pop_front();
        }
        self.recent.push_back((
            rtp_time,
            Arrival {
                last: now,
                packets: 1,
            },
        ));
    }

    /// Removes and returns the arrival of `rtp_time`, whose access unit str0m handed over.
    pub(super) fn take(&mut self, rtp_time: u32) -> Option<Arrival> {
        let index = self
            .recent
            .iter()
            .rposition(|(time, _)| *time == rtp_time)?;
        self.recent.remove(index).map(|(_, arrival)| arrival)
    }
}

/// Returns the RTP timestamp of `datagram` when it is a video RTP packet.
///
/// RFC 7983 sets RTP and RTCP apart from STUN and DTLS by a first byte of 128 to 191, and
/// RTCP apart from RTP by packet types 192 to 223 in the second byte.
/// Audio is told apart by the payload types the offer gives it.
pub(super) fn video_rtp_timestamp(datagram: &[u8]) -> Option<u32> {
    let &[first, second, _, _, a, b, c, d] = datagram.get(..8)? else {
        return None;
    };
    let rtcp = (192..=223).contains(&(second | 0x80));
    let audio = AUDIO_PAYLOAD_TYPES.contains(&(second & 0x7f));
    ((128..=191).contains(&first) && !rtcp && !audio).then_some(u32::from_be_bytes([a, b, c, d]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::time::Duration;

    /// The timestamp of a video RTP packet is read, while audio RTP, RTCP, STUN and DTLS
    /// packets have none.
    #[test]
    fn only_video_rtp_packets_have_a_timestamp() {
        // Version 2, marker and payload type 96, sequence 1, timestamp 0x01020304
        let media = [0x80, 0xe0, 0x00, 0x01, 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 1];
        assert_that!(video_rtp_timestamp(&media), some(eq(0x0102_0304)));
        // Payload type 127, the last dynamic one
        let last_dynamic = [0x80, 0x7f, 0x00, 0x01, 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 1];
        assert_that!(video_rtp_timestamp(&last_dynamic), some(eq(0x0102_0304)));
        // H.264 at payload type 35 and its retransmissions at 36, as str0m offers them
        let h264 = [0x80, 0x23, 0x00, 0x01, 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 1];
        assert_that!(video_rtp_timestamp(&h264), some(eq(0x0102_0304)));
        let h264_retransmission = [0x80, 0xa4, 0x00, 0x01, 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 1];
        assert_that!(
            video_rtp_timestamp(&h264_retransmission),
            some(eq(0x0102_0304))
        );

        // G.722 (payload type 9) and PCMU (payload type 0) audio
        let g722 = [0x80, 0x09, 0x00, 0x01, 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 2];
        assert_that!(video_rtp_timestamp(&g722), none());
        let pcmu = [0x80, 0x80, 0x00, 0x01, 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 2];
        assert_that!(video_rtp_timestamp(&pcmu), none());
        // A receiver report (packet type 201)
        let report = [0x81, 0xc9, 0x00, 0x07, 0x01, 0x02, 0x03, 0x04];
        assert_that!(video_rtp_timestamp(&report), none());
        // A STUN binding request and a DTLS record
        assert_that!(video_rtp_timestamp(&[0x00, 0x01, 0, 0, 0, 0, 0, 0]), none());
        assert_that!(
            video_rtp_timestamp(&[0x16, 0xfe, 0xfd, 0, 0, 0, 0, 0]),
            none()
        );
        // Too short to hold a timestamp
        assert_that!(video_rtp_timestamp(&media[..7]), none());
    }

    /// The packets of one timestamp, a late retransmission included, make one arrival,
    /// which taking removes.
    #[test]
    fn packets_of_one_timestamp_make_one_arrival() {
        let start = Instant::now();
        let mut arrivals = Arrivals::default();
        arrivals.record(3000, start);
        arrivals.record(6000, start + Duration::from_millis(16));
        arrivals.record(3000, start + Duration::from_millis(40));

        assert_that!(
            arrivals.take(3000),
            some(eq(Arrival {
                last: start + Duration::from_millis(40),
                packets: 2,
            }))
        );
        assert_that!(arrivals.take(3000), none());
        assert_that!(
            arrivals.take(6000).map(|arrival| arrival.packets),
            some(eq(1))
        );
    }
}
