//! The heads-up display, which `--hud` turns on: how the stream is doing, painted in a
//! corner of the video.
//!
//! The session publishes its newest statistics about once a second.
//! On a redraw that happens anyway, the window takes them when they are new, and only then
//! reads its own counters and formats the HUD's text, so the HUD never asks for a redraw
//! and costs nothing per frame but painting.
//! The device's own state comes over MQTT, from the session's follower of
//! [`jetkvm_desktop_client::system_state`], and is read at the same samples.
//! It is painted below every panel and takes part in no hit testing, so input goes to the
//! target as without it.

use std::time::{Duration, Instant};

use egui::text::LayoutJob;
use egui::{Color32, FontId, Id, LayerId, Order, Pos2, Rect, Vec2};
use jetkvm_desktop_client::session::{Statistics, VideoCodec, VideoStatistics};
use jetkvm_desktop_client::state::VideoState;
use jetkvm_desktop_client::system_state::{self, Feed, SystemState};
use jetkvm_desktop_video::Scaling;
use tokio::sync::watch;

use crate::pipeline::PictureReport;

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

/// What the window counted for the current session, as the HUD takes a sample.
pub struct Local<'a> {
    /// Frames the renderer installed and presented.
    pub shown: u64,
    /// Pictures a newer one replaced before the renderer took them.
    pub replaced: u64,
    /// Pictures the hardware decoded.
    pub decoded: u64,
    /// The newest frame's timing, unless its picture could not be matched to its access
    /// unit.
    pub timing: Option<Timing>,
    /// What the device reports about its video source.
    pub source: &'a VideoState,
}

/// The HUD: what the current session shows, which ends with the session.
pub struct Hud {
    /// Whether a login for the broker is set without a broker named to send it to.
    login_ignored: bool,
    /// The current session's device state.
    device: Option<watch::Receiver<Feed>>,
    /// The newest picture the renderer installed.
    picture: Option<PictureReport>,
    /// The counts as of the last sample, from which the next computes its rates.
    baseline: Option<Baseline>,
    /// The text of the last sample.
    sampled: Option<String>,
    /// What the HUD shows, until the next sample or another scaling.
    shown: Option<Shown>,
}

/// The text the HUD shows: the last sample, then the row of the scaling it was composed with.
struct Shown {
    scaling: Scaling,
    /// The text, which egui lays out and caches.
    job: LayoutJob,
}

/// The counts as of one sample.
#[derive(Debug, Clone, Copy)]
struct Baseline {
    statistics: Statistics,
    /// When the window took the sample, the clock of the counts it keeps itself.
    taken: Instant,
    shown: u64,
    replaced: u64,
    decoded: u64,
}

/// Events per second between two samples, each over the time between the moments its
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

impl Hud {
    /// Returns the HUD, which notes that the login is not used when `login_ignored`.
    #[must_use]
    pub fn new(login_ignored: bool) -> Self {
        Self {
            login_ignored,
            device: None,
            picture: None,
            baseline: None,
            sampled: None,
            shown: None,
        }
    }

    /// Forgets what the session that ended showed, and shows the next session's `device`
    /// state, if any.
    pub fn reset(&mut self, device: Option<watch::Receiver<Feed>>) {
        self.device = device;
        self.picture = None;
        self.baseline = None;
        self.sampled = None;
        self.shown = None;
    }

    /// Keeps what the picture the renderer just installed is.
    pub fn on_picture(&mut self, report: PictureReport) {
        self.picture = Some(report);
    }

    /// Makes the session's new `statistics` and the window's counts the new baseline, and
    /// formats them with the rates since the previous sample.
    pub fn sample(&mut self, statistics: Statistics, local: &Local<'_>) {
        let current = Baseline {
            statistics,
            taken: Instant::now(),
            shown: local.shown,
            replaced: local.replaced,
            decoded: local.decoded,
        };
        let rates = self.baseline.map_or_else(Rates::default, |previous| {
            Rates::between(&previous, &current)
        });
        self.baseline = Some(current);
        let device = self.device.as_ref().map(|device| device.borrow().clone());
        let mut rows = render(&statistics, self.picture.as_ref(), &rates, local);
        rows.extend(device_rows(device.as_ref(), current.taken));
        if self.login_ignored {
            rows.push("mqtt       the login needs JETKVM_MQTT_BROKER".to_owned());
        }
        // Cells are padded to their column, which the last one of a row does not need.
        let text = rows
            .iter()
            .map(|row| row.trim_end())
            .collect::<Vec<_>>()
            .join("\n");
        self.sampled = Some(text);
        self.shown = None;
    }

    /// Returns the last sample's text followed by the row of the `scaling` the window draws
    /// with now, or `None` before the first sample; composes and logs it only when the sample
    /// or the scaling changed.
    fn shown(&mut self, scaling: Scaling) -> Option<&LayoutJob> {
        if self
            .shown
            .as_ref()
            .is_none_or(|shown| shown.scaling != scaling)
        {
            let sampled = self.sampled.as_ref()?;
            let text = [sampled.clone(), format!("scaling    {scaling}")].join("\n");
            tracing::debug!("\n{text}");
            let job = LayoutJob::simple(
                text,
                FontId::monospace(FONT_SIZE),
                TEXT_COLOR,
                f32::INFINITY,
            );
            self.shown = Some(Shown { scaling, job });
        }
        self.shown.as_ref().map(|shown| &shown.job)
    }

    /// Paints the last sample's text, with the current `scaling`, in the bottom-right corner
    /// of `video`.
    pub fn paint(&mut self, context: &egui::Context, video: Rect, scaling: Scaling) {
        let Some(job) = self.shown(scaling) else {
            return;
        };
        let painter = context.layer_painter(LayerId::new(Order::Background, Id::unique("hud")));
        let galley = painter.layout_job(job.clone());
        let size = galley.size() + Vec2::splat(2.0 * PADDING);
        let corner = video.right_bottom() - Vec2::splat(MARGIN);
        let background = Rect::from_min_max(corner - size, corner);
        painter.rect_filled(background, CORNER_RADIUS, BACKGROUND);
        painter.galley(background.min + Vec2::splat(PADDING), galley, TEXT_COLOR);
    }
}

impl Rates {
    fn between(previous: &Baseline, current: &Baseline) -> Self {
        let local = current.taken.saturating_duration_since(previous.taken);
        let video = previous.statistics.video.zip(current.statistics.video);
        // The session's counts change by str0m's clock, between its two reports.
        let video_rate = |count: fn(&VideoStatistics) -> u64| {
            video.and_then(|(before, now)| {
                per_second(
                    count(&now).saturating_sub(count(&before)),
                    now.at.saturating_duration_since(before.at),
                )
            })
        };
        Self {
            received: video_rate(|video| video.received),
            decoded: per_second(current.decoded.saturating_sub(previous.decoded), local),
            shown: per_second(current.shown.saturating_sub(previous.shown), local),
            dropped: video_rate(|video| video.dropped),
            replaced: per_second(current.replaced.saturating_sub(previous.replaced), local),
            bits: video_rate(|video| video.bytes).map(|bytes| bytes * 8.0),
            nacks_sent: video_rate(|video| video.nacks_sent),
            plis_sent: video_rate(|video| video.plis_sent),
        }
    }
}

/// Returns `count` events over `elapsed` as a rate per second, or `None` over no time.
fn per_second(count: u64, elapsed: Duration) -> Option<f64> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "counts between two samples are far below f64's exact integer range"
    )]
    let count = count as f64;
    (!elapsed.is_zero()).then(|| count / elapsed.as_secs_f64())
}

/// Writes the stream's rows: a short label, then values right-aligned in columns, each
/// with its unit; what is not known shows as `–`.
fn render(
    statistics: &Statistics,
    picture: Option<&PictureReport>,
    rates: &Rates,
    local: &Local<'_>,
) -> Vec<String> {
    let stream_size = picture.map_or_else(dash, |picture| {
        format!("{}×{}", picture.size.width, picture.size.height)
    });
    let codec = picture
        .and_then(|picture| picture.codec)
        .map_or("–", |codec| match codec {
            VideoCodec::H264 => "H.264",
            VideoCodec::H265 => "H.265",
        });
    let backend = picture.and_then(|picture| picture.backend).unwrap_or("–");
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
    let receiver_report = statistics.video.and_then(|video| video.receiver_report);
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
    let jitter = cell(
        receiver_report.map(|report| milliseconds(report.jitter)),
        "ms jitter",
    );
    let loss = cell(
        receiver_report.map(|report| f64::from(report.loss) * 100.0),
        "%",
    );
    let nacks_sent = cell(rates.nacks_sent, "NACK/s");
    let plis_sent = cell(rates.plis_sent, "PLI/s");
    vec![
        format!("stream     {stream_size:<11}{codec:<9}{backend}"),
        format!("source     {source_size:<11}{source_rate:<9}{source_kind}"),
        format!("received   {received}{bitrate}"),
        format!("decoded    {decoded}{dropped}"),
        format!("shown      {shown}{replaced}"),
        format!("1st pkt→   {handed_out}{submitted}"),
        format!("network    {round_trip}{jitter}"),
        format!("RR loss    {loss}"),
        format!("sent       {nacks_sent}{plis_sent}"),
    ]
}

/// Writes the device's rows as of `now`: its state while the newest report is fresh,
/// otherwise why there is none.
fn device_rows(feed: Option<&Feed>, now: Instant) -> Vec<String> {
    let line = |text: &str| vec![format!("device     {text}")];
    let state = match feed {
        None => return Vec::new(),
        Some(Feed::Waiting) => return line("waiting for its first MQTT report"),
        Some(Feed::MqttOff) => return line("turn MQTT on in its settings to show its state"),
        Some(Feed::TlsUnsupported) => return line("MQTT over TLS is not supported yet"),
        Some(Feed::Retrying(reason)) => return line(&format!("MQTT retrying: {reason}")),
        Some(Feed::Stopped(reason)) => return line(&format!("MQTT stopped: {reason}")),
        Some(Feed::Reading { state, received }) => {
            // A report older than three periods means the device stopped publishing.
            let fresh =
                now.saturating_duration_since(*received) <= 3 * system_state::PUBLISH_PERIOD;
            fresh.then_some(state)
        }
    };
    let temperature = cell(state.and_then(SystemState::temperature), "°C");
    let load = cell_text(
        state.map(|state| format!("{:.2}", state.load())),
        "1-min load",
    );
    let memory = state.and_then(SystemState::memory);
    #[expect(
        clippy::cast_precision_loss,
        reason = "memory sizes are far below f64's exact integer range"
    )]
    let mebibytes = |bytes: u64| bytes as f64 / f64::from(1 << 20);
    let used = cell(memory.map(|memory| mebibytes(memory.used)), "MiB used");
    let total = cell(memory.map(|memory| mebibytes(memory.total)), "MiB total");
    vec![
        format!("device     {temperature}{load}"),
        format!("memory     {used}{total}"),
    ]
}

/// Writes `value` with one decimal, right-aligned, then `unit`, padded to the column's
/// width.
fn cell(value: Option<f64>, unit: &str) -> String {
    cell_text(value.map(|value| format!("{value:.1}")), unit)
}

/// Writes an already formatted `value` as [`cell`] does.
fn cell_text(value: Option<String>, unit: &str) -> String {
    let value = value.unwrap_or_else(dash);
    format!("{value:>6} {unit:<11} ")
}

fn dash() -> String {
    "–".to_owned()
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// The rectangle of the video in points, from where the renderer draws it in pixels.
pub fn video_rect(viewport: jetkvm_desktop_video::Viewport, pixels_per_point: f32) -> Rect {
    let jetkvm_desktop_video::Viewport {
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

    fn video(at: Instant, received: u64, bytes: u64) -> VideoStatistics {
        VideoStatistics {
            at,
            bytes,
            received,
            dropped: 0,
            nacks_sent: 0,
            plis_sent: 0,
            receiver_report: None,
        }
    }

    fn baseline(statistics: Statistics, taken: Instant) -> Baseline {
        Baseline {
            statistics,
            taken,
            shown: 0,
            replaced: 0,
            decoded: 0,
        }
    }

    /// Rates divide each count by the time between the moments it was taken: the session's
    /// counts by str0m's clock, the window's by the moments it took the samples.
    #[test]
    fn rates_divide_by_their_own_clock() {
        let start = Instant::now();
        let previous = Baseline {
            shown: 10,
            decoded: 50,
            ..baseline(
                Statistics {
                    ice_round_trip: None,
                    video: Some(video(start, 100, 1_000_000)),
                },
                start,
            )
        };
        // str0m reported two seconds later, but a frozen picture kept the window from
        // taking the sample for four.
        let current = Baseline {
            shown: 30,
            replaced: 4,
            decoded: 90,
            ..baseline(
                Statistics {
                    ice_round_trip: None,
                    video: Some(video(start + Duration::from_secs(2), 220, 3_000_000)),
                },
                start + Duration::from_secs(4),
            )
        };
        let rates = Rates::between(&previous, &current);
        assert_that!(rates.received, some(eq(60.0)));
        assert_that!(rates.bits, some(eq(8_000_000.0)));
        assert_that!(rates.shown, some(eq(5.0)));
        assert_that!(rates.replaced, some(eq(1.0)));
        assert_that!(rates.decoded, some(eq(10.0)));
    }

    /// The session's rates need a video report on both sides; the window's do not.
    #[test]
    fn video_rates_need_two_video_reports() {
        let start = Instant::now();
        let peer_only = Statistics {
            ice_round_trip: Some(Duration::from_millis(2)),
            video: None,
        };
        let previous = baseline(peer_only, start);
        let current = Baseline {
            shown: 60,
            ..baseline(
                Statistics {
                    video: Some(video(start, 60, 0)),
                    ..peer_only
                },
                start + Duration::from_secs(1),
            )
        };
        let rates = Rates::between(&previous, &current);
        assert_that!(rates.received, none());
        assert_that!(rates.shown, some(eq(60.0)));
    }

    /// The first sample of a session only sets the baseline, so every rate shows as unknown,
    /// while the ICE round trip shows before any video report, and jitter and loss stay
    /// unknown until a receiver report measured them; the scaling row follows the setting
    /// between samples.
    #[test]
    fn the_first_sample_shows_only_what_was_measured() {
        let mut hud = Hud::new(false);
        let source = VideoState::default();
        let local = Local {
            shown: 0,
            replaced: 0,
            decoded: 0,
            timing: None,
            source: &source,
        };
        hud.sample(
            Statistics {
                ice_round_trip: Some(Duration::from_micros(1500)),
                video: None,
            },
            &local,
        );
        let text = hud.shown(Scaling::Lanczos).map(|job| job.text.clone());
        assert_that!(text, some(contains_substring("received        – fps")));
        assert_that!(
            text,
            some(contains_substring(
                "network       1.5 ms ICE RTT       – ms jitter"
            ))
        );
        assert_that!(text, some(contains_substring("RR loss         – %")));
        assert_that!(text, some(contains_substring("scaling    lanczos")));
        // The scaling row follows the setting between samples.
        assert_that!(
            hud.shown(Scaling::Area).map(|job| job.text.clone()),
            some(contains_substring("scaling    area"))
        );
    }

    /// The device's rows show its state while the newest live report is at most three
    /// periods old, and `–` after, without a new report arriving.
    #[test]
    fn device_rows_expire() -> googletest::Result<()> {
        let report = serde_json::from_value(serde_json::json!({
            "cpu_load": 0.42, "temperature": 51.25, "memory_used": 104_857_600_u64,
            "memory_total": 209_715_200_u64, "storage_used": 0, "storage_free": 0
        }))?;
        let received = Instant::now();
        let feed = Feed::Reading {
            state: report,
            received,
        };
        let fresh = device_rows(Some(&feed), received + Duration::from_secs(40));
        assert_that!(
            fresh,
            elements_are![
                eq("device       51.2 °C            0.42 1-min load  "),
                eq("memory      100.0 MiB used     200.0 MiB total   "),
            ]
        );
        let stale = device_rows(Some(&feed), received + Duration::from_secs(50));
        assert_that!(
            stale,
            elements_are![
                eq("device          – °C               – 1-min load  "),
                eq("memory          – MiB used         – MiB total   "),
            ]
        );
        Ok(())
    }

    /// Without a report, one row says why: here, MQTT is off on the device.
    #[test]
    fn device_rows_say_why_there_is_no_state() {
        assert_that!(
            device_rows(Some(&Feed::MqttOff), Instant::now()),
            elements_are![contains_substring("turn MQTT on")]
        );
        assert_that!(device_rows(None, Instant::now()), is_empty());
    }
}
