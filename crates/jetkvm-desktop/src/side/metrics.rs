//! The Metrics tab: the latency and where it comes from, then the JetKVM, the network and
//! this client.

use std::collections::HashMap;
use std::time::Instant;

use egui::{Align2, Color32, CornerRadius, Id, Rect, Sense, Ui, pos2, vec2};

use super::counter::Counter;
use super::graph;
use super::history::{History, Metric, Values};
use super::snapshot::{Snapshot, Stream};
use super::theme::{Face, Palette, ink_on, mix};
use super::view::{MARGIN, SMALL, TEXT, write, write_dotted, write_number};
use crate::audio::microphone::Light;

/// The points a curve gets between two measurements, which are about 10 points apart.
const CURVE_STEPS: u32 = 8;

/// How much longer than usual a part of the latency takes before it counts as trouble, in ms.
const NOTICEABLE: f64 = 9.0;

/// How strongly the bar and the latency graph show a part's color over the background.
const FILL: f32 = 0.86;

/// How long a color takes to change, in seconds.
const FADE: f32 = 0.4;

/// The latency at the top of its graph, unless it is higher, in ms.
const LATENCY_TOP: f64 = 28.0;

const LATENCY_MIN_HEIGHT: f32 = 78.0;
const GRAPH_MIN_HEIGHT: f32 = 30.0;

// Everything else has a fixed height, and the graphs share what the window has left.
const HERO: f32 = 110.0;
const BAR: f32 = 64.0;
const LATENCY_MARGIN: f32 = 14.0;
const SECTION: f32 = 82.0;

/// The least width of a part of the bar, which holds its number, and the gap between two.
const PART_MIN_WIDTH: f32 = 44.0;
const PART_GAP: f32 = 2.0;

/// A part of the latency.
struct Part {
    name: &'static str,
    metric: Metric,
    /// What it usually takes, in ms.
    usual: f64,
    trouble: &'static str,
}

impl Part {
    /// Its value in `values`, unless another part is missing there: only the whole latency is
    /// stacked and split.
    fn stacked(&self, values: &Values) -> Option<f64> {
        PARTS
            .iter()
            .all(|part| values.get(part.metric).is_some())
            .then(|| values.get(self.metric))
            .flatten()
    }
}

/// In the order a frame goes through them; they add up to the latency.
const PARTS: [Part; 2] = [
    Part {
        name: "Network",
        metric: Metric::Network,
        usual: 4.0,
        trouble: "High network latency",
    },
    Part {
        name: "Decode",
        metric: Metric::Decode,
        usual: 10.0,
        trouble: "High decode latency",
    },
];

struct Section {
    name: &'static str,
    /// Its numbers, the first of them as a graph while none is in trouble.
    metrics: &'static [Metric],
    owner: Owner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Device,
    Network,
    Client,
}

/// The sections of the tab, the first of them only for a target that has a JetKVM.
const SECTIONS: [Section; 3] = [
    Section {
        name: "JetKVM",
        metrics: &[Metric::Load, Metric::Temperature, Metric::Memory],
        owner: Owner::Device,
    },
    Section {
        name: "Network",
        metrics: &[
            Metric::Bitrate,
            Metric::RoundTrip,
            Metric::Jitter,
            Metric::Loss,
        ],
        owner: Owner::Network,
    },
    Section {
        name: "Client",
        metrics: &[Metric::Decode, Metric::Cpu, Metric::Dropped],
        owner: Owner::Client,
    },
];

/// How a metric is written and graphed.
struct Scale {
    name: &'static str,
    unit: &'static str,
    /// Above this it is in trouble.
    worry: f64,
    /// The value at the top of its graph, unless it is higher.
    top: f64,
    /// The value at the bottom of its graph.
    floor: f64,
}

fn scale(metric: Metric) -> Scale {
    let scale = |name, unit, worry| Scale {
        name,
        unit,
        worry,
        top: worry,
        floor: 0.0,
    };
    match metric {
        Metric::Network => scale("Network", " ms", f64::INFINITY),
        Metric::Decode => scale("Decode", " ms", 20.0),
        Metric::Bitrate => Scale {
            top: 50.0,
            ..scale("Bitrate", " Mbit/s", f64::INFINITY)
        },
        Metric::RoundTrip => scale("Round trip", " ms", 10.0),
        Metric::Jitter => scale("Jitter", " ms", 5.0),
        Metric::Loss => scale("Loss", "%", 1.0),
        Metric::Load => scale("Load", "%", 100.0),
        Metric::Temperature => Scale {
            floor: 20.0,
            ..scale("Temperature", "°C", 78.0)
        },
        Metric::Memory => scale("Memory", "%", 90.0),
        Metric::Cpu => scale("CPU", "%", 50.0),
        Metric::Dropped => scale("Dropped", "/s", 1.0),
        Metric::Shown | Metric::Sent => scale("Frames", " fps", f64::INFINITY),
    }
}

fn worries(metric: Metric, value: Option<f64>) -> bool {
    value.is_some_and(|value| value > scale(metric).worry)
}

/// A number the tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Number {
    Latency,
    /// A part's average over the time the graphs show.
    Average(Metric),
    Live(Metric),
}

/// What the tab remembers between frames.
#[derive(Default)]
pub struct Metrics {
    numbers: HashMap<Number, Counter>,
    /// The metric the user picked for a section's graph.
    picked: HashMap<&'static str, Metric>,
}

/// One frame of the tab.
struct Frame<'a> {
    ui: &'a mut Ui,
    palette: &'a Palette,
    history: &'a History,
    now: Instant,
}

impl Metrics {
    /// Draws the tab, at least as tall as the `visible` part of the window.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        visible: f32,
        snapshot: &Snapshot,
        palette: &Palette,
        now: Instant,
    ) {
        let mut frame = Frame {
            ui,
            palette,
            history: &snapshot.history,
            now,
        };
        let [_, without_jetkvm @ ..] = &SECTIONS;
        let (sections, count) = if snapshot.has_jetkvm {
            (SECTIONS.as_slice(), 3.0)
        } else {
            (without_jetkvm.as_slice(), 2.0)
        };
        let least = HERO
            + BAR
            + LATENCY_MIN_HEIGHT
            + 2.0 * LATENCY_MARGIN
            + count * (SECTION + GRAPH_MIN_HEIGHT);
        let share = (visible - least).max(0.0) / (5.0 + count);

        let width = frame.ui.available_width();
        let (page, _) = frame
            .ui
            .allocate_exact_size(vec2(width, least + share * (5.0 + count)), Sense::hover());
        let mut top = page.top();
        let mut row = |height: f32| {
            let rect = Rect::from_min_size(pos2(page.left(), top), vec2(width, height));
            top += height;
            rect
        };

        let trouble = self.measure(&frame, sections);
        self.hero(&frame, row(HERO), snapshot, trouble.as_ref());
        let parts = part_colors(&frame, trouble.as_ref());
        self.bar(&frame, row(BAR), &parts);
        row(LATENCY_MARGIN);
        latency_graph(&frame, row(LATENCY_MIN_HEIGHT + 5.0 * share), &parts);
        row(LATENCY_MARGIN);
        let from_hdmi = matches!(&snapshot.stream, Stream::Picture(picture) if picture.from_hdmi);
        for section in sections {
            let rect = row(SECTION + GRAPH_MIN_HEIGHT + share);
            let color = match section.owner {
                // The JetKVM has a color of its own only while it works on the picture.
                Owner::Device if !from_hdmi => palette.quiet,
                Owner::Device => palette.device,
                Owner::Network => palette.network,
                Owner::Client => palette.client,
            };
            let problem = match section.owner {
                Owner::Device => snapshot.device_problem.as_deref(),
                Owner::Network => snapshot.network_hint,
                Owner::Client => None,
            };
            self.section(&mut frame, rect, section, color, problem);
        }
    }

    /// Gives every number its newest goal and moves it a step, and asks for the frame of the next
    /// one; returns what is in trouble.
    fn measure(&mut self, frame: &Frame<'_>, sections: &[Section]) -> Option<Trouble> {
        let Frame { history, now, .. } = *frame;
        let step = |counter: &mut Counter| {
            if let Some(wait) = counter.step(now) {
                frame.ui.ctx().request_repaint_after(wait);
            }
        };
        let recent = |metric| history.recent(now, |values| values.get(metric));
        let mut live = |number, value| {
            let counter = self.numbers.entry(number).or_default();
            counter.aim(value, now);
            step(counter);
        };
        for section in sections {
            for &metric in section.metrics {
                live(Number::Live(metric), recent(metric));
            }
        }
        for metric in [Metric::Shown, Metric::Sent] {
            live(Number::Live(metric), recent(metric));
        }
        let whole = |values: &Values| PARTS.iter().map(|part| values.get(part.metric)).sum();
        live(Number::Latency, history.recent(now, whole));
        for part in &PARTS {
            let counter = self
                .numbers
                .entry(Number::Average(part.metric))
                .or_default();
            counter.follow(history.average(now, |values| part.stacked(values)), now);
            step(counter);
        }

        if worries(Metric::Temperature, recent(Metric::Temperature)) {
            return Some(Trouble {
                text: "High JetKVM temperature",
                part: culprit(&recent).map(|part| part.metric),
            });
        }
        culprit(&recent).map(|part| Trouble {
            text: part.trouble,
            part: Some(part.metric),
        })
    }

    /// The number as text with its `unit`, which one without a value goes without.
    fn text<'a>(&self, number: Number, unit: &'a str) -> (String, &'a str) {
        match self.numbers.get(&number).and_then(Counter::text) {
            Some(text) => (text, unit),
            None => ("–".to_owned(), ""),
        }
    }

    /// The latency in large, what the viewer shows, and whether all is well.
    fn hero(&self, frame: &Frame<'_>, rect: Rect, snapshot: &Snapshot, trouble: Option<&Trouble>) {
        let Frame { ui, palette, .. } = frame;
        let (left, right) = (rect.left() + MARGIN, rect.right() - MARGIN);
        let line = |y: f32, text: &str, color: Color32| {
            write(
                ui,
                pos2(left, y),
                Align2::LEFT_TOP,
                text,
                Face::Regular,
                TEXT,
                color,
            );
        };
        line(rect.top() + 8.0, "Latency", palette.quiet);
        let verdict = rect.top() + 92.0;
        match &snapshot.stream {
            Stream::Picture(picture) => {
                write(
                    ui,
                    pos2(right, rect.top() + 8.0),
                    Align2::RIGHT_TOP,
                    &picture.name,
                    Face::Regular,
                    TEXT,
                    palette.quiet,
                );
                let (latency, unit) = self.text(Number::Latency, "ms");
                let digits = write(
                    ui,
                    pos2(left - 3.0, rect.top() + 59.0),
                    Align2::LEFT_CENTER,
                    &latency,
                    Face::Headline,
                    60.0,
                    palette.ink,
                );
                write(
                    ui,
                    pos2(digits.right() + 3.0, rect.top() + 85.0),
                    Align2::LEFT_BOTTOM,
                    unit,
                    Face::Regular,
                    22.0,
                    palette.quiet,
                );
                match trouble {
                    Some(trouble) => line(verdict, trouble.text, palette.trouble_ink),
                    None => line(verdict, "Normal", palette.ink),
                }
                self.frames(ui, pos2(right, verdict), palette);
            }
            Stream::Absent(absence) => {
                write(
                    ui,
                    pos2(left - 1.0, rect.top() + 62.0),
                    Align2::LEFT_CENTER,
                    absence.headline,
                    Face::Medium,
                    34.0,
                    palette.ink,
                );
                let mut job = egui::text::LayoutJob::single_section(
                    absence.text.clone(),
                    Face::Regular.format(TEXT, palette.ink),
                );
                // The viewer shows a long reason whole.
                job.wrap = egui::text::TextWrapping::truncate_at_width(right - left);
                let galley = ui.painter().layout_job(job);
                ui.painter()
                    .galley(pos2(left, verdict), galley, palette.ink);
            }
        }
        // Below the name of the picture, also while there is none, as the microphone can record then.
        let microphone = match snapshot.microphone.light {
            Light::Off => return,
            Light::On => "Microphone on",
            Light::Stopping => "Microphone stopping",
        };
        write_dotted(
            ui,
            pos2(right, rect.top() + 28.5),
            Align2::RIGHT_TOP,
            microphone,
            TEXT,
            [palette.trouble, palette.quiet],
        );
    }

    /// The frames shown, of those the target's picture has where that is known, right-aligned at
    /// `position`.
    fn frames(&self, ui: &Ui, position: egui::Pos2, palette: &Palette) {
        let mut job = egui::text::LayoutJob::default();
        let number = Face::Number.format(TEXT, palette.quiet);
        let word = Face::Regular.format(TEXT, palette.quiet);
        let (shown, _) = self.text(Number::Live(Metric::Shown), "");
        job.append(&shown, 0.0, number.clone());
        let sent = self.numbers.get(&Number::Live(Metric::Sent));
        if let Some(sent) = sent.and_then(Counter::text) {
            job.append(" of ", 0.0, word.clone());
            job.append(&sent, 0.0, number);
        }
        job.append(" fps", 0.0, word);
        let galley = ui.painter().layout_job(job);
        let corner = Align2::RIGHT_TOP.anchor_size(position, galley.size()).min;
        ui.painter().galley(corner, galley, palette.quiet);
    }

    /// The latency split into its parts, by their averages, and their names.
    fn bar(&self, frame: &Frame<'_>, rect: Rect, parts: &[Color32]) {
        let Frame {
            ui,
            palette,
            history,
            now,
        } = frame;
        let bar = Rect::from_min_size(
            pos2(rect.left() + MARGIN - 6.0, rect.top() + 18.0),
            vec2(rect.width() - 2.0 * (MARGIN - 6.0), 22.0),
        );
        let averages = PARTS.map(|part| history.average(*now, |values| part.stacked(values)));
        let Some(whole) = averages.iter().copied().sum::<Option<f64>>() else {
            return;
        };
        // What the least widths leave is shared by length.
        let free = bar.width() - PART_GAP - 2.0 * PART_MIN_WIDTH;
        let mut left = bar.left();
        let mut legend = rect.left() + MARGIN;
        for (index, (part, average)) in PARTS.iter().zip(averages).enumerate() {
            let color = parts.get(index).copied().unwrap_or(palette.quiet);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a share from 0 to 1 needs no more than f32's precision"
            )]
            let share = (average.unwrap_or_default() / whole.max(f64::EPSILON)) as f32;
            let width = PART_MIN_WIDTH + free * share;
            let segment = Rect::from_min_size(pos2(left, bar.top()), vec2(width, bar.height()));
            left += width + PART_GAP;
            let (first, last) = (index == 0, index + 1 == PARTS.len());
            let corner = |outer: bool| if outer { 7 } else { 2 };
            ui.painter().rect_filled(
                segment,
                CornerRadius {
                    nw: corner(first),
                    sw: corner(first),
                    ne: corner(last),
                    se: corner(last),
                },
                color,
            );
            write_number(
                ui,
                segment.center(),
                Align2::CENTER_CENTER,
                self.text(Number::Average(part.metric), " ms"),
                SMALL,
                ink_on(color),
            );

            let name = write_dotted(
                ui,
                pos2(legend + 12.0, bar.bottom() + 16.5),
                Align2::LEFT_CENTER,
                part.name,
                SMALL,
                [color, palette.quiet],
            );
            legend = name.right() + 14.0;
        }
    }

    /// One section: its name, its numbers, and the graph of one of them or its `problem`.
    fn section(
        &mut self,
        frame: &mut Frame<'_>,
        rect: Rect,
        section: &Section,
        color: Color32,
        problem: Option<&str>,
    ) {
        let Frame { ui, palette, .. } = frame;
        let left = rect.left() + MARGIN;
        write(
            ui,
            pos2(left, rect.top() + 16.0),
            Align2::LEFT_TOP,
            section.name,
            Face::Medium,
            TEXT,
            palette.ink,
        );
        // The JetKVM has no numbers while it has a problem.
        if let Some(problem) = problem.filter(|_| section.owner == Owner::Device) {
            write(
                ui,
                pos2(left, rect.top() + 40.0),
                Align2::LEFT_TOP,
                problem,
                Face::Regular,
                SMALL,
                palette.quiet,
            );
            return;
        }

        let in_trouble = |metric: Metric| {
            worries(
                metric,
                self.numbers
                    .get(&Number::Live(metric))
                    .and_then(Counter::goal),
            )
        };
        let mut chosen = self.picked.get(section.name).copied().or_else(|| {
            section
                .metrics
                .iter()
                .copied()
                .find(|&metric| in_trouble(metric))
                .or(section.metrics.first().copied())
        });
        // The first column takes what the others leave.
        let widths = [rect.width() - 2.0 * MARGIN - 196.0, 76.0, 76.0, 44.0];
        let mut column = left;
        for (&metric, width) in section.metrics.iter().zip(widths) {
            let cell = Rect::from_min_size(pos2(column, rect.top() + 40.0), vec2(width, 33.0));
            column += width;
            let Scale { name, unit, .. } = scale(metric);
            let response = ui.interact(cell, Id::unique((section.name, name)), Sense::click());
            if response.clicked() {
                self.picked.insert(section.name, metric);
                chosen = Some(metric);
            }
            let ink = if chosen == Some(metric) || response.hovered() {
                palette.ink
            } else {
                palette.quiet
            };
            write(
                ui,
                cell.min,
                Align2::LEFT_TOP,
                name,
                Face::Regular,
                SMALL,
                ink,
            );
            write_number(
                ui,
                pos2(cell.left(), cell.top() + 15.0),
                Align2::LEFT_TOP,
                self.text(Number::Live(metric), unit),
                TEXT,
                if in_trouble(metric) {
                    palette.trouble_ink
                } else {
                    ink
                },
            );
        }
        let graph = Rect::from_min_max(pos2(rect.left(), rect.top() + 81.0), rect.max);
        if let Some(problem) = problem {
            let font = Face::Regular.format(SMALL, palette.ink).font_id;
            let width = rect.width() - 2.0 * MARGIN;
            let painter = ui.painter();
            let text = painter.layout(problem.to_owned(), font, palette.ink, width);
            painter.galley(pos2(left, graph.top()), text, palette.ink);
        } else if let Some(metric) = chosen {
            let trouble = in_trouble(metric);
            metric_graph(frame, graph, section.name, metric, color, trouble);
        }
    }
}

/// What is wrong, in words, and which part of the latency it shows in.
struct Trouble {
    text: &'static str,
    part: Option<Metric>,
}

/// The part furthest over its usual share of the latency, once that is enough to notice.
fn culprit(recent: &impl Fn(Metric) -> Option<f64>) -> Option<&'static Part> {
    PARTS
        .iter()
        .filter_map(|part| Some((recent(part.metric)? - part.usual, part)))
        .filter(|(over, _)| *over > NOTICEABLE)
        .max_by(|(one, _), (other, _)| one.total_cmp(other))
        .map(|(_, part)| part)
}

/// The color of each part now, on its way to the color of trouble or back.
fn part_colors(frame: &Frame<'_>, trouble: Option<&Trouble>) -> [Color32; 2] {
    let Frame { ui, palette, .. } = frame;
    let culprit = trouble.and_then(|trouble| trouble.part);
    PARTS.map(|part| {
        let own = match part.metric {
            Metric::Network => palette.network,
            _ => palette.client,
        };
        let alarm = ui.ctx().animate_bool_with_time(
            Id::unique(("part", part.name)),
            culprit == Some(part.metric),
            FADE,
        );
        mix(palette.surface, mix(own, palette.trouble, alarm), FILL)
    })
}

/// The latency over time, its parts stacked in the order a frame goes through them, the
/// first on top.
fn latency_graph(frame: &Frame<'_>, rect: Rect, parts: &[Color32]) {
    let Frame {
        ui, history, now, ..
    } = frame;
    let sum = |values: &Values, from: usize| {
        PARTS
            .iter()
            .skip(from)
            .map(|part| part.stacked(values))
            .sum::<Option<f64>>()
    };
    let highest = PARTS
        .iter()
        .filter_map(|part| history.highest(part.metric))
        .sum::<f64>();
    let top = eased_top(ui, "latency", highest.max(LATENCY_TOP));
    // Each layer reaches down to the bottom and the next one is drawn over it.
    for (index, color) in parts.iter().enumerate() {
        for curve in history.curves(*now, CURVE_STEPS, |values| sum(values, index)) {
            let line = graph::place(&curve, rect, 0.0, top);
            graph::area(ui.painter(), &line, rect, |_| *color);
        }
    }
}

fn metric_graph(
    frame: &Frame<'_>,
    rect: Rect,
    section: &'static str,
    metric: Metric,
    color: Color32,
    trouble: bool,
) {
    let Frame {
        ui,
        palette,
        history,
        now,
    } = frame;
    let Scale { top, floor, .. } = scale(metric);
    let highest = history.highest(metric).unwrap_or(top).max(top);
    let top = eased_top(ui, (section, scale(metric).name), highest);
    let alarm = ui
        .ctx()
        .animate_bool_with_time(Id::unique(("graph", section)), trouble, FADE);
    for curve in history.curves(*now, CURVE_STEPS, |values| values.get(metric)) {
        let line = graph::place(&curve, rect, floor, top);
        graph::line(ui.painter(), line, rect, mix(color, palette.trouble, alarm));
    }
}

/// The value at the top of a graph, which glides to `highest` instead of jumping.
fn eased_top(ui: &Ui, graph: impl std::hash::Hash + std::fmt::Debug, highest: f64) -> f64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the top of a graph needs no more than f32's precision"
    )]
    let highest = highest as f32;
    f64::from(
        ui.ctx()
            .animate_value_with_time(Id::unique(("top", graph)), highest, 0.6),
    )
}
