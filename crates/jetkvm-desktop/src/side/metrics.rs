//! The Metrics tab: the latency, the way the picture takes and where the latency comes from, then the
//! other computer, the JetKVM, the network and this computer.

use std::collections::HashMap;
use std::time::Instant;

use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align2, Color32, CornerRadius, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use strum::VariantArray as _;

use super::counter::Counter;
use super::diagram::{self, Diagram, Scene};
use super::graph;
use super::history::{History, Metric, Values};
use super::path::{Cable, Encoder, Flow, Jetkvm, Link, Path};
use super::snapshot::{Picture, Snapshot, Stream};
use super::theme::{Face, Palette, ink_on, mix};
use super::view::{
    MARGIN, SMALL, TEXT, announce, read, write, write_dotted, write_job, write_number,
};
use crate::audio::microphone::Light;
use crate::measure::{Latency, Part};
use crate::verdict::{self, Verdict};

/// The points a curve gets between two measurements, which are about 10 points apart.
const CURVE_STEPS: u32 = 8;

/// How strongly the bar and the latency graph show a part's color over the background.
const FILL: f32 = 0.86;

/// How long a color takes to change, in seconds.
const FADE: f32 = 0.4;

/// The latency at the top of its graph, unless it is higher, in ms.
const LATENCY_TOP: f64 = 28.0;

const LATENCY_MIN_HEIGHT: f32 = 78.0;
const GRAPH_MIN_HEIGHT: f32 = 24.0;

// Everything else has a fixed height, and the graphs share what the window has left.
const HERO: f32 = 110.0;
const PATH: f32 = 104.0;
const BAR: f32 = 64.0;
const LATENCY_MARGIN: f32 = 14.0;
const SECTION: f32 = 77.0;

/// The least width of a part of the bar, which holds its number, and the gap between two.
const PART_MIN_WIDTH: f32 = 44.0;
const PART_GAP: f32 = 2.0;

/// What the section of the other computer says while the pictures do not say how long they took there.
///
/// That is so with OS Services 1.0.0 and with a later one that cannot tell, which look the same
/// from here.
const ENCODE_UNKNOWN: &str =
    "OS Services does not say how long it takes. Version 1.0.0 never does.";

/// A part of the latency, with its color now.
struct Layer {
    part: Part,
    color: Color32,
}

struct Section {
    owner: Owner,
    /// Its numbers, the first of them as a graph while none is in trouble.
    metrics: &'static [Metric],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Owner {
    Computer,
    Device,
    Network,
    Viewer,
}

fn sections(snapshot: &Snapshot) -> Vec<Section> {
    let mut sections = Vec::with_capacity(4);
    if snapshot.path.encoder() == Some(Encoder::Computer) {
        sections.push(Section {
            owner: Owner::Computer,
            metrics: if snapshot.tells_load {
                &[Metric::Part(Part::Encode), Metric::TargetLoad]
            } else {
                &[Metric::Part(Part::Encode)]
            },
        });
    }
    if snapshot.has_jetkvm {
        sections.push(Section {
            owner: Owner::Device,
            metrics: &[Metric::Load, Metric::Temperature, Metric::Memory],
        });
    }
    sections.push(Section {
        owner: Owner::Network,
        metrics: &[
            Metric::Bitrate,
            Metric::RoundTrip,
            Metric::Jitter,
            Metric::Loss,
        ],
    });
    sections.push(Section {
        owner: Owner::Viewer,
        metrics: &[Metric::Part(Part::Decode), Metric::Cpu, Metric::Dropped],
    });
    sections
}

/// How a metric is written and graphed.
struct Scale {
    name: &'static str,
    unit: &'static str,
    /// The value at the top of its graph, unless it is higher.
    top: f64,
    /// The value at the bottom of its graph.
    floor: f64,
}

fn scale(metric: Metric) -> Scale {
    let scale = |name, unit, top| Scale {
        name,
        unit,
        top,
        floor: 0.0,
    };
    match metric {
        Metric::Part(part) => {
            let top = match part {
                Part::Encode => 25.0,
                Part::Network | Part::Decode => 20.0,
            };
            scale(part.name(), " ms", top)
        }
        Metric::Bitrate => scale("Bitrate", " Mbit/s", 50.0),
        Metric::RoundTrip => scale("Round trip", " ms", 10.0),
        Metric::Jitter => scale("Jitter", " ms", metric.limit()),
        Metric::Loss => scale("Loss", "%", metric.limit()),
        Metric::Load => scale("Load", "%", metric.limit()),
        Metric::Temperature => Scale {
            floor: 20.0,
            ..scale("Temperature", "°C", metric.limit())
        },
        Metric::Memory => scale("Memory", "%", metric.limit()),
        Metric::Cpu => scale("CPU", "%", metric.limit()),
        Metric::TargetLoad => scale("CPU", "%", 100.0),
        Metric::Dropped => scale("Dropped", "/s", metric.limit()),
        Metric::Shown => scale("Frames", " fps", f64::INFINITY),
    }
}

/// A number the tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Number {
    /// The latency, which is another number with the time to encode in it than without.
    Latency {
        counts_encode: bool,
    },
    /// A part's average over the time the graphs show.
    Average(Part),
    Live(Metric),
}

/// What the tab remembers between frames.
#[derive(Default)]
pub struct Metrics {
    numbers: HashMap<Number, Counter>,
    /// The metric the user picked for a section's graph.
    picked: HashMap<Owner, Metric>,
    diagram: Diagram,
}

/// One frame of the tab.
struct Frame<'a> {
    ui: &'a mut Ui,
    palette: &'a Palette,
    history: &'a History,
    now: Instant,
    /// The latency of the last seconds, which is the large number.
    live: Option<Latency>,
    /// The latency of the time the graphs show, which the bar splits.
    shown: Option<Latency>,
}

impl Metrics {
    /// A session can change while another tab is open.
    pub fn clear_counters(&mut self) {
        self.numbers.clear();
    }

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
            live: snapshot.history.live(),
            shown: snapshot.history.shown(now),
        };
        let sections = sections(snapshot);
        let count: f32 = sections.iter().map(|_| 1.0).sum();
        let least = HERO
            + PATH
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

        self.measure(&frame, &sections);
        self.hero(&frame, row(HERO), snapshot);
        let path = row(PATH);
        let path = Rect::from_min_size(
            path.min + vec2(MARGIN, 26.0),
            vec2(width - 2.0 * MARGIN, diagram::HEIGHT),
        );
        let scene = Scene {
            path: snapshot.path,
            computer: snapshot.computer(),
            address: &snapshot.address,
            trouble: frame.history.verdict().bad(),
            is_hot: frame.history.hot,
            palette,
        };
        self.diagram.show(frame.ui, path, &scene, now);
        let parts = layers(&frame);
        self.bar(&frame, row(BAR), &parts);
        row(LATENCY_MARGIN);
        latency_graph(&frame, row(LATENCY_MIN_HEIGHT + 5.0 * share), &parts);
        row(LATENCY_MARGIN);
        let encoder = snapshot.path.encoder();
        let jetkvm_works = snapshot.path.is_shown() && encoder == Some(Encoder::Jetkvm);
        let encode_unknown = frame.live.is_some_and(|latency| latency.encode.is_none());
        for section in sections {
            let rect = row(SECTION + GRAPH_MIN_HEIGHT + share);
            let color = match section.owner {
                // The JetKVM has a color of its own only while it works on the picture.
                Owner::Device if !jetkvm_works => palette.quiet,
                Owner::Computer | Owner::Device => palette.encode,
                Owner::Network => palette.network,
                Owner::Viewer => palette.client,
            };
            let problem = match section.owner {
                Owner::Computer => encode_unknown.then_some(ENCODE_UNKNOWN),
                Owner::Device => snapshot.device_problem.as_deref(),
                Owner::Network => snapshot.network_hint,
                Owner::Viewer => None,
            };
            let name = match section.owner {
                Owner::Computer => snapshot.computer().unwrap_or(diagram::UNNAMED),
                Owner::Device => "JetKVM",
                Owner::Network => "Network",
                Owner::Viewer => diagram::HERE,
            };
            self.section(&mut frame, rect, &section, name, color, problem);
        }
    }

    /// Moves each number towards its goal and schedules the next step.
    fn measure(&mut self, frame: &Frame<'_>, sections: &[Section]) {
        let Frame { history, now, .. } = *frame;
        let counts_encode = frame.live.is_some_and(|latency| latency.encode.is_some());
        // A number that returns starts at its new value, even if it has the same name.
        self.numbers.retain(|number, _| match number {
            Number::Latency { counts_encode: was } => *was == counts_encode,
            Number::Average(_) | Number::Live(Metric::Shown) => true,
            Number::Live(metric) => sections
                .iter()
                .any(|section| section.metrics.contains(metric)),
        });
        let mut update = |number| {
            let counter = self.numbers.entry(number).or_default();
            // The latency and its parts follow every reading that can change the verdict.
            match number {
                Number::Latency { .. } => {
                    counter.follow(frame.live.map(|latency| latency.sum()), now);
                }
                Number::Live(Metric::Part(part)) => {
                    counter.follow(frame.live.and_then(|latency| latency.of(part)), now);
                }
                Number::Average(part) => {
                    counter.follow(frame.shown.and_then(|latency| latency.of(part)), now);
                }
                Number::Live(metric) => {
                    counter.aim(history.recent(now, |values| values.get(metric)), now);
                }
            }
            if let Some(wait) = counter.step(now) {
                frame.ui.ctx().request_repaint_after(wait);
            }
        };
        for section in sections {
            for &metric in section.metrics {
                update(Number::Live(metric));
            }
        }
        update(Number::Live(Metric::Shown));
        update(Number::Latency { counts_encode });
        for &part in Part::VARIANTS {
            update(Number::Average(part));
        }
    }

    /// The number as text with its `unit`, which one without a value goes without.
    fn text<'a>(&self, number: Number, unit: &'a str) -> (String, &'a str) {
        match self.numbers.get(&number).and_then(Counter::text) {
            Some(text) => (text, unit),
            None => ("–".to_owned(), ""),
        }
    }

    /// The latency in large, what the viewer shows, and whether all is well.
    fn hero(&self, frame: &Frame<'_>, rect: Rect, snapshot: &Snapshot) {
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
        let name = match frame.live {
            Some(latency) if latency.encode.is_some() => "End-to-end latency",
            Some(_) | None => "Latency",
        };
        line(rect.top() + 8.0, name, palette.quiet);
        let below = rect.top() + 92.0;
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
                self.latency(frame, pos2(left, rect.top()), snapshot.path, name);
                let verdict = if frame.history.hot {
                    Some(("High JetKVM temperature", palette.trouble_ink))
                } else {
                    frame.live.map(|_| match frame.history.verdict() {
                        Verdict::Good => ("Normal", palette.ink),
                        Verdict::Slow(part) => (verdict::words(part), palette.ink),
                        Verdict::Bad(part) => (verdict::words(part), palette.trouble_ink),
                    })
                };
                if let Some((text, color)) = verdict {
                    line(below, text, color);
                    announce(ui, rect, Id::unique("stream status"), text);
                }
                self.frames(ui, pos2(right, below), picture, palette);
            }
            Stream::Absent(absence) => {
                announce(ui, rect, Id::unique("stream status"), absence.headline);
                read(ui, rect, "stream details", || &absence.text);
                let ink = match snapshot.path.link {
                    Link::Connected {
                        picture: Flow::Missing,
                        ..
                    } => palette.trouble_ink,
                    _ => palette.ink,
                };
                write(
                    ui,
                    pos2(left - 1.0, rect.top() + 62.0),
                    Align2::LEFT_CENTER,
                    absence.headline,
                    Face::Medium,
                    34.0,
                    ink,
                );
                let mut job = LayoutJob::single_section(
                    absence.text.clone(),
                    Face::Regular.format(TEXT, palette.ink),
                );
                // The viewer shows a long reason whole.
                job.wrap = TextWrapping::truncate_at_width(right - left);
                let galley = ui.painter().layout_job(job);
                ui.painter().galley(pos2(left, below), galley, palette.ink);
            }
        }
        // Below the name of the picture, also while there is none, as the microphone can record then.
        let microphone = match snapshot.audio.light {
            Light::Off => return,
            Light::On => "Microphone on",
            Light::Stopping => "Microphone stopping",
        };
        let place = write_dotted(
            ui,
            pos2(right, rect.top() + 28.5),
            Align2::RIGHT_TOP,
            microphone,
            TEXT,
            [palette.trouble, palette.quiet],
        );
        read(ui, place, "microphone light", || microphone);
    }

    /// The latency in large with its unit, and which part of the way is not in it, below `top_left`.
    fn latency(&self, frame: &Frame<'_>, top_left: Pos2, path: Path, name: &str) {
        let Frame { ui, palette, .. } = frame;
        let counts_encode = frame.live.map(|latency| latency.encode.is_some());
        let number = Number::Latency {
            counts_encode: counts_encode == Some(true),
        };
        let (latency, unit) = self.text(number, "ms");
        let digits = write(
            ui,
            top_left + vec2(-3.0, 59.0),
            Align2::LEFT_CENTER,
            &latency,
            Face::Headline,
            60.0,
            palette.ink,
        );
        let unit = write(
            ui,
            pos2(digits.right() + 3.0, top_left.y + 85.0),
            Align2::LEFT_BOTTOM,
            unit,
            Face::Regular,
            22.0,
            palette.quiet,
        );
        let [note, qualification] = left_out(counts_encode, path);
        if let Some(latency) = frame.live {
            read(ui, digits.union(unit), "latency", || {
                format!("{name}, {:.0} milliseconds{qualification}", latency.sum())
            });
        }
        write(
            ui,
            pos2(unit.right() + 6.0, top_left.y + 82.0),
            Align2::LEFT_BOTTOM,
            note,
            Face::Regular,
            TEXT,
            palette.quiet,
        );
    }

    /// Shows the measured frame rate beside the screen's refresh rate, right-aligned at `position`.
    /// A change of display mode takes effect at once.
    fn frames(&self, ui: &Ui, position: egui::Pos2, picture: &Picture, palette: &Palette) {
        let mut job = LayoutJob::default();
        let number = Face::Number.format(TEXT, palette.quiet);
        let word = Face::Regular.format(TEXT, palette.quiet);
        let (shown, _) = self.text(Number::Live(Metric::Shown), "");
        job.append(&shown, 0.0, number.clone());
        if let Some(rate) = &picture.rate {
            job.append(" of ", 0.0, word.clone());
            job.append(rate, 0.0, number);
        }
        job.append(" fps", 0.0, word);
        let galley = ui.painter().layout_job(job);
        let place = Align2::RIGHT_TOP.anchor_size(position, galley.size());
        read(ui, place, "picture rate", || {
            let shown = self.reading(Number::Live(Metric::Shown), "");
            match &picture.rate {
                Some(rate) => format!("{}, {shown} of {rate} fps", picture.name),
                None => format!("{}, {shown} fps", picture.name),
            }
        });
        ui.painter().galley(place.min, galley, palette.quiet);
    }

    /// The latency split into its parts, by their averages, and their names.
    fn bar(&self, frame: &Frame<'_>, rect: Rect, parts: &[Layer]) {
        let Frame {
            ui, palette, shown, ..
        } = frame;
        let Some(shown) = *shown else {
            return;
        };
        let bar = Rect::from_min_size(
            pos2(rect.left() + MARGIN - 6.0, rect.top() + 18.0),
            vec2(rect.width() - 2.0 * (MARGIN - 6.0), 22.0),
        );
        // Without it, the parts would pass for the whole.
        let unknown = shown.encode.is_none();
        let split: Vec<_> = parts
            .iter()
            .filter_map(|layer| Some((layer, shown.of(layer.part)?)))
            .collect();
        let corners = |first, last| {
            let corner = |outer| if outer { 7 } else { 2 };
            CornerRadius {
                nw: corner(first),
                sw: corner(first),
                ne: corner(last),
                se: corner(last),
            }
        };
        let segment = |left: f32, width: f32| {
            Rect::from_min_size(pos2(left, bar.top()), vec2(width, bar.height()))
        };
        let write_share = |segment: Rect, number: &str, unit, ink| {
            let mut job = LayoutJob::default();
            job.append(number, 0.0, Face::MediumNumber.format(SMALL, ink));
            job.append(unit, 0.0, Face::Medium.format(SMALL, ink));
            write_job(ui, segment.center(), Align2::CENTER_CENTER, job);
        };
        let mut left = bar.left();
        let encode = parts
            .iter()
            .find(|layer| layer.part == Part::Encode)
            .map_or(palette.quiet, |layer| layer.color);
        if unknown {
            let segment = segment(left, PART_MIN_WIDTH);
            left += PART_MIN_WIDTH + PART_GAP;
            ui.painter().rect_stroke(
                segment,
                corners(true, false),
                Stroke::new(1.0, encode),
                StrokeKind::Inside,
            );
            write_share(segment, "?", "", palette.quiet);
            read(ui, segment, "unknown encode", || "Encode unknown");
        }
        let gaps: f32 = split.iter().skip(1).map(|_| PART_GAP).sum();
        let averages: Vec<_> = split.iter().map(|(_, average)| *average).collect();
        let widths = widths(&averages, bar.right() - left - gaps);
        for (index, ((Layer { part, color }, _), width)) in split.iter().zip(widths).enumerate() {
            let segment = segment(left, width);
            left += width + PART_GAP;
            let corners = corners(index == 0 && !unknown, index + 1 == split.len());
            ui.painter().rect_filled(segment, corners, *color);
            let average = Number::Average(*part);
            let (number, unit) = self.text(average, " ms");
            write_share(segment, &number, unit, ink_on(*color));
            read(ui, segment, ("average", part), || {
                format!("Average {}, {}", part.name(), self.reading(average, unit))
            });
        }

        let unknown = unknown.then_some(("Encode unknown", encode));
        let known = split
            .iter()
            .map(|(layer, _)| (layer.part.name(), layer.color));
        let mut legend = rect.left() + MARGIN;
        for (name, color) in unknown.into_iter().chain(known) {
            let name = write_dotted(
                ui,
                pos2(legend + 12.0, bar.bottom() + 16.5),
                Align2::LEFT_CENTER,
                name,
                SMALL,
                [color, palette.quiet],
            );
            legend = name.right() + 14.0;
        }
        // The large number is live, and can be another one than the sum of these.
        write(
            ui,
            pos2(rect.right() - MARGIN, bar.bottom() + 16.5),
            Align2::RIGHT_CENTER,
            "avg",
            Face::Regular,
            SMALL,
            palette.quiet,
        );
    }

    /// A reader gets the measurement once, without the steps of the animation.
    fn reading(&self, number: Number, unit: &str) -> String {
        match self.numbers.get(&number).and_then(Counter::goal) {
            None => "Unavailable".to_owned(),
            Some(value) if value > 0.0 && value < 0.5 => format!("Less than 1{unit}"),
            Some(value) => format!("{value:.0}{unit}"),
        }
    }

    fn describe(
        &self,
        response: &egui::Response,
        owner: &str,
        metric: Metric,
        selected: bool,
        trouble: bool,
    ) {
        response.ctx.accesskit_node_builder(response.id, |node| {
            let Scale { name, unit, .. } = scale(metric);
            node.set_role(egui::Role::Button);
            node.set_label(format!("{owner}, {name}"));
            node.set_toggled(selected.into());
            let value = self.reading(Number::Live(metric), unit);
            node.set_description(if trouble {
                format!("{value}, high")
            } else {
                value
            });
        });
    }

    /// One section: its name, its numbers, and the graph of one of them or its `problem`.
    fn section(
        &mut self,
        frame: &mut Frame<'_>,
        rect: Rect,
        section: &Section,
        owner: &str,
        color: Color32,
        problem: Option<&str>,
    ) {
        let Frame { ui, palette, .. } = frame;
        let left = rect.left() + MARGIN;
        let mut job =
            LayoutJob::single_section(owner.to_owned(), Face::Medium.format(TEXT, palette.ink));
        job.wrap = TextWrapping::truncate_at_width(rect.width() - 2.0 * MARGIN);
        let galley = ui.painter().layout_job(job);
        ui.painter()
            .galley(pos2(left, rect.top() + 14.0), galley, palette.ink);
        // The JetKVM has no numbers while it has a problem.
        if let Some(problem) = problem.filter(|_| section.owner == Owner::Device) {
            read(ui, rect, ("problem", section.owner), || {
                format!("{owner}, {problem}")
            });
            write(
                ui,
                pos2(left, rect.top() + 37.0),
                Align2::LEFT_TOP,
                problem,
                Face::Regular,
                SMALL,
                palette.quiet,
            );
            return;
        }

        let in_trouble = |metric| match metric {
            Metric::Part(part) => frame.history.verdict().bad() == Some(part),
            Metric::Jitter => frame.history.high_jitter,
            Metric::Loss => frame.history.high_loss,
            Metric::Temperature => frame.history.hot,
            Metric::Load | Metric::Memory | Metric::Cpu | Metric::TargetLoad | Metric::Dropped => {
                self.numbers
                    .get(&Number::Live(metric))
                    .and_then(Counter::goal)
                    .is_some_and(|value| value > metric.limit())
            }
            Metric::Bitrate | Metric::RoundTrip | Metric::Shown => false,
        };
        // The first column takes what the others leave.
        let widths = [rect.width() - 2.0 * MARGIN - 196.0, 76.0, 76.0, 44.0];
        let mut column = left;
        let mut buttons = Vec::with_capacity(section.metrics.len());
        for (&metric, width) in section.metrics.iter().zip(widths) {
            let cell = Rect::from_min_size(pos2(column, rect.top() + 37.0), vec2(width, 33.0));
            column += width;
            let response = ui.interact(cell, Id::unique((section.owner, metric)), Sense::click());
            if response.clicked() {
                self.picked.insert(section.owner, metric);
            }
            buttons.push(response);
        }
        let picked = self.picked.get(&section.owner).copied();
        // The new session may lack the metric picked in the previous one.
        let picked = picked.filter(|metric| section.metrics.contains(metric));
        let chosen = picked.or_else(|| {
            section
                .metrics
                .iter()
                .copied()
                .find(|&metric| in_trouble(metric))
                .or(section.metrics.first().copied())
        });
        for (&metric, response) in section.metrics.iter().zip(buttons) {
            let cell = response.rect;
            let Scale { name, unit, .. } = scale(metric);
            let trouble = in_trouble(metric);
            self.describe(&response, owner, metric, chosen == Some(metric), trouble);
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
                if trouble { palette.trouble_ink } else { ink },
            );
        }
        let graph = Rect::from_min_max(pos2(rect.left(), rect.top() + SECTION), rect.max);
        // A missing encode time leaves the CPU graph available.
        let problem = problem.filter(|_| chosen != Some(Metric::TargetLoad));
        if let Some(problem) = problem {
            read(ui, graph, ("problem", section.owner), || problem);
            let font = Face::Regular.format(SMALL, palette.ink).font_id;
            let width = rect.width() - 2.0 * MARGIN;
            let painter = ui.painter();
            let text = painter.layout(problem.to_owned(), font, palette.ink, width);
            painter.galley(pos2(left, graph.top()), text, palette.ink);
        } else if let Some(metric) = chosen {
            let trouble = in_trouble(metric);
            metric_graph(frame, graph, section.owner, metric, color, trouble);
        }
    }
}

/// What the latency leaves out, in print and in speech.
fn left_out(counts_encode: Option<bool>, path: Path) -> [&'static str; 2] {
    // It passes the picture on, and does not say how long that takes.
    let is_passed_on = path.jetkvm == Some(Jetkvm::OnTheWay(Some(Cable::Usb)));
    match (counts_encode, is_passed_on) {
        (Some(true), true) => ["+ JetKVM", ", excluding JetKVM forwarding time"],
        (Some(false), true) => [
            "+ encode + JetKVM",
            ", excluding encoding and JetKVM forwarding time",
        ],
        (Some(false), false) => ["+ encode", ", excluding encoding time"],
        (Some(true), false) | (None, _) => ["", ""],
    }
}

/// How wide each part of the bar is in `room`: its share by its average, but no less than its number
/// needs.
fn widths(averages: &[f64], room: f32) -> Vec<f32> {
    let least = f64::from(PART_MIN_WIDTH);
    let mut scale = f64::from(room) / averages.iter().sum::<f64>();
    // A part that is widened takes from the others, after which another one can be too narrow.
    for _ in averages {
        let (mut left, mut shared) = (f64::from(room), 0.0);
        for average in averages {
            if average * scale < least {
                left -= least;
            } else {
                shared += average;
            }
        }
        scale = left / shared;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a width on the screen needs no more than f32's precision"
    )]
    let width = |average: &f64| (average * scale).max(least) as f32;
    averages.iter().map(width).collect()
}

/// The parts of the latency, each in its color now, on its way to the color of trouble or back.
fn layers(frame: &Frame<'_>) -> Vec<Layer> {
    let Frame { ui, palette, .. } = frame;
    let bad = frame.history.verdict().bad();
    Part::VARIANTS
        .iter()
        .map(|&part| {
            let own = match part {
                Part::Encode => palette.encode,
                Part::Network => palette.network,
                Part::Decode => palette.client,
            };
            let alarm = ui.ctx().animate_bool_with_time(
                Id::unique(("part", part.name())),
                bad == Some(part),
                FADE,
            );
            let color = mix(palette.surface, mix(own, palette.trouble, alarm), FILL);
            Layer { part, color }
        })
        .collect()
}

/// The latency over time, its parts stacked in the order a frame goes through them, the
/// first on top.
fn latency_graph(frame: &Frame<'_>, rect: Rect, parts: &[Layer]) {
    let Frame {
        ui, history, now, ..
    } = frame;
    let sum = |values: &Values, from: usize| {
        let parts = parts.iter().skip(from);
        let parts = parts.map(|layer| values.latency.and_then(|latency| latency.of(layer.part)));
        parts.sum::<Option<f64>>()
    };
    let highest = parts
        .iter()
        .filter_map(|layer| history.highest(Metric::Part(layer.part)))
        .sum::<f64>();
    let top = eased_top(ui, "latency", highest.max(LATENCY_TOP));
    // Each layer reaches down to the bottom and the next one is drawn over it.
    // That of the encoding has a gap wherever its time was unknown.
    for (index, layer) in parts.iter().enumerate() {
        for curve in history.curves(*now, CURVE_STEPS, |values| sum(values, index)) {
            let line = graph::place(&curve, rect, 0.0, top);
            graph::area(ui.painter(), &line, rect, |_| layer.color);
        }
    }
}

fn metric_graph(
    frame: &Frame<'_>,
    rect: Rect,
    section: Owner,
    metric: Metric,
    color: Color32,
    trouble: bool,
) {
    let Frame {
        ui,
        palette,
        history,
        now,
        ..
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

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The bar is split by length, and a part too short for its number takes what that needs from the
    /// others, also where that makes a second one too short.
    #[gtest]
    fn the_bar_shows_each_share() {
        for (averages, [encode, network, decode]) in [
            ([10.0, 5.0, 10.0], [120.0, 60.0, 120.0]),
            ([20.0, 1.0, 20.0], [128.0, 44.0, 128.0]),
            ([30.0, 1.0, 6.0], [212.0, 44.0, 44.0]),
        ] {
            let widths = widths(&averages, 300.0);
            expect_that!(
                widths,
                elements_are![near(encode, 0.01), near(network, 0.01), near(decode, 0.01)]
            );
        }
    }
}
