//! The heads-up display, which `--hud` turns on: how the stream is doing, painted in a
//! corner of the video.
//!
//! It shows the newest [`Measurement`] on the redraws that happen anyway, and formats its text
//! only once for each, so the HUD never asks for a redraw and costs nothing per frame but
//! painting.
//! The device's own state comes over MQTT, from the session's follower of
//! [`jetkvm_desktop_client::system_state`], and is read at the same measurements.
//! It is painted below every panel and takes part in no hit testing, so input goes to the
//! target as without it.

use std::time::Instant;

use egui::text::LayoutJob;
use egui::{Color32, FontId, Id, LayerId, Order, Pos2, Rect, Vec2};
use jetkvm_desktop_client::session::VideoCodec;
use jetkvm_desktop_client::state::VideoState;
use jetkvm_desktop_client::system_state::{self, Feed, SystemState};
use jetkvm_desktop_video::Scaling;

use crate::VERSION;
use crate::measure::{Measurement, milliseconds};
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

/// The HUD: what the current session shows, which ends with the session.
pub struct Hud {
    /// Whether a login for the broker is set without a broker named to send it to.
    login_ignored: bool,
    /// The text of the last measurement.
    sampled: Option<String>,
    /// What the HUD shows, until the next measurement or another scaling.
    shown: Option<Shown>,
}

/// The text the HUD shows: the last measurement, then the row of the scaling it was composed with.
struct Shown {
    scaling: Scaling,
    /// The text, which egui lays out and caches.
    job: LayoutJob,
}

impl Hud {
    /// Returns the HUD, which notes that the login is not used when `login_ignored`.
    #[must_use]
    pub fn new(login_ignored: bool) -> Self {
        Self {
            login_ignored,
            sampled: None,
            shown: None,
        }
    }

    /// Forgets what the session that ended showed.
    pub fn reset(&mut self) {
        self.sampled = None;
        self.shown = None;
    }

    /// Formats the new `measurement` with the `picture` the renderer installed last, the
    /// `source` the device reports, the version of OS Services in `service`, if it is known, and the
    /// device's own state in `device`, if it is followed.
    pub fn sample(
        &mut self,
        measurement: &Measurement,
        picture: Option<&PictureReport>,
        source: &VideoState,
        service: Option<String>,
        device: Option<&Feed>,
    ) {
        let mut rows = render(measurement, picture, source);
        rows.push(versions(service));
        rows.extend(device_rows(device, measurement.taken));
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

    /// Returns the last measurement's text followed by the row of the `scaling` the window draws
    /// with now, or `None` before the first; composes and logs it only when either changed.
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

    /// Paints the last measurement's text, with the current `scaling`, in the bottom-right corner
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

/// Writes the stream's rows: a short label, then values right-aligned in columns, each
/// with its unit; what is not known shows as `–`.
fn render(
    measurement: &Measurement,
    picture: Option<&PictureReport>,
    source: &VideoState,
) -> Vec<String> {
    let Measurement {
        statistics,
        rates,
        newest: timing,
        ..
    } = measurement;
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
    let source_size = if source.ready {
        format!("{}×{}", source.width, source.height)
    } else {
        source.error.clone().unwrap_or_else(dash)
    };
    let source_rate = source
        .frame_rate()
        .filter(|_| source.ready)
        .map_or_else(dash, |rate| format!("{rate:.1} Hz"));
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
    let encode = cell(
        timing.and_then(|timing| timing.encode).map(milliseconds),
        "ms",
    );
    let handed_out = cell(
        timing.map(|timing| milliseconds(timing.handed_out)),
        "ms hand-out",
    );
    let submitted = cell(
        timing.map(|timing| milliseconds(timing.submitted)),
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
        format!("encode     {encode}"),
        format!("1st pkt→   {handed_out}{submitted}"),
        format!("network    {round_trip}{jitter}"),
        format!("RR loss    {loss}"),
        format!("sent       {nacks_sent}{plis_sent}"),
    ]
}

/// Writes the version of this viewer and that of OS Services in `service`.
fn versions(service: Option<String>) -> String {
    let viewer = cell_text(Some(VERSION.to_owned()), "viewer");
    let service = cell_text(service, "OS Services");
    format!("version    {viewer}{service}")
}

/// Writes the device's rows as of `now`: its state while the newest report is fresh,
/// otherwise why there is none.
fn device_rows(feed: Option<&Feed>, now: Instant) -> Vec<String> {
    let line = |text: &str| vec![format!("JetKVM     {text}")];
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
        format!("JetKVM     {temperature}{load}"),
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
    use std::time::Duration;

    use super::*;
    use crate::measure::{Counts, Meter};
    use googletest::prelude::*;
    use jetkvm_desktop_client::session::Statistics;

    /// The first measurement of a session has no rates yet, so each shows as unknown, while the
    /// ICE round trip shows before any video report, and jitter and loss stay unknown until a
    /// receiver report measured them; the scaling row follows the setting in between.
    #[test]
    fn the_first_measurement_shows_only_what_is_known() {
        let mut hud = Hud::new(false);
        let measurement = Meter::begin(Instant::now()).measure(
            Statistics {
                remote: None,
                ice_round_trip: Some(Duration::from_micros(1500)),
                network_hint: None,
                video: None,
            },
            Counts::default(),
        );
        hud.sample(&measurement, None, &VideoState::default(), None, None);
        let text = hud.shown(Scaling::Lanczos).map(|job| job.text.clone());
        assert_that!(text, some(contains_substring("received        – fps")));
        assert_that!(
            text,
            some(contains_substring(
                "network       1.5 ms ICE RTT       – ms jitter"
            ))
        );
        assert_that!(text, some(contains_substring("RR loss         – %")));
        let versions = format!("version    {VERSION:>6} viewer           – OS Services");
        assert_that!(text, some(contains_substring(versions)));
        assert_that!(text, some(contains_substring("scaling    lanczos")));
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
                eq("JetKVM       51.2 °C            0.42 1-min load  "),
                eq("memory      100.0 MiB used     200.0 MiB total   "),
            ]
        );
        let stale = device_rows(Some(&feed), received + Duration::from_secs(50));
        assert_that!(
            stale,
            elements_are![
                eq("JetKVM          – °C               – 1-min load  "),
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
