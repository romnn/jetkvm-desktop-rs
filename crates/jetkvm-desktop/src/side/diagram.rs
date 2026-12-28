//! Draws the way the picture takes: the devices on it, and what is between them.
//!
//! Each state has a layout of its own, and what changes moves from one to the next.
//! The picture takes the way with the thick line, and a way with a thin one stands by.

use std::net::{IpAddr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::epaint::{CubicBezierShape, PathStroke};
use egui::text::{LayoutJob, TextWrapping};
use egui::{Color32, Galley, Id, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};
use jetkvm_desktop_client::network::{Network, Road};

use strum::{EnumIter, IntoEnumIterator as _};

use super::path::{Flow, Path, Place, Source, Standby};
use super::theme::{Face, Palette};
use super::view::SMALL;

/// What this computer is called.
pub const HERE: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This computer"
};

pub const HEIGHT: f32 = 70.0;

/// The width the layouts are for, which a wider window stretches.
const WIDTH: f32 = 268.0;

/// The width of the square that each icon is drawn in, and the units on its sides.
const ICON: f32 = 29.0;
const UNITS: f32 = 256.0;

/// How far the cable stays away from the line of the network while one takes the place of the other.
const GAP: f32 = 6.0;

/// How wide the lines are: of the way in use, and of the one that stands by.
const IN_USE: f32 = 2.0;
const STANDBY: f32 = 1.0;

/// When something moves within a change: how long it waits, and how long it takes, in milliseconds.
#[derive(Debug, Clone, Copy)]
struct Timing(u64, u64);

const AT_ONCE: Timing = Timing(0, 0);
const MOVE: Timing = Timing(0, 320);
const LEAVE: Timing = Timing(0, 100);
const ARRIVE: Timing = Timing(200, 120);

// When the JetKVM steps out of the way in use, and back into it.
// The line of the network follows once there is room for it, and makes room before.
const STEP_OUT: Timing = Timing(0, 180);
const FOLLOW: Timing = Timing(70, 210);
const MAKE_ROOM: Timing = Timing(0, 230);
const STEP_IN: Timing = Timing(120, 200);
/// The way that stands by appears while the JetKVM is on its way to it.
const TRAIL: Timing = Timing(80, 140);
/// The cable stays until the line of the network has taken its place.
const VANISH: Timing = Timing(230, 90);

/// Numbers on their way to others, which start from where they are when these change.
#[derive(Debug, Clone, Copy)]
struct Motion<const N: usize> {
    from: [f32; N],
    to: [f32; N],
    since: Option<Instant>,
    timing: Timing,
}

impl<const N: usize> Default for Motion<N> {
    fn default() -> Self {
        Self {
            from: [0.0; N],
            to: [0.0; N],
            since: None,
            timing: AT_ONCE,
        }
    }
}

impl<const N: usize> Motion<N> {
    fn aim(&mut self, to: [f32; N], now: Instant, timing: Timing) {
        if to.map(f32::to_bits) != self.to.map(f32::to_bits) {
            *self = Self {
                from: self.at(now),
                to,
                since: Some(now),
                timing,
            };
        }
    }

    fn at(&self, now: Instant) -> [f32; N] {
        let share = self.share(now);
        let eased = if share < 0.5 {
            4.0 * share.powi(3)
        } else {
            1.0 - (2.0 - 2.0 * share).powi(3) / 2.0
        };
        let mut between = self.to;
        for (between, from) in between.iter_mut().zip(self.from) {
            *between = egui::lerp(from..=*between, eased);
        }
        between
    }

    /// How much of its time has passed, from 0 to 1.
    fn share(&self, now: Instant) -> f32 {
        let Timing(wait, length) = self.timing;
        let Some(since) = self.since.filter(|_| length > 0) else {
            return 1.0;
        };
        let moving = now
            .saturating_duration_since(since)
            .saturating_sub(Duration::from_millis(wait));
        (moving.as_secs_f32() / Duration::from_millis(length).as_secs_f32()).min(1.0)
    }

    fn moves(&self, now: Instant) -> bool {
        self.share(now) < 1.0
    }
}

/// What a device does with the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Encodes,
    Decodes,
    Neither,
}

/// How a device or a line is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Health {
    Well,
    /// It is not connected, or gives no picture.
    Cut,
    Troubled,
}

/// The color of a device or a line, all of which come from here.
fn color_of(role: Role, health: Health, palette: &Palette) -> Color32 {
    match (health, role) {
        (Health::Cut, _) => palette.idle,
        (Health::Troubled, _) => palette.trouble,
        (Health::Well, Role::Encodes) => palette.encode,
        (Health::Well, Role::Decodes) => palette.client,
        (Health::Well, Role::Neither) => palette.ink,
    }
}

/// What does not keep up, or is too hot.
#[derive(Debug, Clone, Copy, Default)]
pub struct Troubles {
    pub encoder: bool,
    pub network: bool,
    pub decoder: bool,
    pub jetkvm: bool,
}

/// What the diagram shows.
pub struct Scene<'a> {
    pub path: Path,
    /// What the computer is called.
    pub computer: &'a str,
    pub troubles: Troubles,
    pub palette: &'a Palette,
}

/// How a line between two devices is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Works,
    /// Nothing comes over the cable.
    Silent,
    /// There is no connection yet.
    Open,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter)]
enum Device {
    Computer,
    Jetkvm,
    Viewer,
    Tv,
}

/// Something with a name in the diagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    Device(Device),
    Cable,
    Network,
}

/// Where the devices are that a state has.
struct Places {
    computer: Pos2,
    jetkvm: Option<Pos2>,
    viewer: Pos2,
    tv: Option<Pos2>,
}

impl Places {
    /// Returns the places in a diagram that is `stretch` times as wide as the layouts.
    ///
    /// The two computers stand at the edges, so that mostly what is between them changes.
    fn of(path: Path, stretch: f32) -> Self {
        let on_tv = path.is_on_tv();
        let (computer, jetkvm, viewer, tv) = match (path.jetkvm(), on_tv) {
            (Some(Place::OnTheWay), true) => {
                ((19.0, 30.0), Some((78.0, 30.0)), (209.0, 30.0), 257.0)
            }
            (Some(Place::OnTheWay), false) => {
                ((25.0, 30.0), Some((98.0, 30.0)), (245.0, 30.0), 0.0)
            }
            (Some(Place::Beside(_)), true) => {
                ((25.0, 20.0), Some((109.0, 48.0)), (185.0, 20.0), 255.0)
            }
            (Some(Place::Beside(_)), false) => {
                ((25.0, 20.0), Some((135.0, 48.0)), (245.0, 20.0), 0.0)
            }
            (None, true) => ((25.0, 30.0), None, (185.0, 30.0), 255.0),
            (None, false) => ((25.0, 30.0), None, (245.0, 30.0), 0.0),
        };
        let place = |(x, y): (f32, f32)| pos2(x * stretch, y);
        let (_, row) = viewer;
        Self {
            computer: place(computer),
            jetkvm: jetkvm.map(place),
            viewer: place(viewer),
            tv: on_tv.then(|| place((tv, row))),
        }
    }

    fn of_device(&self, device: Device) -> Option<Pos2> {
        match device {
            Device::Computer => Some(self.computer),
            Device::Jetkvm => self.jetkvm,
            Device::Viewer => Some(self.viewer),
            Device::Tv => self.tv,
        }
    }
}

impl Device {
    /// How far its icon reaches to each side at the height of its middle.
    fn reach(self) -> f32 {
        ICON * match self {
            Self::Computer => 0.41,
            Self::Jetkvm => 0.43,
            Self::Viewer => 0.33,
            Self::Tv => 0.4,
        }
    }

    /// Draws its icon around `middle`, whose outline is this many units wide.
    fn draw(self, painter: &Painter, middle: Pos2, width: f32, color: Color32) {
        let unit = ICON / UNITS;
        let at = |x: f32, y: f32| middle + unit * vec2(x - 128.0, y - 128.0);
        let stroke = Stroke::new(width * unit, color);
        let frame = |left: f32, top: f32, right: f32, bottom: f32| {
            const ROUND: f32 = 8.0;
            // The middle of a round corner
            let bend = ROUND * (1.0 - std::f32::consts::FRAC_1_SQRT_2);
            let corners = [
                (left, top, 1.0, 1.0, false),
                (right, top, -1.0, 1.0, true),
                (right, bottom, -1.0, -1.0, false),
                (left, bottom, 1.0, -1.0, true),
            ];
            let points = corners
                .into_iter()
                .flat_map(|(x, y, right, down, turns)| {
                    let beside = at(x + right * ROUND, y);
                    let below = at(x, y + down * ROUND);
                    let round = at(x + right * bend, y + down * bend);
                    if turns {
                        [beside, round, below]
                    } else {
                        [below, round, beside]
                    }
                })
                .collect();
            painter.add(Shape::closed_line(points, stroke));
        };
        let line = |points: &[(f32, f32)]| {
            let points = points.iter().map(|&(x, y)| at(x, y)).collect();
            painter.add(Shape::line(points, stroke));
        };
        match self {
            Self::Computer => {
                frame(29.0, 68.0, 227.0, 188.0);
                line(&[
                    (102.0, 188.0),
                    (94.0, 222.0),
                    (162.0, 222.0),
                    (154.0, 188.0),
                ]);
            }
            Self::Jetkvm => {
                frame(24.0, 72.0, 232.0, 184.0);
                painter.circle_filled(at(188.0, 128.0), 10.0 * unit, color);
            }
            Self::Viewer => {
                frame(50.0, 70.0, 206.0, 180.0);
                frame(14.0, 180.0, 242.0, 208.0);
            }
            Self::Tv => {
                frame(32.0, 72.0, 224.0, 208.0);
                line(&[(80.0, 24.0), (128.0, 72.0), (176.0, 24.0)]);
            }
        }
    }
}

/// Where the way that stands by meets the outline of a computer whose middle this is.
fn corner_of_computer(middle: Pos2) -> Pos2 {
    middle + ICON * vec2(0.41, 0.22)
}

fn corner_of_viewer(middle: Pos2) -> Pos2 {
    middle + ICON * vec2(-0.47, 0.26)
}

#[derive(Default)]
struct Figure {
    x: Motion<1>,
    y: Motion<1>,
    shown: Motion<1>,
    /// The width of its outline, in units.
    width: Motion<1>,
    color: Motion<3>,
}

/// A line of the way in use.
#[derive(Default)]
struct Link {
    /// How much there is of it as a whole line, as dashes, and of the cross on it and the point of a relay.
    look: Motion<4>,
    color: Motion<3>,
}

struct Word {
    named: Named,
    text: String,
    galley: Arc<Galley>,
    middle: Motion<1>,
    baseline: Motion<1>,
    shown: Motion<1>,
}

/// What the diagram remembers between frames.
#[derive(Default)]
pub struct Diagram {
    /// Whether the JetKVM was on the way in the last frame, or `None` before the first.
    was_through: Option<bool>,
    computer: Figure,
    jetkvm: Figure,
    viewer: Figure,
    tv: Figure,
    cable: Link,
    network: Link,
    onward: Link,
    /// How much there is of the way that stands by, as a line and as dots.
    aside: Motion<2>,
    /// Where the cable ends, and where the line of the network begins.
    cable_end: Motion<1>,
    network_start: Motion<1>,
    words: Vec<Word>,
}

impl Diagram {
    /// Draws the `scene` in `rect` as of `now`, and asks for another frame while anything moves.
    pub fn show(&mut self, ui: &Ui, rect: Rect, scene: &Scene<'_>, now: Instant) {
        let path = scene.path;
        let response = ui.interact(rect, Id::unique("path"), Sense::hover());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Image, true, path.tell(scene.computer))
        });
        self.head_for(ui, rect.width(), scene, now);
        self.draw(ui.painter(), rect.min, scene.palette, now);
        if self.moves(now) {
            ui.ctx().request_repaint();
        }
    }

    /// Gives everything the goal that it has in `scene`.
    fn head_for(&mut self, ui: &Ui, width: f32, scene: &Scene<'_>, now: Instant) {
        let Scene {
            path,
            troubles,
            palette,
            ..
        } = *scene;
        let places = Places::of(path, width / WIDTH);
        let is_through = path.jetkvm() == Some(Place::OnTheWay);
        // The first frame shows where everything is, and nothing moves there.
        let is_first = self.was_through.is_none();
        let timing = |timing| if is_first { AT_ONCE } else { timing };
        let steps = self.was_through != Some(is_through) && self.jetkvm.is_there(now);
        self.was_through = Some(is_through);

        // The devices
        for device in Device::iter() {
            let figure = self.figure_mut(device);
            let Some(place) = places.of_device(device) else {
                figure.shown.aim([0.0], now, timing(LEAVE));
                continue;
            };
            let was_there = figure.is_there(now);
            let travel = |timing| if was_there { timing } else { AT_ONCE };
            let rise = match (device == Device::Jetkvm && steps, is_through) {
                (true, true) => STEP_IN,
                (true, false) => STEP_OUT,
                (false, _) => MOVE,
            };
            let stands_by = device == Device::Jetkvm && !is_through;
            let color = color_of(role(device, path), health(device, path, troubles), palette);
            figure.x.aim([place.x], now, timing(travel(MOVE)));
            figure.y.aim([place.y], now, timing(travel(rise)));
            figure.shown.aim([1.0], now, timing(ARRIVE));
            let outline = if stands_by { 8.0 } else { 12.0 };
            figure.width.aim([outline], now, timing(travel(MOVE)));
            figure.color.aim(parts(color), now, timing(travel(MOVE)));
        }

        // What is between them
        let color = |health| parts(color_of(Role::Neither, health, palette));
        let link = |link: &mut Link, line, relayed, troubled, when| {
            let turn = if link.is_there(now) { MOVE } else { AT_ONCE };
            link.look.aim(look(line, relayed), now, timing(when));
            let health = match line {
                Line::Works if troubled => Health::Troubled,
                Line::Works => Health::Well,
                Line::Silent | Line::Open | Line::Lost => Health::Cut,
            };
            link.color.aim(color(health), now, timing(turn));
        };
        let relayed = path.network() == Some(Network::Tailscale(Some(Road::Relay)));
        let (cable, network) = lines(path);
        link(
            &mut self.network,
            network,
            relayed,
            troubles.network && path.is_shown(),
            MOVE,
        );
        if is_through {
            link(&mut self.cable, cable, false, false, LEAVE);
        } else {
            self.cable.look.aim([0.0; 4], now, timing(VANISH));
        }
        if path.is_on_tv() {
            link(&mut self.onward, Line::Works, false, false, ARRIVE);
        } else {
            self.onward.look.aim([0.0; 4], now, timing(LEAVE));
        }
        let (aside, appears) = match path.jetkvm() {
            Some(Place::Beside(Standby::Ready)) => ([1.0, 0.0], if steps { TRAIL } else { ARRIVE }),
            Some(Place::Beside(Standby::NotReady | Standby::Offline)) => {
                ([0.0, 1.0], if steps { TRAIL } else { ARRIVE })
            }
            Some(Place::OnTheWay) | None => ([0.0, 0.0], LEAVE),
        };
        self.aside.aim(aside, now, timing(appears));

        let slide = match (steps, is_through) {
            (true, true) => MAKE_ROOM,
            (true, false) => FOLLOW,
            (false, _) => MOVE,
        };
        let start = match places.jetkvm.filter(|_| is_through) {
            Some(jetkvm) => {
                let had_cable = self.cable.is_there(now) && !steps;
                let when = if had_cable { MOVE } else { AT_ONCE };
                let end = jetkvm.x - Device::Jetkvm.reach();
                self.cable_end.aim([end], now, timing(when));
                jetkvm.x + Device::Jetkvm.reach()
            }
            None => places.computer.x + Device::Computer.reach(),
        };
        self.network_start.aim([start], now, timing(slide));

        self.name(ui, width, scene, &places, now, is_first);
    }

    /// Writes the names that belong to `scene` and lets the others fade.
    fn name(
        &mut self,
        ui: &Ui,
        width: f32,
        scene: &Scene<'_>,
        places: &Places,
        now: Instant,
        is_first: bool,
    ) {
        let timing = |timing| if is_first { AT_ONCE } else { timing };
        let names = names(ui, width, scene, places);
        for word in &mut self.words {
            if !names.iter().any(|name| word.is(name)) {
                word.shown.aim([0.0], now, timing(LEAVE));
            }
        }
        self.words.retain(|word| {
            let [shown] = word.shown.at(now);
            shown > 0.0 || word.shown.to != [0.0]
        });
        for name in names {
            let known = self.words.iter().position(|word| word.is(&name));
            let word = match known.and_then(|index| self.words.get_mut(index)) {
                Some(word) => word,
                None => self.words.push_mut(Word {
                    named: name.named,
                    text: name.text,
                    galley: Arc::clone(&name.galley),
                    middle: Motion::default(),
                    baseline: Motion::default(),
                    shown: Motion::default(),
                }),
            };
            let [shown] = word.shown.at(now);
            let travel = if shown > 0.01 { MOVE } else { AT_ONCE };
            word.galley = name.galley;
            word.middle.aim([name.middle], now, timing(travel));
            word.baseline.aim([name.baseline], now, timing(travel));
            word.shown.aim([1.0], now, timing(ARRIVE));
        }
    }

    fn draw(&self, painter: &Painter, origin: Pos2, palette: &Palette, now: Instant) {
        let middle_of = |device| self.figure(device).middle(origin, now);
        let computer = middle_of(Device::Computer);
        let jetkvm = middle_of(Device::Jetkvm);
        let viewer = middle_of(Device::Viewer);
        let tv = middle_of(Device::Tv);

        // The way that stands by, from the computer and to this one
        let reach = vec2(Device::Jetkvm.reach(), 0.0);
        let [line, dots] = self.aside.at(now);
        for (from, to) in [
            (corner_of_computer(computer), jetkvm - reach),
            (jetkvm + reach, corner_of_viewer(viewer)),
        ] {
            let half = f32::midpoint(from.x, to.x);
            let curve = |stroke: Stroke| {
                let points = [from, pos2(half, from.y), pos2(half, to.y), to];
                CubicBezierShape::from_points_stroke(
                    points,
                    false,
                    Color32::TRANSPARENT,
                    PathStroke::from(stroke),
                )
            };
            let stroke = Stroke::new(STANDBY, palette.ink.gamma_multiply(line));
            painter.add(curve(stroke));
            let stroke = Stroke::new(STANDBY, palette.idle.gamma_multiply(dots));
            let points = curve(stroke).flatten(None);
            painter.extend(Shape::dashed_line(&points, stroke, 2.0, 4.0));
        }

        // The way in use
        let [start] = self.network_start.at(now);
        let network = origin.x + start..=viewer.x - Device::Viewer.reach();
        let [end] = self.cable_end.at(now);
        let whole_cable = computer.x + Device::Computer.reach()..=origin.x + end;
        let free = network.start() - GAP;
        let cable = *whole_cable.start()..=whole_cable.end().min(free).max(*whole_cable.start());
        let onward = viewer.x + Device::Viewer.reach()..=tv.x - Device::Tv.reach();
        for (link, along, y) in [
            (&self.cable, &cable, computer.y),
            (&self.network, &network, computer.y),
            (&self.onward, &onward, viewer.y),
        ] {
            link.draw(painter, along, y, palette, now);
        }

        for device in Device::iter() {
            let figure = self.figure(device);
            let ([shown], [width]) = (figure.shown.at(now), figure.width.at(now));
            if shown > 0.0 {
                let color = whole(figure.color.at(now)).gamma_multiply(shown);
                device.draw(painter, middle_of(device), width, color);
            }
        }

        for word in &self.words {
            let half = word.galley.size().x / 2.0;
            // The name of a line stays above its middle, but clear of the device at its end.
            let above = |along: &RangeInclusive<f32>| {
                let middle = f32::midpoint(*along.start(), *along.end());
                middle.min(along.end() - 4.0 - half)
            };
            let [own] = word.middle.at(now);
            let middle = match word.named {
                Named::Device(_) => origin.x + own,
                Named::Cable => above(&whole_cable),
                Named::Network => above(&network),
            };
            let ([baseline], [shown]) = (word.baseline.at(now), word.shown.at(now));
            let color = palette.quiet.gamma_multiply(shown);
            let corner = pos2(middle - half, origin.y + baseline - ascent(&word.galley));
            painter.galley(corner, Arc::clone(&word.galley), color);
        }
    }

    fn moves(&self, now: Instant) -> bool {
        Device::iter().any(|device| self.figure(device).moves(now))
            || [&self.cable, &self.network, &self.onward]
                .iter()
                .any(|link| link.look.moves(now) || link.color.moves(now))
            || self.aside.moves(now)
            || self.cable_end.moves(now)
            || self.network_start.moves(now)
            || self.words.iter().any(|word| {
                word.middle.moves(now) || word.baseline.moves(now) || word.shown.moves(now)
            })
    }

    fn figure(&self, device: Device) -> &Figure {
        match device {
            Device::Computer => &self.computer,
            Device::Jetkvm => &self.jetkvm,
            Device::Viewer => &self.viewer,
            Device::Tv => &self.tv,
        }
    }

    fn figure_mut(&mut self, device: Device) -> &mut Figure {
        match device {
            Device::Computer => &mut self.computer,
            Device::Jetkvm => &mut self.jetkvm,
            Device::Viewer => &mut self.viewer,
            Device::Tv => &mut self.tv,
        }
    }
}

impl Figure {
    fn is_there(&self, now: Instant) -> bool {
        let [shown] = self.shown.at(now);
        shown > 0.01
    }

    fn middle(&self, origin: Pos2, now: Instant) -> Pos2 {
        let ([x], [y]) = (self.x.at(now), self.y.at(now));
        origin + vec2(x, y)
    }

    fn moves(&self, now: Instant) -> bool {
        [&self.x, &self.y, &self.shown, &self.width]
            .iter()
            .any(|motion| motion.moves(now))
            || self.color.moves(now)
    }
}

impl Link {
    fn is_there(&self, now: Instant) -> bool {
        let [solid, dashes, ..] = self.look.at(now);
        solid + dashes > 0.01
    }

    fn draw(
        &self,
        painter: &Painter,
        along: &RangeInclusive<f32>,
        y: f32,
        palette: &Palette,
        now: Instant,
    ) {
        let [solid, dashes, cross, relay] = self.look.at(now);
        let color = whole(self.color.at(now));
        let (start, end) = (*along.start(), *along.end());
        if solid + dashes == 0.0 {
            return;
        }
        // It ends within the outlines that it touches.
        let points = [pos2(start - 1.0, y), pos2(end + 1.0, y)];
        // One that is nearly gone would be a dot.
        let left = ((end - start) / 10.0).clamp(0.0, 1.0);
        let stroke = |width, share: f32| Stroke::new(width, color.gamma_multiply(share));
        painter.line_segment(points, stroke(IN_USE, solid * left));
        let points = [pos2(start, y), pos2(end, y)];
        painter.extend(Shape::dashed_line(&points, stroke(1.5, dashes), 3.0, 4.0));

        let middle = pos2(f32::midpoint(start, end), y);
        painter.circle_filled(middle, 8.0 * cross, palette.surface);
        painter.circle_filled(middle, 3.5 * relay, palette.surface);
        // Its stroke goes around the circle.
        painter.circle_stroke(middle, 2.25, stroke(1.5, relay * solid));
        for arm in [vec2(3.0, 3.0), vec2(3.0, -3.0)] {
            painter.line_segment([middle - arm, middle + arm], stroke(1.5, cross));
        }
    }
}

impl Word {
    fn is(&self, name: &Name) -> bool {
        self.named == name.named && self.text == name.text
    }
}

/// A name and where it goes.
struct Name {
    named: Named,
    text: String,
    /// The text, cut to the room that it has.
    galley: Arc<Galley>,
    middle: f32,
    baseline: f32,
}

/// Returns every name that belongs to `scene`, in a diagram of this `width`.
fn names(ui: &Ui, width: f32, scene: &Scene<'_>, places: &Places) -> Vec<Name> {
    // From the upper edge of a line of text to its baseline
    const ASCENT: f32 = 11.0;

    let path = scene.path;
    let place = path.jetkvm();
    let is_through = place == Some(Place::OnTheWay);
    let mut names = Vec::new();
    // Four devices in a row need the width of the bar, which is a little wider than the text above it.
    let over = if is_through && places.tv.is_some() {
        6.0
    } else {
        0.0
    };
    let mut below = |device, middle: Pos2, text: &str, room: f32| {
        let galley = cut(ui, text, room);
        let half = galley.size().x / 2.0;
        // All names of a row stand on one line, and that of a JetKVM below it is close to it.
        let down =
            ICON * if device == Device::Jetkvm && !is_through {
                0.25
            } else {
                0.4
            } + 4.0;
        let end = match places.tv.filter(|_| device == Device::Viewer) {
            Some(tv) => tv.x - 16.0,
            None => width + over,
        };
        let start = if device == Device::Viewer && places.jetkvm.is_some() && !is_through {
            // The way that stands by comes in from the left, just above the name.
            corner_of_viewer(middle).x - 6.0
        } else {
            -over
        };
        names.push(Name {
            named: Named::Device(device),
            text: text.to_owned(),
            galley,
            middle: middle.x.max(start + half).min(end - half),
            baseline: middle.y + down + ASCENT,
        });
    };

    // A long name ends before the next one in its row, or before the way that stands by.
    let room = match (places.jetkvm, is_through) {
        (Some(jetkvm), true) => jetkvm.x - 27.0 + over,
        (Some(jetkvm), false) => {
            let start = places.computer.x + Device::Computer.reach();
            f32::midpoint(start, jetkvm.x - Device::Jetkvm.reach()) - 8.0
        }
        (None, _) => places.viewer.x - 40.0,
    };
    below(
        Device::Computer,
        places.computer,
        host(scene.computer),
        room,
    );
    below(Device::Viewer, places.viewer, HERE, 80.0);
    if let Some(jetkvm) = places.jetkvm {
        let text = match place {
            Some(Place::Beside(Standby::Ready)) => "JetKVM standby",
            Some(Place::Beside(Standby::NotReady)) => "JetKVM not ready",
            Some(Place::Beside(Standby::Offline)) => "JetKVM offline",
            Some(Place::OnTheWay) | None => "JetKVM",
        };
        below(Device::Jetkvm, jetkvm, text, 120.0);
    }
    if let Some(tv) = places.tv {
        below(Device::Tv, tv, "TV", 30.0);
    }

    let cable = match path {
        Path::ThroughJetkvm { source, .. } => source.cable(),
        _ => None,
    };
    let network = path.network().map(|network| match network {
        Network::Local => "Local network",
        Network::Tailscale(None) => "Tailscale",
        Network::Tailscale(Some(Road::Local)) => "Tailscale · local",
        Network::Tailscale(Some(Road::Internet)) => "Tailscale · internet",
        Network::Tailscale(Some(Road::Relay)) => "Tailscale · relay",
        Network::Other => "Network",
    });
    for (named, text) in [(Named::Cable, cable), (Named::Network, network)] {
        if let Some(text) = text {
            names.push(Name {
                named,
                text: text.to_owned(),
                galley: cut(ui, text, width),
                middle: 0.0,
                baseline: places.computer.y - 20.0 + ASCENT,
            });
        }
    }
    names
}

/// Lays `text` out in one line, which ends in an ellipsis where it is longer than `room`.
fn cut(ui: &Ui, text: &str, room: f32) -> Arc<Galley> {
    let format = Face::Regular.format(SMALL, Color32::PLACEHOLDER);
    let mut job = LayoutJob::single_section(text.to_owned(), format);
    job.wrap = TextWrapping::truncate_at_width(room);
    ui.painter().layout_job(job)
}

/// How far the baseline of a line of text is below its upper edge.
fn ascent(galley: &Galley) -> f32 {
    let first = galley
        .rows
        .first()
        .and_then(|row| Some(row.pos.y + row.glyphs.first()?.pos.y));
    first.unwrap_or_default()
}

/// The first part of a name in the DNS, which is enough where the whole one has no room.
fn host(name: &str) -> &str {
    let is_address = name.parse::<IpAddr>().is_ok() || name.parse::<SocketAddr>().is_ok();
    match name.split_once('.') {
        Some((host, _)) if !is_address && !host.is_empty() && !name.contains(' ') => host,
        _ => name,
    }
}

/// Returns the lines of the cable, if there is one, and of the network.
fn lines(path: Path) -> (Line, Line) {
    match path {
        Path::Connecting { .. } => (Line::Open, Line::Open),
        Path::Disconnected { .. } => (Line::Open, Line::Lost),
        Path::ThroughJetkvm {
            source: Source::NoSignal,
            ..
        } => (Line::Silent, Line::Works),
        Path::Direct { .. } | Path::ThroughJetkvm { .. } => (Line::Works, Line::Works),
    }
}

/// How much of a line there is as a whole one, as dashes, and of the cross and the point on it.
fn look(line: Line, relayed: bool) -> [f32; 4] {
    let share = |is_there| if is_there { 1.0 } else { 0.0 };
    [
        share(matches!(line, Line::Works | Line::Silent)),
        share(matches!(line, Line::Open | Line::Lost)),
        share(matches!(line, Line::Silent | Line::Lost)),
        share(relayed && line == Line::Works),
    ]
}

fn role(device: Device, path: Path) -> Role {
    let is_shown = path.is_shown();
    match device {
        Device::Computer if is_shown && path.computer_encodes() => Role::Encodes,
        Device::Jetkvm if is_shown && path.jetkvm_encodes() => Role::Encodes,
        Device::Viewer if is_shown => Role::Decodes,
        Device::Computer | Device::Jetkvm | Device::Viewer | Device::Tv => Role::Neither,
    }
}

fn health(device: Device, path: Path, troubles: Troubles) -> Health {
    let is_connected = path.picture().is_some();
    let (is_cut, is_troubled) = match device {
        Device::Computer => (
            matches!(path.picture(), None | Some(Flow::Missing)),
            path.is_shown() && troubles.encoder,
        ),
        Device::Jetkvm => (
            !is_connected
                || matches!(
                    path.jetkvm(),
                    Some(Place::Beside(Standby::NotReady | Standby::Offline))
                ),
            troubles.jetkvm,
        ),
        Device::Viewer => (false, path.is_shown() && troubles.decoder),
        Device::Tv => (false, false),
    };
    if is_cut {
        Health::Cut
    } else if is_troubled {
        Health::Troubled
    } else {
        Health::Well
    }
}

/// The parts of an opaque color, which can move, and the color of such parts.
fn parts(color: Color32) -> [f32; 3] {
    let [red, green, blue, _] = color.to_array();
    [red, green, blue].map(f32::from)
}

fn whole(parts: [f32; 3]) -> Color32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "each is between two parts of a color, which fit"
    )]
    let [red, green, blue] = parts.map(|part| part.round() as u8);
    Color32::from_rgb(red, green, blue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A change starts from what is on the screen, also in the middle of another one, and comes to rest.
    #[gtest]
    fn a_change_never_jumps() {
        let start = Instant::now();
        let after = |milliseconds| start + Duration::from_millis(milliseconds);
        let mut motion = Motion::default();
        motion.aim([10.0], start, AT_ONCE);
        expect_that!(motion.at(start), eq([10.0]));
        expect_that!(motion.moves(start), eq(false));

        motion.aim([20.0], start, Timing(100, 200));
        expect_that!(motion.at(after(100)), eq([10.0]));
        expect_that!(motion.at(after(200)), eq([15.0]));
        motion.aim([0.0], after(200), MOVE);
        expect_that!(motion.at(after(200)), eq([15.0]));
        expect_that!(motion.moves(after(519)), eq(true));
        expect_that!(motion.at(after(520)), eq([0.0]));
        expect_that!(motion.moves(after(520)), eq(false));
    }

    /// Whatever is cut off is gray, and only what works on a picture has the color of its part of the
    /// latency, unless that is in trouble.
    #[gtest]
    fn a_device_has_the_color_of_what_it_does() {
        use Device::{Computer, Jetkvm, Viewer};
        use Health::{Cut, Troubled, Well};
        use Role::{Decodes, Encodes, Neither};
        let shown = Flow::Shown { on_tv: false };
        let through = |source| Path::ThroughJetkvm {
            network: None,
            source,
        };
        let direct = |picture, standby| Path::Direct {
            network: None,
            picture,
            jetkvm: Some(standby),
        };
        let slow = Troubles {
            encoder: true,
            decoder: true,
            ..Troubles::default()
        };
        let hot = Troubles {
            jetkvm: true,
            ..Troubles::default()
        };
        let calm = Troubles::default();
        let ended = Path::Disconnected {
            through_jetkvm: true,
        };
        for (path, troubles, computer, jetkvm, viewer) in [
            (
                direct(shown, Standby::Ready),
                calm,
                (Encodes, Well),
                (Neither, Well),
                (Decodes, Well),
            ),
            (
                direct(shown, Standby::Offline),
                slow,
                (Encodes, Troubled),
                (Neither, Cut),
                (Decodes, Troubled),
            ),
            (
                direct(Flow::Missing, Standby::Ready),
                slow,
                (Neither, Cut),
                (Neither, Well),
                (Neither, Well),
            ),
            (
                through(Source::Hdmi(shown)),
                hot,
                (Neither, Well),
                (Encodes, Troubled),
                (Decodes, Well),
            ),
            (
                through(Source::Usb(shown)),
                calm,
                (Encodes, Well),
                (Neither, Well),
                (Decodes, Well),
            ),
            (
                through(Source::NoSignal),
                calm,
                (Neither, Cut),
                (Neither, Well),
                (Neither, Well),
            ),
            (ended, hot, (Neither, Cut), (Neither, Cut), (Neither, Well)),
        ] {
            for (device, expected) in [(Computer, computer), (Jetkvm, jetkvm), (Viewer, viewer)] {
                let found = (role(device, path), health(device, path, troubles));
                expect_that!(found, eq(expected), "{device:?} in {path:?}");
            }
        }
    }

    #[gtest]
    fn only_a_name_of_the_dns_is_cut_at_its_dot() {
        for (name, short) in [
            ("office.example.internal", "office"),
            ("office", "office"),
            ("192.0.2.21", "192.0.2.21"),
            ("192.0.2.21:8080", "192.0.2.21:8080"),
            ("2001:db8::1", "2001:db8::1"),
            ("PC v2.0 upstairs", "PC v2.0 upstairs"),
        ] {
            expect_that!(host(name), eq(short));
        }
    }
}
