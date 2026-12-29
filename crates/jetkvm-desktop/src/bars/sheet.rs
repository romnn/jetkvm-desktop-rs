//! What a theme is laid out with: pieces of text, lines and icons, in rows and columns.
//!
//! Each piece keeps its [`Ink`] so a change of brightness needs no new layout.

use std::sync::Arc;

use egui::text::{LayoutJob, TextWrapping};
use egui::{Color32, CornerRadius, Galley, Painter, Pos2, Rect, Vec2, pos2, vec2};

use super::table::Type;
use crate::measure::Part;
use crate::side::theme::Face;

/// What a mark is, which says its color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    Strong,
    Quiet,
    /// The text of what is bad.
    Bad,
    /// A part of the latency, which turns red.
    Part(Part),
    Idle,
    Card,
    CardIdle,
    /// What is behind the mark of a part that has no room.
    Black,
    Key,
    /// The three greens of the terminal.
    Label,
    Value,
    Latency,
}

/// What comes and goes, and appears softly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Numbers,
    /// What is slow.
    Slow,
    /// What stopped.
    Stopped,
    Microphone,
}

impl Slot {
    pub const COUNT: usize = 4;

    pub fn index(self) -> usize {
        match self {
            Self::Numbers => 0,
            Self::Slow => 1,
            Self::Stopped => 2,
            Self::Microphone => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Form {
    Text(Arc<Galley>),
    /// A filled rectangle of this size.
    Fill(Vec2, CornerRadius),
    /// The outline inside of one.
    Outline(Vec2, CornerRadius),
    /// An open line, or a closed one, of this width.
    Line {
        points: Vec<Pos2>,
        width: f32,
        is_closed: bool,
    },
}

/// Something in one color.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub at: Vec2,
    pub form: Form,
    pub ink: Ink,
    pub slot: Option<Slot>,
}

/// Marks that belong together, and the room that they take.
#[derive(Debug, Clone, Default)]
pub struct Piece {
    pub marks: Vec<Mark>,
    pub size: Vec2,
}

/// Where a piece stands in more room than it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Start,
    Middle,
    End,
}

impl Align {
    fn of(self, spare: f32) -> f32 {
        match self {
            Self::Start => 0.0,
            Self::Middle => 0.5 * spare,
            Self::End => spare,
        }
    }
}

impl Piece {
    fn one(size: Vec2, form: Form, ink: Ink) -> Self {
        let mark = Mark {
            at: Vec2::ZERO,
            form,
            ink,
            slot: None,
        };
        Self {
            marks: vec![mark],
            size,
        }
    }

    pub fn fill(size: Vec2, corners: impl Into<CornerRadius>, ink: Ink) -> Self {
        Self::one(size, Form::Fill(size, corners.into()), ink)
    }

    pub fn outline(size: Vec2, corners: impl Into<CornerRadius>, ink: Ink) -> Self {
        Self::one(size, Form::Outline(size, corners.into()), ink)
    }

    pub fn line(size: Vec2, points: Vec<Pos2>, width: f32, ink: Ink) -> Self {
        let form = Form::Line {
            points,
            width,
            is_closed: false,
        };
        Self::one(size, form, ink)
    }

    pub fn space(size: Vec2) -> Self {
        Self {
            marks: Vec::new(),
            size,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.marks.is_empty() && self.size == Vec2::ZERO
    }

    pub fn moved(mut self, by: Vec2) -> Self {
        for mark in &mut self.marks {
            mark.at += by;
        }
        self
    }

    /// Gives it at least this `width`, unless it is empty.
    pub fn at_least(self, width: f32, align: Align) -> Self {
        if self.is_empty() || self.size.x >= width {
            return self;
        }
        let height = self.size.y;
        let by = align.of(width - self.size.x);
        Self {
            size: vec2(width, height),
            ..self.moved(vec2(by, 0.0))
        }
    }

    /// Adds room around it.
    pub fn padded(self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        let size = self.size + vec2(left + right, top + bottom);
        Self {
            size,
            ..self.moved(vec2(left, top))
        }
    }

    /// Draws `other` over it, without more room.
    pub fn with(mut self, other: Self) -> Self {
        self.marks.extend(other.marks);
        self
    }

    pub fn in_slot(self, slot: Slot) -> Self {
        self.in_slot_if(Some(slot))
    }

    pub fn in_slot_if(mut self, slot: Option<Slot>) -> Self {
        for mark in &mut self.marks {
            mark.slot = slot.or(mark.slot);
        }
        self
    }

    /// Puts `other` after it with this `gap`, both from the same upper edge.
    pub fn beside(self, gap: f32, other: Self) -> Self {
        let left = self.size.x + gap;
        let size = vec2(left + other.size.x, self.size.y.max(other.size.y));
        Self {
            size,
            ..self.with(other.moved(vec2(left, 0.0)))
        }
    }

    /// Puts pieces beside each other with this `gap`, which an empty one has not.
    pub fn row(gap: f32, pieces: impl IntoIterator<Item = Self>) -> Self {
        let pieces: Vec<_> = pieces
            .into_iter()
            .filter(|piece| !piece.is_empty())
            .collect();
        let height = pieces.iter().map(|piece| piece.size.y).fold(0.0, f32::max);
        let mut row = Self::default();
        for (index, piece) in pieces.into_iter().enumerate() {
            let left = if index == 0 { 0.0 } else { row.size.x + gap };
            row.size = vec2(left + piece.size.x, height);
            let top = Align::Middle.of(height - piece.size.y);
            row.marks.extend(piece.moved(vec2(left, top)).marks);
        }
        row
    }

    /// Puts pieces below each other with this `gap`, which an empty one has not.
    pub fn column(gap: f32, pieces: impl IntoIterator<Item = Self>) -> Self {
        let mut column = Self::default();
        for piece in pieces.into_iter().filter(|piece| !piece.is_empty()) {
            let top = if column.is_empty() {
                0.0
            } else {
                column.size.y + gap
            };
            column.size = vec2(column.size.x.max(piece.size.x), top + piece.size.y);
            column.marks.extend(piece.moved(vec2(0.0, top)).marks);
        }
        column
    }

    /// Puts it into `area`.
    pub fn placed(self, area: Rect, across: Align, down: Align) -> Vec<Mark> {
        let spare = area.size() - self.size;
        let by = area.min.to_vec2() + vec2(across.of(spare.x), down.of(spare.y));
        self.moved(by).marks
    }
}

/// Lays out text.
#[derive(Clone, Copy)]
pub struct Pen<'a> {
    pub painter: &'a Painter,
    pub face: Face,
    pub size: Type,
}

impl<'a> Pen<'a> {
    pub fn new(painter: &'a Painter, face: Face, size: Type) -> Self {
        Self {
            painter,
            face,
            size,
        }
    }

    pub fn sized(self, size: Type) -> Self {
        Self { size, ..self }
    }

    pub fn faced(self, face: Face) -> Self {
        Self { face, ..self }
    }

    pub fn write(self, text: &str, ink: Ink) -> Piece {
        self.write_within(text, ink, f32::INFINITY)
    }

    /// Writes one line, which ends in an ellipsis where it is longer than `room`.
    pub fn write_within(self, text: &str, ink: Ink, room: f32) -> Piece {
        if text.is_empty() {
            return Piece::default();
        }
        let mut format = self.face.format(self.size.size, Color32::PLACEHOLDER);
        format.line_height = Some(self.size.line);
        let mut job = LayoutJob::single_section(text.to_owned(), format);
        if room.is_finite() {
            job.wrap = TextWrapping::truncate_at_width(room);
        }
        let galley = self.painter.layout_job(job);
        let size = vec2(galley.size().x, self.size.line);
        Piece::one(size, Form::Text(galley), ink)
    }

    /// Writes `parts` of one line, each in its ink.
    pub fn line<'t>(self, parts: impl IntoIterator<Item = (&'t str, Ink)>) -> Piece {
        Piece::row(
            0.0,
            parts.into_iter().map(|(text, ink)| self.write(text, ink)),
        )
    }

    /// How far the baseline is below the upper edge of a line.
    pub fn baseline(self) -> f32 {
        let written = self.write("0", Ink::Strong);
        let ascent = written.marks.first().and_then(|mark| match &mark.form {
            Form::Text(galley) => {
                let row = galley.rows.first()?;
                Some(row.pos.y + row.glyphs.first()?.pos.y)
            }
            Form::Fill(..) | Form::Outline(..) | Form::Line { .. } => None,
        });
        ascent.unwrap_or(self.size.line)
    }
}

/// An icon of `ICON_UNITS` units a side, drawn as the outlines that `lines` are.
pub fn icon(side: f32, units: f32, lines: Vec<(Vec<Pos2>, bool)>, ink: Ink) -> Piece {
    let unit = side / units;
    let marks = lines.into_iter().map(|(points, is_closed)| Mark {
        at: Vec2::ZERO,
        form: Form::Line {
            points: points.into_iter().map(|point| point * unit).collect(),
            // The width of the outlines that the icons have in 20 points
            width: 18.0 * unit,
            is_closed,
        },
        ink,
        slot: None,
    });
    Piece {
        marks: marks.collect(),
        size: Vec2::splat(side),
    }
}

/// Returns the points of a bow around `middle`, between two angles in half turns, clockwise from the right.
fn arc(middle: Pos2, radius: f32, from: f32, to: f32) -> impl Iterator<Item = Pos2> {
    const STEPS: u8 = 12;
    (0..=STEPS).map(move |step| {
        let turn = egui::lerp(from..=to, f32::from(step) / f32::from(STEPS));
        middle + radius * Vec2::angled(turn * std::f32::consts::PI)
    })
}

/// Returns the outline of a rectangle whose corners have a radius of 8.
pub fn frame(left: f32, top: f32, right: f32, bottom: f32) -> Vec<Pos2> {
    const ROUND: f32 = 8.0;
    let middles = Rect::from_min_max(pos2(left, top), pos2(right, bottom)).shrink(ROUND);
    [
        (middles.left_top(), 1.0),
        (middles.right_top(), 1.5),
        (middles.right_bottom(), 2.0),
        (middles.left_bottom(), 2.5),
    ]
    .into_iter()
    .flat_map(|(middle, from)| arc(middle, ROUND, from, from + 0.5))
    .collect()
}

/// The microphone, in a square of 256 units.
pub fn microphone(side: f32) -> Piece {
    // The capsule, the bow around it and the stand
    let capsule = arc(pos2(128.0, 60.0), 36.0, 1.0, 2.0)
        .chain(arc(pos2(128.0, 120.0), 36.0, 0.0, 1.0))
        .collect();
    let bow = arc(pos2(128.0, 124.0), 76.0, 1.0, 0.0).collect();
    let stand = vec![pos2(128.0, 200.0), pos2(128.0, 236.0)];
    let lines = vec![(capsule, true), (bow, false), (stand, false)];
    icon(side, 256.0, lines, Ink::Strong).in_slot(Slot::Microphone)
}
