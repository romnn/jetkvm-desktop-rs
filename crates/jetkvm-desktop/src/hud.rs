//! The heads-up display, which `--hud` turns on: how the stream is doing, painted in a
//! corner of the video.
//!
//! The session reports its statistics about once a second.
//! The HUD keeps only the newest report and takes it on the next redraw that happens
//! anyway, so it never asks for a redraw itself, and lays its text out once per report.
//! It is painted below every panel and takes part in no hit testing, so input goes to the
//! target as without it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Color32, FontId, Galley, Id, LayerId, Order, Painter, Pos2, Rect, Vec2};
use jetkvm_client::session::{Statistics, VideoCodec};
use jetkvm_client::state::VideoState;

use crate::pipeline::DecoderReport;

/// The text's size in points.
const FONT_SIZE: f32 = 10.0;

/// The space between the text and the edge of its background, in points.
const PADDING: f32 = 6.0;

/// The space between the background and the corner of the video, in points.
const MARGIN: f32 = 8.0;

const CORNER_RADIUS: f32 = 4.0;

const TEXT_COLOR: Color32 = Color32::from_gray(225);

/// Black at 70 % opacity, which keeps the text readable over any picture while the
/// target's screen still shows through.
const BACKGROUND: Color32 = Color32::from_black_alpha(180);

/// How long a frame took on its way, from the first packet of its access unit.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// To the decoder handing the picture out, complete on the GPU.
    pub handed_out: Duration,
    /// To the renderer submitting the frame for presentation, which excludes scanout.
    pub submitted: Duration,
}

/// What the window counted, as the HUD takes a report.
pub struct Local<'a> {
    /// Frames the renderer uploaded and presented since the app started.
    pub shown: u64,
    /// Pictures a newer one replaced before the renderer took them, since the app started.
    pub replaced: u64,
    /// The newest frame's timing, unless its picture could not be matched to its access
    /// unit.
    pub timing: Option<Timing>,
    /// What the device reports about its video source.
    pub source: &'a VideoState,
}

/// The HUD of one session; a new session starts a new one.
#[derive(Default)]
pub struct Hud {
    /// The session's newest report, not shown yet.
    pending: Option<Statistics>,
    /// What the decoder reported with the newest picture the renderer took.
    decoder: Option<HandOut>,
    /// The counts as of the report shown last, from which the next computes its rates.
    baseline: Option<Baseline>,
    /// The text of the report shown last.
    text: Option<Text>,
}

/// What the decoder reported as it handed a picture out at `at`.
#[derive(Debug, Clone, Copy)]
struct HandOut {
    report: DecoderReport,
    at: Instant,
}

/// The counts as of one report.
#[derive(Debug, Clone, Copy)]
struct Baseline {
    statistics: Statistics,
    /// When the renderer took the report, the clock of the counts it keeps itself.
    taken: Instant,
    shown: u64,
    replaced: u64,
    /// The decoder's newest hand-out, whose time is the clock of its count.
    decoded: Option<HandOut>,
}

/// Events per second between two reports, each over the time between the moments its
/// counts were taken.
#[derive(Debug, Default)]
struct Rates {
    received: Option<f64>,
    decoded: Option<f64>,
    shown: Option<f64>,
    dropped: Option<f64>,
    replaced: Option<f64>,
    bits: Option<f64>,
    nacks_sent: Option<f64>,
    plis_sent: Option<f64>,
}

/// The HUD's text and its layout, which is valid at one scale.
struct Text {
    text: String,
    galley: Arc<Galley>,
}

impl Hud {
    /// Keeps the session's newest report for the next redraw.
    pub fn on_statistics(&mut self, statistics: Statistics) {
        self.pending = Some(statistics);
    }

    /// Keeps what the decoder reported with the picture the renderer just took, which it
    /// handed out at `handed_out`.
    pub fn on_picture(&mut self, report: DecoderReport, handed_out: Instant) {
        self.decoder = Some(HandOut {
            report,
            at: handed_out,
        });
    }

    /// Paints the HUD in the bottom-right corner of `video`, after taking the pending
    /// report, if any, with what the window counted as of now.
    pub fn paint(&mut self, context: &egui::Context, video: Rect, local: &Local<'_>) {
        let painter = context.layer_painter(LayerId::new(Order::Background, Id::unique("hud")));
        if let Some(statistics) = self.pending.take() {
            let text = self.take(statistics, local);
            self.text = Some(Text {
                galley: layout(&painter, text.clone()),
                text,
            });
        }
        let Some(text) = &mut self.text else {
            return;
        };
        // A change of scale invalidates the glyphs the layout refers to.
        #[expect(
            clippy::float_cmp,
            reason = "both scales come from the same window setting, so equal means unchanged"
        )]
        let rescaled = text.galley.pixels_per_point != painter.pixels_per_point();
        if rescaled {
            text.galley = layout(&painter, text.text.clone());
        }
        let size = text.galley.size() + Vec2::splat(2.0 * PADDING);
        let corner = video.right_bottom() - Vec2::splat(MARGIN);
        let background = Rect::from_min_max(corner - size, corner);
        painter.rect_filled(background, CORNER_RADIUS, BACKGROUND);
        painter.galley(
            background.min + Vec2::splat(PADDING),
            Arc::clone(&text.galley),
            TEXT_COLOR,
        );
    }

    /// Makes the report and the window's counts the new baseline, and returns the text
    /// that shows them with the rates since the previous one.
    fn take(&mut self, statistics: Statistics, local: &Local<'_>) -> String {
        let current = Baseline {
            statistics,
            taken: Instant::now(),
            shown: local.shown,
            replaced: local.replaced,
            decoded: self.decoder,
        };
        let rates = self.baseline.map_or_else(Rates::default, |previous| {
            Rates::between(&previous, &current)
        });
        self.baseline = Some(current);
        let report = self.decoder.map(|hand_out| hand_out.report);
        let text = render(&statistics, report.as_ref(), &rates, local);
        tracing::debug!("\n{text}");
        text
    }
}

impl Rates {
    fn between(previous: &Baseline, current: &Baseline) -> Self {
        let network = current
            .statistics
            .at
            .saturating_duration_since(previous.statistics.at);
        let local = current.taken.saturating_duration_since(previous.taken);
        let (before, now) = (&previous.statistics, &current.statistics);
        let decoded = previous
            .decoded
            .zip(current.decoded)
            .and_then(|(previous, current)| {
                per_second(
                    current
                        .report
                        .pictures
                        .saturating_sub(previous.report.pictures),
                    current.at.saturating_duration_since(previous.at),
                )
            });
        Self {
            received: per_second(now.received.saturating_sub(before.received), network),
            decoded,
            shown: per_second(current.shown.saturating_sub(previous.shown), local),
            dropped: per_second(now.dropped.saturating_sub(before.dropped), network),
            replaced: per_second(current.replaced.saturating_sub(previous.replaced), local),
            bits: per_second(now.bytes.saturating_sub(before.bytes), network)
                .map(|bytes| bytes * 8.0),
            nacks_sent: per_second(now.nacks_sent.saturating_sub(before.nacks_sent), network),
            plis_sent: per_second(now.plis_sent.saturating_sub(before.plis_sent), network),
        }
    }
}

/// Returns `count` events over `elapsed` as a rate per second, or `None` over no time.
fn per_second(count: u64, elapsed: Duration) -> Option<f64> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "counts between two reports are far below f64's exact integer range"
    )]
    let count = count as f64;
    (!elapsed.is_zero()).then(|| count / elapsed.as_secs_f64())
}

fn layout(painter: &Painter, text: String) -> Arc<Galley> {
    painter.layout_no_wrap(text, FontId::monospace(FONT_SIZE), TEXT_COLOR)
}

/// Writes the HUD's rows: a short label, then values right-aligned in columns, each with
/// its unit; what is not known shows as `–`.
fn render(
    statistics: &Statistics,
    report: Option<&DecoderReport>,
    rates: &Rates,
    local: &Local<'_>,
) -> String {
    let stream_size = report.map_or_else(dash, |report| {
        format!("{}×{}", report.size.width, report.size.height)
    });
    let codec = statistics.codec.map_or("–", |codec| match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::H265 => "H.265",
    });
    let backend = report.and_then(|report| report.backend).unwrap_or("–");
    let source = local.source;
    let source_size = if source.ready {
        format!("{}×{}", source.width, source.height)
    } else {
        source.error.clone().unwrap_or_else(dash)
    };
    let source_rate = if source.ready {
        format!("{:.1} Hz", source.fps)
    } else {
        dash()
    };
    let source_kind = if source.source.is_empty() {
        "–"
    } else {
        source.source.as_str()
    };
    let received = cell(rates.received, "fps");
    let bitrate = cell(rates.bits.map(|bits| bits / 1e6), "Mbit/s");
    let decoded = cell(rates.decoded, "fps");
    let dropped = cell(rates.dropped, "dropped/s");
    let shown = cell(rates.shown, "fps");
    let replaced = cell(rates.replaced, "replaced/s");
    let handed_out = cell(
        local.timing.map(|timing| milliseconds(timing.handed_out)),
        "ms hand-out",
    );
    let submitted = cell(
        local.timing.map(|timing| milliseconds(timing.submitted)),
        "ms submit",
    );
    let round_trip = cell(statistics.ice_round_trip.map(milliseconds), "ms ICE RTT");
    let jitter = cell(Some(milliseconds(statistics.jitter)), "ms jitter");
    let loss = cell(statistics.loss.map(|loss| f64::from(loss) * 100.0), "%");
    let nacks_sent = cell(rates.nacks_sent, "NACK/s");
    let plis_sent = cell(rates.plis_sent, "PLI/s");
    let rows = [
        format!("stream     {stream_size:<11}{codec:<9}{backend}"),
        format!("source     {source_size:<11}{source_rate:<9}{source_kind}"),
        format!("received   {received}{bitrate}"),
        format!("decoded    {decoded}{dropped}"),
        format!("shown      {shown}{replaced}"),
        format!("1st pkt→   {handed_out}{submitted}"),
        format!("network    {round_trip}{jitter}"),
        format!("RR loss    {loss}"),
        format!("sent       {nacks_sent}{plis_sent}"),
    ];
    // Cells are padded to their column, which the last one of a row does not need.
    rows.iter()
        .map(|row| row.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Writes `value` with one decimal, right-aligned, then `unit`, padded to the column's
/// width.
fn cell(value: Option<f64>, unit: &str) -> String {
    let value = value.map_or_else(dash, |value| format!("{value:.1}"));
    format!("{value:>6} {unit:<11} ")
}

fn dash() -> String {
    "–".to_owned()
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// The rectangle of the video in points, from where the renderer draws it in pixels.
pub fn video_rect(viewport: jetkvm_video::Viewport, pixels_per_point: f32) -> Rect {
    let jetkvm_video::Viewport {
        x,
        y,
        width,
        height,
    } = viewport;
    Rect::from_min_size(
        Pos2::new(x, y) / pixels_per_point,
        Vec2::new(width, height) / pixels_per_point,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    fn statistics(at: Instant, received: u64, bytes: u64) -> Statistics {
        Statistics {
            at,
            codec: Some(VideoCodec::H265),
            bytes,
            received,
            dropped: 0,
            nacks_sent: 0,
            plis_sent: 0,
            jitter: Duration::ZERO,
            loss: None,
            ice_round_trip: None,
        }
    }

    fn hand_out(at: Instant, pictures: u64) -> HandOut {
        HandOut {
            report: DecoderReport {
                backend: Some("vulkan"),
                size: jetkvm_video::FrameSize {
                    width: 3840,
                    height: 2160,
                },
                pictures,
            },
            at,
        }
    }

    /// Rates divide each count by the time between the moments it was taken: the session's
    /// counts by the session's clock, the decoder's by its hand-outs, and the window's by
    /// the moments the HUD took the reports.
    #[test]
    fn rates_divide_by_their_own_clock() {
        let start = Instant::now();
        let previous = Baseline {
            statistics: statistics(start, 100, 1_000_000),
            taken: start,
            shown: 10,
            replaced: 0,
            decoded: Some(hand_out(start, 50)),
        };
        // The session reported two seconds later, but a frozen picture kept the window
        // from taking the report for four, and the decoder handed its last picture out
        // after three.
        let current = Baseline {
            statistics: statistics(start + Duration::from_secs(2), 220, 3_000_000),
            taken: start + Duration::from_secs(4),
            shown: 30,
            replaced: 4,
            decoded: Some(hand_out(start + Duration::from_secs(3), 80)),
        };
        let rates = Rates::between(&previous, &current);
        assert_that!(rates.received, some(eq(60.0)));
        assert_that!(rates.bits, some(eq(8_000_000.0)));
        assert_that!(rates.shown, some(eq(5.0)));
        assert_that!(rates.replaced, some(eq(1.0)));
        assert_that!(rates.decoded, some(eq(10.0)));
    }

    /// Without a decoder report on both sides, nothing says how many pictures were decoded
    /// in between.
    #[test]
    fn decoded_needs_two_reports() {
        let start = Instant::now();
        let previous = Baseline {
            statistics: statistics(start, 0, 0),
            taken: start,
            shown: 0,
            replaced: 0,
            decoded: None,
        };
        let current = Baseline {
            decoded: Some(hand_out(start, 60)),
            taken: start + Duration::from_secs(1),
            ..previous
        };
        assert_that!(Rates::between(&previous, &current).decoded, none());
    }

    /// The first report of a session only sets the baseline, so every rate shows as unknown
    /// while what the report measured itself shows.
    #[test]
    fn the_first_report_shows_no_rates() {
        let mut hud = Hud::default();
        let source = VideoState::default();
        let local = Local {
            shown: 0,
            replaced: 0,
            timing: None,
            source: &source,
        };
        let first = Statistics {
            ice_round_trip: Some(Duration::from_micros(1500)),
            ..statistics(Instant::now(), 0, 0)
        };
        let text = hud.take(first, &local);
        assert_that!(text, contains_substring("received        – fps"));
        assert_that!(text, contains_substring("network       1.5 ms ICE RTT"));
        assert_that!(text, contains_substring("RR loss         – %"));
    }
}
