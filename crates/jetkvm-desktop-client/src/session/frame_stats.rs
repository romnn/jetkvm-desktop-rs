//! Observations the viewer reports to a direct video sender.

use serde_json::json;

/// What the viewer observed in one reporting interval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// The viewer's monitor in rounded Hz, or zero when hidden or unknown.
    pub hz: u32,
    /// The newly submitted pictures with known timing, or none to withdraw.
    pub submitted: Option<SubmittedFrames>,
    /// The session total of queue drops, decoder skips and replaced pictures.
    pub misses: u64,
}

/// The newly submitted pictures with known timing in one interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmittedFrames {
    /// The wrapping 90 kHz RTP timestamp of the first picture.
    pub first_rtp: u32,
    /// The wrapping 90 kHz RTP timestamp of the last picture.
    pub last_rtp: u32,
    /// The number of pictures.
    pub frames: u32,
    /// Total microseconds from complete access unit to submission.
    pub work_us: u64,
}

impl FrameStats {
    pub(super) fn encode(self) -> String {
        let Self {
            hz,
            submitted,
            misses,
        } = self;
        let params = match submitted {
            Some(SubmittedFrames {
                first_rtp,
                last_rtp,
                frames,
                work_us,
            }) => json!({
                "hz": hz, "misses": misses, "frames": frames, "workUs": work_us,
                "firstRtp": first_rtp, "lastRtp": last_rtp,
            }),
            None => json!({"hz": hz, "misses": misses, "frames": 0, "workUs": 0}),
        };
        json!({"jsonrpc": "2.0", "method": "guestFrameStats", "params": params}).to_string()
    }
}
