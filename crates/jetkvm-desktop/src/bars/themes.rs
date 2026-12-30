//! How each theme looks: in a bar that lies, thin or thick, and in one that stands, thin or thick.
//!
//! While all is well, only digits change.
//! Warnings come after the numbers in a horizontal bar and above them in a vertical one.
//! What says that the picture stopped stands where the numbers were.

use std::sync::LazyLock;

use egui::{CornerRadius, Painter, Rect, Vec2, pos2, vec2};
use strum::VariantArray as _;

use super::Theme;
use super::facts::{Facts, Jetkvm, Numbers, Stopped};
use super::sheet::{Align, Ink, Mark, Pen, Piece, Slot, frame, icon, microphone};
use super::table::{self, Type, path, quiet, sentence, terminal, widget};
use crate::measure::Part;
use crate::side::theme::Face;
use crate::verdict::{self, Verdict};

/// The form of a bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Above or below the picture.
    Low,
    Tall,
    /// Beside the picture.
    Slim,
    Wide,
}

impl Shape {
    pub fn lies(self) -> bool {
        matches!(self, Self::Low | Self::Tall)
    }
}

/// What a theme is laid out for.
#[derive(Clone, Copy)]
pub struct Scene<'a> {
    pub painter: &'a Painter,
    pub facts: &'a Facts,
    /// How long the lines of the parts are, in milliseconds.
    pub lengths: [f32; 3],
    pub shape: Shape,
    pub area: Rect,
    pub right_of_camera: Option<Rect>,
}

/// Shows the way out of full screen in the bar on the other side of the picture.
pub fn hint(painter: &Painter, area: Rect, shape: Shape, theme: Theme) -> Vec<Mark> {
    let pen = Pen::new(painter, Face::Tabular, table::SLIM);
    if shape.lies() {
        let area = area.shrink2(vec2(table::SIDE, 0.0));
        let across = if matches!(theme, Theme::Widget | Theme::Path) {
            Align::End
        } else {
            Align::Start
        };
        return hint_in_a_row(pen).placed(area, across, Align::Middle);
    }
    let (words_pen, side) = if shape == Shape::Slim {
        (pen, table::SIDE_SLIM)
    } else {
        (pen.sized(table::TEXT), table::SIDE)
    };
    let mut room = area.shrink2(vec2(side, table::BOTTOM));
    room.min.y = area.min.y;
    let words = words_pen.write(HINT, Ink::Quiet);
    let words = if words.size.x <= room.width() {
        words
    } else {
        let lines = ["leaves full", "screen"];
        Piece::column(0.0, lines.map(|line| words_pen.write(line, Ink::Quiet)))
    };
    Piece::column(10.0, [hint_keys(pen), words]).placed(room, Align::Start, Align::End)
}

/// Shows it in the place of the theme, which needs both areas beside the camera.
pub fn hint_at_camera(painter: &Painter, areas: [Rect; 2], theme: Theme) -> Vec<Mark> {
    let row = hint_in_a_row(Pen::new(painter, Face::Tabular, table::SLIM));
    let pieces = if matches!(theme, Theme::Widget | Theme::Path) {
        [Piece::default(), row]
    } else {
        [row, Piece::default()]
    };
    at_the_camera(areas, pieces)
}

const HINT: &str = "leaves full screen";

fn hint_in_a_row(pen: Pen<'_>) -> Piece {
    let words = pen.sized(table::TEXT).write(HINT, Ink::Quiet);
    Piece::row(8.0, [hint_keys(pen), words])
}

fn hint_keys(pen: Pen<'_>) -> Piece {
    let keys = ["Ctrl", "Esc"].map(|key| {
        let text = pen.write(key, Ink::Strong).padded(6.0, 0.0, 6.0, 0.0);
        Piece::outline(text.size + Vec2::splat(2.0), 4, Ink::Key)
            .moved(Vec2::splat(-1.0))
            .with(text)
    });
    Piece::row(4.0, keys)
}

fn whole(value: f64) -> String {
    format!("{value:.0}")
}

fn at_the_camera(areas: [Rect; 2], pieces: [Piece; 2]) -> Vec<Mark> {
    pieces
        .into_iter()
        .zip(areas)
        .zip([Align::Start, Align::End])
        .flat_map(|((piece, area), across)| {
            piece.placed(area.shrink2(vec2(table::SIDE, 0.0)), across, Align::Middle)
        })
        .collect()
}

impl Scene<'_> {
    fn horizontal(&self, gap: f32, across: Align, [left, right]: [Piece; 2]) -> Vec<Mark> {
        if let Some(right_area) = self.right_of_camera {
            at_the_camera([self.area, right_area], [left, right])
        } else {
            self.lies(Piece::row(gap, [left, right]), across)
        }
    }

    fn pen(&self, size: Type) -> Pen<'_> {
        Pen::new(self.painter, Face::Tabular, size)
    }

    /// The size of most of the text.
    fn text(&self) -> Pen<'_> {
        self.pen(if self.shape == Shape::Slim {
            table::SLIM
        } else {
            table::TEXT
        })
    }

    /// What is bad, which has less room in a thin bar that stands.
    fn trouble(&self) -> Pen<'_> {
        self.pen(if self.shape == Shape::Slim {
            table::SLIM_TROUBLE
        } else {
            table::TEXT
        })
    }

    fn numbers(&self) -> Option<Numbers> {
        self.facts.numbers.ok()
    }

    /// The name of the computer, which leaves the others their room.
    fn name(&self, pen: Pen<'_>, ink: Ink, room: f32) -> Piece {
        pen.write_within(&self.facts.name, ink, room)
    }

    /// The room between both sides of the bar.
    fn room(&self) -> f32 {
        if self.shape.lies() {
            table::NAME
        } else {
            self.area.width() - 2.0 * self.side()
        }
    }

    fn side(&self) -> f32 {
        if self.shape == Shape::Slim {
            table::SIDE_SLIM
        } else {
            table::SIDE
        }
    }

    /// The latency with its unit, whose digits have the room `digits`, as a share of the size of the text.
    fn latency(&self, pen: Pen<'_>, ink: Ink, digits: f32, align: Align) -> Piece {
        let Some(numbers) = self.numbers() else {
            return Piece::default();
        };
        let is_over = numbers.latency.encode.is_none();
        let digits = if is_over { 0.0 } else { digits * pen.size.size };
        let over = if is_over { "over" } else { "" };
        let number = pen.write(&whole(numbers.latency.sum()), ink);
        let row = [
            pen.write(over, Ink::Quiet),
            number.at_least(digits, align),
            pen.write("ms", Ink::Quiet),
        ];
        Piece::row(table::UNIT, row).in_slot(Slot::Numbers)
    }

    fn frames(&self, pen: Pen<'_>, digits: f32, align: Align) -> Piece {
        let Some(numbers) = self.numbers() else {
            return Piece::default();
        };
        let number = pen.write(&whole(numbers.frames), Ink::Strong);
        let row = [
            number.at_least(digits * pen.size.size, align),
            pen.write("fps", Ink::Quiet),
        ];
        Piece::row(table::UNIT, row).in_slot(Slot::Numbers)
    }

    fn microphone(&self) -> Piece {
        if self.facts.microphone {
            microphone(table::MICROPHONE)
        } else {
            Piece::default()
        }
    }

    fn jetkvm(&self, pen: Pen<'_>) -> Piece {
        match self.facts.jetkvm {
            Jetkvm::Aside => Piece::default(),
            Jetkvm::Passes | Jetkvm::Encodes => pen.write("JetKVM", Ink::Quiet),
        }
    }

    /// The part that is slow with its ink, which is `usual` unless that is bad.
    fn slow_part(&self, usual: Ink) -> Option<(Part, Ink)> {
        self.numbers()?;
        match self.facts.verdict {
            Verdict::Good => None,
            Verdict::Slow(part) => Some((part, usual)),
            Verdict::Bad(part) => Some((part, Ink::Bad)),
        }
    }

    fn slow(&self, pen: Pen<'_>, usual: Ink) -> Piece {
        self.slow_part(usual)
            .map(|(part, ink)| pen.write(verdict::words(part), ink).in_slot(Slot::Slow))
            .unwrap_or_default()
    }

    /// Why there is no new picture, in one line, or in two in a narrow bar.
    fn stopped(&self, pen: Pen<'_>) -> Piece {
        let lines: Vec<_> = match self.facts.numbers {
            Ok(_) => return Piece::default(),
            Err(Stopped::Reconnecting) => vec!["Reconnecting".to_owned()],
            Err(Stopped::Silent(seconds)) if self.shape == Shape::Slim => {
                vec!["No new picture".to_owned(), format!("for {seconds} s")]
            }
            Err(Stopped::Silent(seconds)) => vec![format!("No new picture for {seconds} s")],
        };
        let lines = lines.iter().map(|line| pen.write(line, Ink::Bad));
        Piece::column(0.0, lines).in_slot(Slot::Stopped)
    }

    /// Puts `piece` where a bar that lies has it: at its left or right end, in the middle of its height.
    fn lies(&self, piece: Piece, across: Align) -> Vec<Mark> {
        let area = self.area.shrink2(vec2(table::SIDE, 0.0));
        piece.placed(area, across, Align::Middle)
    }

    /// Puts `piece` at the lower left end of the bar.
    fn stands(&self, piece: Piece) -> Vec<Mark> {
        self.above(piece, table::BOTTOM)
    }

    fn above(&self, piece: Piece, bottom: f32) -> Vec<Mark> {
        let mut area = self.area.shrink2(vec2(self.side(), 0.0));
        area.max.y -= bottom;
        piece.placed(area, Align::Start, Align::End)
    }

    /// The name and the latency, small in the corner, and a word when it is slow.
    pub fn quiet(&self) -> Vec<Mark> {
        let pen = self.text();
        let name = self.name(pen, Ink::Quiet, self.room());
        let slow = self.slow(self.trouble(), Ink::Quiet);
        let stopped = self.stopped(self.trouble());
        let numbers = |align, digits| self.latency(pen, Ink::Quiet, digits, align);
        if self.shape.lies() {
            let latency = numbers(Align::End, table::THREE_DIGITS);
            if let Some(right_area) = self.right_of_camera {
                let left = Piece::row(quiet::GAP, [name, self.jetkvm(pen), self.microphone()]);
                let right = Piece::row(quiet::GAP, [stopped, slow, latency]);
                return at_the_camera([self.area, right_area], [left, right]);
            }
            let before = Piece::row(quiet::BEFORE_NUMBER, [name, latency]);
            let row = [before, stopped, self.jetkvm(pen), self.microphone(), slow];
            return self.corner(Piece::row(quiet::GAP, row));
        }
        let latency = numbers(Align::Start, table::TWO_DIGITS);
        let (above, beside) = match self.shape {
            Shape::Slim => (self.jetkvm(pen), Piece::default()),
            _ => (Piece::default(), self.jetkvm(pen)),
        };
        let foot = Piece::row(
            table::NUMBERS,
            [latency, stopped, beside, self.microphone()],
        );
        let said = Piece::column(0.0, [above, name, foot]);
        self.stands(Piece::column(quiet::BELOW_TROUBLE, [slow, said]))
    }

    /// Black, until something is bad or the microphone is on.
    pub fn alert(&self) -> Vec<Mark> {
        let pen = self.text();
        let is_bad = matches!(self.facts.verdict, Verdict::Bad(_));
        let bad = |piece: Piece| if is_bad { piece } else { Piece::default() };
        let slow = bad(self.slow(self.trouble(), Ink::Quiet));
        let latency = bad(self.latency(pen, Ink::Quiet, 0.0, Align::Start));
        let stopped = self.stopped(self.trouble());
        if self.shape.lies() {
            let warning = Piece::row(quiet::GAP, [self.microphone(), stopped, slow]);
            if self.shape == Shape::Tall {
                self.corner(Piece::row(quiet::GAP, [warning, latency]))
            } else {
                self.horizontal(quiet::GAP, Align::Start, [warning, latency])
            }
        } else {
            let numbers = Piece::column(quiet::BELOW_TROUBLE, [slow, latency]);
            self.stands(Piece::column(0.0, [self.microphone(), stopped, numbers]))
        }
    }

    /// Puts `piece` at the left end of a bar that lies, and into the corner of a thick one.
    fn corner(&self, piece: Piece) -> Vec<Mark> {
        if self.shape == Shape::Tall {
            self.above(piece, table::BOTTOM)
        } else {
            self.lies(piece, Align::Start)
        }
    }

    /// Says it in plain words.
    pub fn sentence(&self) -> Vec<Mark> {
        let is_large = matches!(self.shape, Shape::Tall | Shape::Wide);
        let pen = if is_large {
            self.pen(sentence::LARGE)
        } else {
            self.text()
        };
        let trouble = match self.shape {
            Shape::Slim => self.pen(sentence::SLIM_TROUBLE),
            _ => pen,
        };
        // Where a line ends: in every bar that stands, and in a thin one more often.
        let breaks = |text: &str| -> Vec<String> {
            let lines = match self.shape {
                Shape::Slim => text.replace('^', "|"),
                Shape::Wide => text.replace('|', " ").replace('^', "|"),
                Shape::Low | Shape::Tall => text.replace(['|', '^'], " "),
            };
            lines.split('|').map(ToOwned::to_owned).collect()
        };
        let paragraph = |pen: Pen<'_>, text: &str, ink| {
            let lines = breaks(text);
            Piece::column(0.0, lines.iter().map(|line| pen.write(line, ink)))
        };

        let name = self.name(pen, Ink::Strong, self.room());
        let first = match self.facts.numbers {
            Err(Stopped::Reconnecting) => paragraph(trouble, "is|reconnecting.", Ink::Bad),
            Err(Stopped::Silent(seconds)) => {
                let text = format!("sent no new|picture for|{seconds} s.");
                paragraph(trouble, &text, Ink::Bad)
            }
            Ok(numbers) => {
                let latency = format!("{} ms", whole(numbers.latency.sum()));
                let over = if numbers.latency.encode.is_none() {
                    "over|"
                } else {
                    ""
                };
                let way = match self.facts.jetkvm {
                    Jetkvm::Aside => ".",
                    Jetkvm::Passes | Jetkvm::Encodes => ",^through the|JetKVM.",
                };
                // The latency stands out in the middle of a line.
                let lines = breaks(&format!("is {over}*|behind{way}"));
                let lines = lines.iter().map(|line| match line.split_once('*') {
                    Some((before, after)) => pen.line([
                        (before, Ink::Quiet),
                        (latency.as_str(), Ink::Strong),
                        (after, Ink::Quiet),
                    ]),
                    None => pen.write(line, Ink::Quiet),
                });
                Piece::column(0.0, lines)
            }
        };
        let microphone = if self.facts.microphone {
            paragraph(pen, "Microphone|on.", Ink::Quiet)
        } else {
            Piece::default()
        };
        let slow = self.slow_part(Ink::Quiet).map(|(part, ink)| {
            let text = match part {
                Part::Encode => "Encoding there|is slow.",
                Part::Network => "The network|is slow.",
                Part::Decode => "Decoding here|is slow.",
            };
            paragraph(pen, text, ink)
        });
        let slow = slow.unwrap_or_default().in_slot(Slot::Slow);
        let microphone = microphone.in_slot(Slot::Microphone);
        if self.shape.lies() {
            let space = pen.write("a a", Ink::Quiet).size.x - pen.write("aa", Ink::Quiet).size.x;
            let first = Piece::row(space, [name, first]);
            let status = Piece::row(sentence::GAP, [microphone, slow]);
            return self.horizontal(sentence::GAP, Align::Start, [first, status]);
        }
        let first = Piece::column(0.0, [name, first]);
        let column = Piece::column(sentence::BETWEEN, [slow, microphone, first]);
        let bottom = if is_large {
            sentence::BOTTOM_LARGE
        } else {
            table::BOTTOM
        };
        self.above(column, bottom)
    }

    /// A small card with the name, the latency, the frames and the parts of the latency.
    pub fn widget(&self) -> Vec<Mark> {
        match self.shape {
            Shape::Low => self.pill(),
            Shape::Tall => {
                let card = self.card(&widget::TALL);
                self.lies(card, Align::End)
            }
            Shape::Slim | Shape::Wide => self.standing_card(),
        }
    }

    fn pill(&self) -> Vec<Mark> {
        let pen = self.text();
        let numbers = if self.numbers().is_some() {
            let row = [
                self.latency(pen, Ink::Strong, table::THREE_DIGITS, Align::End),
                self.shares(widget::PILL_LINE).in_slot(Slot::Numbers),
                self.frames(pen, table::THREE_DIGITS, Align::End),
            ];
            Piece::row(widget::PILL_GAP, row)
        } else {
            self.stopped(pen)
        };
        let who = Piece::row(
            widget::PILL_GAP,
            [
                self.microphone(),
                self.name(pen.faced(Face::TabularMedium), Ink::Strong, table::NAME),
                self.jetkvm(pen),
            ],
        );
        let numbers = numbers.at_least(widget::PILL_NUMBERS, Align::Start);
        let (left, inside, height) = if self.right_of_camera.is_some() {
            (
                who,
                numbers,
                widget::PILL_HEIGHT.min(self.area.height() - 2.0),
            )
        } else {
            (
                Piece::default(),
                Piece::row(widget::PILL_GAP, [who, numbers]),
                widget::PILL_HEIGHT,
            )
        };
        let size = vec2(inside.size.x + 2.0 * widget::PILL_PADDING, height);
        let top = 0.5 * (size.y - inside.size.y);
        let inside = inside.padded(widget::PILL_PADDING, top, widget::PILL_PADDING, top);
        let pill = Piece::fill(
            size,
            corner_radius(widget::PILL_RADIUS.min(height * 0.5)),
            Ink::Card,
        )
        .with(inside);
        // What is slow has its room beside the pill from the start.
        let room = Piece::space(vec2(widget::PILL_TROUBLE, pen.size.line));
        let slow = room.with(self.slow(pen, Ink::Strong));
        let right = Piece::row(widget::PILL_TROUBLE_GAP, [pill, slow]);
        self.horizontal(0.0, Align::End, [left, right])
    }

    fn standing_card(&self) -> Vec<Mark> {
        let is_slim = self.shape == Shape::Slim;
        let (card, gap, trouble) = if is_slim {
            (&widget::SLIM, widget::ABOVE_SLIM, widget::SLIM_TROUBLE)
        } else {
            (&widget::WIDE, widget::ABOVE, table::TEXT)
        };
        let jetkvm = if is_slim {
            self.jetkvm(self.pen(widget::SLIM_JETKVM))
        } else {
            Piece::default()
        };
        let slow = self.slow(self.pen(trouble), Ink::Strong);
        let above = [slow, jetkvm].map(|piece| {
            if piece.is_empty() {
                piece
            } else {
                piece.padded(card.side, 0.0, 0.0, 0.0)
            }
        });
        let [slow, jetkvm] = above;
        let column = Piece::column(gap, [slow, jetkvm, self.card(card)]);
        let mut area = self.area;
        area.max.y -= table::BOTTOM;
        column.placed(area, Align::Middle, Align::End)
    }

    fn header(&self, inner: f32, pen: Pen<'_>) -> Piece {
        let extras = if self.shape == Shape::Slim {
            Piece::default()
        } else {
            Piece::row(widget::HEADER_GAP, [self.jetkvm(pen), self.microphone()])
        };
        let slow = if self.shape == Shape::Tall {
            self.slow(self.pen(widget::TALL_TROUBLE), Ink::Strong)
        } else {
            Piece::default()
        };
        let mut room = inner;
        for piece in [&extras, &slow] {
            if !piece.is_empty() {
                room -= piece.size.x + widget::HEADER_GAP;
            }
        }
        if self.shape == Shape::Tall {
            room = room.min(widget::TALL_NAME);
        }
        let name = self.name(pen.faced(Face::TabularMedium), Ink::Strong, room);
        let header = Piece::row(widget::HEADER_GAP, [name, extras]);
        let left = inner - slow.size.x;
        header.with(slow.moved(vec2(left, 0.0)))
    }

    fn card(&self, card: &widget::Card) -> Piece {
        let inner = card.width - 2.0 * card.side;
        let pen = self.pen(card.text);
        let is_slim = self.shape == Shape::Slim;
        let header = self.header(inner, pen);

        let middle = Piece::space(vec2(inner, card.middle));
        let middle = if let Some(numbers) = self.numbers() {
            let frames = self.frames(
                pen,
                table::TWO_DIGITS,
                if is_slim { Align::Start } else { Align::End },
            );
            let mut room = inner;
            if !is_slim {
                room -= frames.size.x + table::UNIT;
            }
            let unit = pen.write("ms", Ink::Quiet);
            room -= unit.size.x + table::UNIT;
            let mut latency = card.latency;
            let mut over = Piece::default();
            if numbers.latency.encode.is_none() {
                latency = card.latency_over;
                over = pen.write("over", Ink::Quiet);
                room -= over.size.x + table::UNIT;
            }
            // Keep the card and its labels at their usual sizes when the large digits need more room.
            let value = whole(numbers.latency.sum());
            let large = pen.faced(Face::TabularMedium);
            let mut number = large.sized(latency).write(&value, Ink::Strong);
            if number.size.x > room {
                latency.size = (latency.size * room / number.size.x).floor();
                number = large.sized(latency).write(&value, Ink::Strong);
            }
            let digits = large.sized(latency);
            let down = digits.baseline() - pen.baseline();
            let number = if over.is_empty() {
                number.at_least(table::TWO_DIGITS * latency.size, Align::Start)
            } else {
                over.moved(vec2(0.0, down)).beside(table::UNIT, number)
            };
            let latency = number.beside(table::UNIT, unit.moved(vec2(0.0, down)));
            let frames = if is_slim {
                frames.moved(vec2(0.0, card.latency.line))
            } else {
                let left = inner - frames.size.x;
                frames.moved(vec2(left, down))
            };
            middle.with(latency).with(frames).in_slot(Slot::Numbers)
        } else {
            middle.with(self.stopped_in(card, inner))
        };
        let middle = if is_slim {
            let sign = self.microphone();
            let corner = vec2(inner, card.middle) - Vec2::splat(table::MICROPHONE);
            middle.with(sign.moved(corner))
        } else {
            middle
        };

        let line = self.shares(inner);
        let column = Piece::column(0.0, [header, middle, line_below(line)]);
        let size = vec2(card.width, column.size.y + card.top + card.bottom);
        let inside = column.padded(card.side, card.top, card.side, card.bottom);
        Piece::fill(size, corner_radius(card.radius), Ink::Card).with(inside)
    }

    /// What stopped, in the place of the numbers of a `card` that is `inner` wide inside.
    fn stopped_in(&self, card: &widget::Card, inner: f32) -> Piece {
        let pen = match self.shape {
            Shape::Slim => self.pen(widget::SLIM_TROUBLE),
            _ => self.pen(card.text),
        };
        let lines = match (self.facts.numbers, self.shape) {
            (Ok(_), _) => return Piece::default(),
            (Err(Stopped::Reconnecting), _) => vec!["Reconnecting".to_owned()],
            (Err(Stopped::Silent(seconds)), Shape::Tall) => {
                vec![format!("No new picture for {seconds} s")]
            }
            (Err(Stopped::Silent(seconds)), Shape::Slim) => {
                let words = ["No new", "picture"].map(ToOwned::to_owned);
                let seconds = [format!("for {seconds} s")];
                words.into_iter().chain(seconds).collect()
            }
            (Err(Stopped::Silent(seconds)), _) => {
                vec!["No new picture".to_owned(), format!("for {seconds} s")]
            }
        };
        let lines = lines
            .iter()
            .map(|line| pen.write_within(line, Ink::Bad, inner));
        let said = Piece::column(0.0, lines).in_slot(Slot::Stopped);
        if self.shape == Shape::Tall {
            let down = 0.5 * (card.middle - said.size.y);
            said.moved(vec2(0.0, down))
        } else {
            said
        }
    }

    /// The three parts of the latency as one line of this `width`, each with its share of it.
    fn shares(&self, width: f32) -> Piece {
        let widths = shares(self.lengths, width - 2.0 * widget::LINE_GAP);
        let ends = widget::ENDS;
        let pieces = Part::VARIANTS.iter().zip(widths).map(|(&part, width)| {
            let left = if part == Part::Encode { ends.x } else { ends.y };
            let right = if part == Part::Decode { ends.x } else { ends.y };
            let [left, right] = [left, right].map(radius);
            let corners = CornerRadius {
                nw: left,
                sw: left,
                ne: right,
                se: right,
            };
            let size = vec2(width, widget::LINE);
            match self.numbers() {
                None => Piece::fill(size, corners, Ink::CardIdle),
                Some(numbers) if numbers.latency.of(part).is_none() => {
                    Piece::outline(size, corners, Ink::Part(part))
                }
                Some(_) => Piece::fill(size, corners, Ink::Part(part)),
            }
        });
        Piece::row(widget::LINE_GAP, pieces)
    }

    /// The way of the picture from there to here.
    pub fn path(&self) -> Vec<Mark> {
        if self.shape.lies() {
            self.path_lies()
        } else {
            self.path_stands()
        }
    }

    fn path_lies(&self) -> Vec<Mark> {
        let pen = self.text();
        let ink = |part| match self.numbers() {
            Some(_) => Ink::Part(part),
            None => Ink::Idle,
        };
        let numbers = [
            self.latency(pen, Ink::Strong, table::THREE_DIGITS, Align::End),
            self.frames(pen, table::THREE_DIGITS, Align::End),
            self.stopped(pen),
        ];
        let numbers = Piece::row(table::NUMBERS, numbers);
        // More than its room, as with a long number, goes on to the right, and moves nothing.
        let numbers = Piece {
            size: vec2(path::NUMBERS, numbers.size.y),
            ..numbers
        };
        let who = Piece::row(
            path::GAP,
            [
                self.slow(pen, Ink::Strong),
                self.microphone(),
                self.name(pen, Ink::Quiet, table::NAME),
            ],
        );
        let path = Piece::row(
            path::GAP,
            [
                monitor(ink(Part::Encode)),
                self.way(),
                laptop(ink(Part::Decode)),
                numbers,
            ],
        );
        self.horizontal(path::GAP, Align::End, [who, path])
    }

    /// The line from one computer to the other, each part of it as long as it takes.
    fn way(&self) -> Piece {
        let is_thick = self.shape == Shape::Tall;
        let scale = if is_thick {
            path::MILLISECOND_THICK
        } else {
            path::MILLISECOND
        };
        let lengths = self.lengths.map(|length| length * scale);
        // Keep short parts to scale and share the remaining room among the ones that run out of it.
        let mut sorted = lengths;
        sorted.sort_unstable_by(f32::total_cmp);
        let [short, middle, _] = sorted;
        let left = path::LONGEST - short.min(path::LONGEST / 3.0);
        let limit = left - middle.min(left / 2.0);
        let label = self.pen(path::LABEL);
        let part = |part: Part, length: f32| {
            let broken = length > limit;
            let length = length.min(limit);
            let mut stroke = self.stroke(part, vec2(length, path::LINE));
            if broken {
                stroke = stroke.with(self.mark(part, length));
            }
            if is_thick && let Some(numbers) = self.numbers() {
                let name = (length >= path::NAMED).then_some(part.name());
                let name = self.label(label, name, numbers, part);
                stroke = stroke.with(name.moved(vec2(0.0, path::LABEL_BELOW)));
            }
            stroke
        };
        let [encode, network, decode] = lengths;
        let encode = part(Part::Encode, encode);
        let after = [part(Part::Network, network), part(Part::Decode, decode)];
        let jetkvm = self.jetkvm(self.pen(path::JETKVM));
        let jetkvm = if jetkvm.is_empty() {
            jetkvm
        } else {
            jetkvm.padded(path::JETKVM_PADDING, 0.0, path::JETKVM_PADDING, 0.0)
        };
        let cable = Piece::fill(vec2(path::CABLE, path::LINE), 1, Ink::Strong);
        let before = match self.facts.jetkvm {
            // It stands where the picture leaves for the network, and over HDMI, it is the one that encodes.
            Jetkvm::Encodes => vec![cable, jetkvm, encode],
            Jetkvm::Passes | Jetkvm::Aside => vec![encode, jetkvm],
        };
        Piece::row(path::LINE_GAP, before.into_iter().chain(after))
    }

    /// One part of the line, dashed where nobody says how long it takes.
    fn stroke(&self, part: Part, size: Vec2) -> Piece {
        let Some(numbers) = self.numbers() else {
            return Piece::fill(size, 1, Ink::Idle);
        };
        if numbers.latency.of(part).is_some() {
            return Piece::fill(size, 1, Ink::Part(part));
        }
        let (along, dash) = if size.x > size.y {
            (vec2(1.0, 0.0), vec2(path::DASH, path::LINE))
        } else {
            (vec2(0.0, 1.0), vec2(path::LINE, path::DASH))
        };
        let length = size.max_elem();
        let mut stroke = Piece::space(size);
        let mut from = 0.0;
        while from < length {
            let dash = dash.min(size - from * along);
            stroke = stroke.with(Piece::fill(dash, 0, Ink::Part(part)).moved(from * along));
            from += 2.0 * path::DASH;
        }
        stroke
    }

    /// The mark of a part that is longer than its room: two strokes that lean, and nothing between them.
    fn mark(&self, part: Part, length: f32) -> Piece {
        let ink = match self.numbers() {
            Some(_) => Ink::Part(part),
            None => Ink::Idle,
        };
        let middle = pos2(length, path::LINE) * 0.5;
        let half = 0.5 * path::MARK;
        let lean = vec2(0.5 * path::MARK_LEAN, 0.0);
        let top = |x: f32| middle + vec2(x, -half.y) + lean;
        let bottom = |x: f32| middle + vec2(x, half.y) - lean;
        // Each stroke is inside of the mark's width.
        let inside = half.x - 0.5 * path::LINE;
        let gap = vec![top(0.0), bottom(0.0)];
        let gap = Piece::line(Vec2::ZERO, gap, 2.0 * half.x, Ink::Black);
        [-inside, inside].into_iter().fold(gap, |mark, x| {
            let stroke = vec![top(x), bottom(x)];
            mark.with(Piece::line(Vec2::ZERO, stroke, path::LINE, ink))
        })
    }

    /// How long a part takes, after its `name` if there is room for that.
    fn label(&self, pen: Pen<'_>, name: Option<&str>, numbers: Numbers, part: Part) -> Piece {
        let is_bad = self.facts.verdict.bad() == Some(part);
        let ink = |usual| if is_bad { Ink::Bad } else { usual };
        let name = name.map_or_else(String::new, |name| format!("{name} "));
        let value = numbers
            .latency
            .of(part)
            .map_or_else(|| "?".to_owned(), whole);
        pen.line([
            (name.as_str(), ink(Ink::Quiet)),
            (value.as_str(), ink(Ink::Strong)),
        ])
        .in_slot(Slot::Numbers)
    }

    /// Beside the picture the strokes are equal and the numbers say how long each part takes.
    fn path_stands(&self) -> Vec<Mark> {
        let is_slim = self.shape == Shape::Slim;
        let pen = self.text();
        let label = self.pen(path::STROKE_LABEL);
        let part = |part: Part| {
            let stroke = self.stroke(part, vec2(path::LINE, path::STROKE));
            let Some(numbers) = self.numbers() else {
                return stroke;
            };
            let name = (!is_slim).then_some(part.name());
            let down = 0.5 * (path::STROKE - path::STROKE_LABEL.line);
            let said = self.label(label, name, numbers, part);
            stroke.with(said.moved(vec2(path::STROKE_LABEL_LEFT, down)))
        };
        let mut strokes: Vec<_> = Part::VARIANTS.iter().copied().map(part).collect();
        let before = usize::from(self.facts.jetkvm != Jetkvm::Encodes);
        strokes.insert(before, self.jetkvm(self.pen(path::JETKVM)));
        let strokes = Piece::column(path::LINE_GAP, strokes);
        let strokes = strokes.padded(path::STROKE_LEFT, 0.0, 0.0, path::BELOW_STROKES);

        let latency = self.latency(pen, Ink::Strong, table::TWO_DIGITS, Align::Start);
        let frames = self.frames(pen, table::TWO_DIGITS, Align::Start);
        let stopped = self.stopped(self.trouble());
        let foot = if is_slim {
            // Two lines, also where there is only one to say, so that nothing above them moves.
            let foot = Piece::column(0.0, [latency, frames, stopped]);
            let room = Piece::space(vec2(0.0, 2.0 * pen.size.line));
            room.with(foot)
        } else {
            let row = [latency, frames, stopped, self.microphone()];
            Piece::row(table::NUMBERS, row)
        };
        let name = self.name(pen, Ink::Quiet, self.room());
        let said = Piece::column(0.0, [strokes, name, foot]);
        let slow = self.slow(self.trouble(), Ink::Strong);
        let mut marks = self.stands(Piece::column(path::BELOW_TROUBLE, [slow, said]));
        if is_slim {
            let corner = self.area.max - path::MICROPHONE_SLIM - Vec2::splat(table::MICROPHONE);
            marks.extend(self.microphone().moved(corner.to_vec2()).marks);
        }
        marks
    }

    /// Every number there is.
    pub fn terminal(&self) -> Vec<Mark> {
        let pen = self.pen(if self.shape == Shape::Slim {
            terminal::SLIM
        } else {
            terminal::TEXT
        });
        let pen = pen.faced(Face::Number);
        let name = |room| self.name(pen, Ink::Value, room);
        if self.shape == Shape::Low {
            let gap = if self.right_of_camera.is_some() {
                table::NUMBERS
            } else {
                terminal::GAP
            };
            let [timing, right] = self.terminal_low(pen, gap);
            let room = if self.right_of_camera.is_some() {
                self.room()
                    .min(self.area.width() - 2.0 * table::SIDE - gap - timing.size.x)
            } else {
                self.room()
            };
            let left = Piece::row(gap, [name(room), timing]);
            return self.horizontal(gap, Align::Start, [left, right]);
        }
        let way = pen.write(self.terminal_way(), Ink::Value);
        let wrong = self.terminal_wrong(pen);
        self.terminal_blocks(pen, [name(self.room()), way], self.rows(), wrong)
    }

    fn terminal_way(&self) -> &'static str {
        match self.facts.jetkvm {
            Jetkvm::Aside => "direct",
            Jetkvm::Passes | Jetkvm::Encodes => "JetKVM",
        }
    }

    fn terminal_wrong(&self, pen: Pen<'_>) -> Piece {
        if self.numbers().is_some() {
            let pen = match self.shape {
                Shape::Slim => pen.sized(table::SLIM_TROUBLE),
                _ => pen,
            };
            self.slow(pen, Ink::Value)
        } else {
            self.stopped_terminal(pen)
        }
    }

    /// Returns the fixed timing group and the right-hand group of a horizontal terminal bar.
    fn terminal_low(&self, pen: Pen<'_>, gap: f32) -> [Piece; 2] {
        // A value has room for the longest one that is usual, so that what follows stays in its place.
        let digit = pen.write("0", Ink::Value).size.x;
        let mut rows = self.rows().into_iter().map(|row| {
            let value = pen.write(&row.value, row.ink);
            let row_of = [
                pen.write(row.label, row.label_ink),
                value.at_least(row.room * digit, Align::Start),
            ];
            Piece::row(terminal::VALUE_GAP, row_of).in_slot_if(row.slot)
        });
        let way = pen.write(self.terminal_way(), Ink::Value);
        let timing = rows.by_ref().take(1 + Part::VARIANTS.len());
        let timing = Piece::row(gap, std::iter::once(way).chain(timing));
        let right = Piece::row(gap, rows.chain([self.terminal_wrong(pen)]));
        [timing, right]
    }

    fn terminal_blocks(
        &self,
        pen: Pen<'_>,
        [name, way]: [Piece; 2],
        rows: Vec<Row>,
        wrong: Piece,
    ) -> Vec<Mark> {
        let is_slim = self.shape == Shape::Slim;
        let (least, gap) = if is_slim {
            (terminal::BLOCK_SLIM, terminal::VALUE_GAP_SLIM)
        } else {
            (terminal::BLOCK, terminal::VALUE_GAP)
        };
        let block = |rows: &mut dyn Iterator<Item = Row>| {
            let written: Vec<_> = rows
                .map(|row| {
                    let label = pen.write(row.label, row.label_ink).in_slot_if(row.slot);
                    let value = pen.write(&row.value, row.ink).in_slot_if(row.slot);
                    [label, value]
                })
                .collect();
            let widths = written
                .iter()
                .map(|[label, value]| label.size.x + gap + value.size.x);
            let width = widths.fold(least, f32::max);
            let lines = written.into_iter().map(|[label, value]| {
                let left = width - value.size.x;
                let line = Piece::space(vec2(width, pen.size.line));
                line.with(label).with(value.moved(vec2(left, 0.0)))
            });
            Piece::column(0.0, lines)
        };
        let [columns, lines] = self.facts.size;
        let size = pen.write(&format!("{columns}×{lines}"), Ink::Value);
        let mut rows = rows.into_iter();
        let latency = rows.next();
        let mut parts = rows.by_ref().take(Part::VARIANTS.len());
        let (who, times) = if is_slim {
            // The latency has no room for its label.
            let latency = latency.map(|row| pen.write(&row.value, row.ink));
            let times = Piece::column(0.0, [latency.unwrap_or_default(), block(&mut parts)]);
            (Piece::column(0.0, [name, way]), times)
        } else {
            let times = block(&mut latency.into_iter().chain(parts));
            (Piece::column(0.0, [name, way, size]), times)
        };
        let rest = block(&mut rows.filter(|row| !(is_slim && row.is_extra)));
        if self.shape == Shape::Tall {
            let blocks = [who, times, rest, wrong].map(|piece| {
                if piece.is_empty() {
                    return piece;
                }
                let size = vec2(piece.size.x, terminal::BLOCK_HEIGHT.max(piece.size.y));
                Piece { size, ..piece }.at_least(least, Align::Start)
            });
            return self.lies(Piece::row(terminal::BETWEEN, blocks), Align::Start);
        }
        self.stands(Piece::column(
            terminal::BETWEEN_STANDING,
            [wrong, who, times, rest],
        ))
    }

    /// What stopped, which in a thin bar takes a line for each few words.
    fn stopped_terminal(&self, pen: Pen<'_>) -> Piece {
        match (self.facts.numbers, self.shape) {
            (Err(Stopped::Silent(seconds)), Shape::Slim) => {
                let lines = ["No new", "picture", &format!("for {seconds} s")];
                let pen = pen.sized(table::SLIM_TROUBLE);
                let lines = lines.map(|line| pen.write(line, Ink::Bad));
                Piece::column(0.0, lines).in_slot(Slot::Stopped)
            }
            (_, Shape::Slim) => self.stopped(pen.sized(table::SLIM_TROUBLE)),
            _ => self.stopped(pen),
        }
    }

    /// The numbers with their labels.
    ///
    /// Without a picture, every one keeps its place and has no value.
    fn rows(&self) -> Vec<Row> {
        let numbers = self.numbers();
        let value = |text: &dyn Fn(Numbers) -> String| numbers.map_or_else(|| "–".to_owned(), text);
        let unit = if matches!(self.shape, Shape::Tall | Shape::Wide) {
            " ms"
        } else {
            ""
        };
        let latency = Row {
            ink: Ink::Latency,
            ..Row::new(
                "latency",
                value(&|numbers| {
                    let over = if numbers.latency.encode.is_none() {
                        "over "
                    } else {
                        ""
                    };
                    format!("{over}{} ms", whole(numbers.latency.sum()))
                }),
                6.0,
            )
        };
        let parts = Part::VARIANTS.iter().map(|&part| {
            let label = match part {
                Part::Encode => "encode",
                Part::Network => "network",
                Part::Decode => "decode",
            };
            let text = value(&|numbers| {
                let time = numbers
                    .latency
                    .of(part)
                    .map_or_else(|| "?".to_owned(), whole);
                format!("{time}{unit}")
            });
            let row = Row::new(label, text, 3.0);
            if numbers.is_some() && self.facts.verdict.bad() == Some(part) {
                Row {
                    label_ink: Ink::Bad,
                    ink: Ink::Bad,
                    ..row
                }
            } else {
                row
            }
        });
        let frames = Row::new("fps", value(&|numbers| whole(numbers.frames)), 3.0);
        let loss = Row::new(
            "loss",
            value(&|numbers| {
                numbers
                    .loss
                    .map_or_else(|| "–".to_owned(), |loss| format!("{loss:.1}%"))
            }),
            5.0,
        );
        let rate = Row {
            is_extra: true,
            ..Row::new(
                "Mbit/s",
                value(&|numbers| numbers.rate.map_or_else(|| "–".to_owned(), whole)),
                3.0,
            )
        };
        let microphone = self.facts.microphone.then(|| Row {
            slot: Some(Slot::Microphone),
            ..Row::new("mic", "on".to_owned(), 0.0)
        });
        let mut rows = vec![latency];
        rows.extend(parts);
        rows.extend([frames, loss, rate]);
        rows.extend(microphone);
        rows
    }
}

/// A number of the terminal with its label.
struct Row {
    label: &'static str,
    value: String,
    label_ink: Ink,
    ink: Ink,
    /// How many characters the value has room for in a line.
    room: f32,
    /// Whether a thin bar has no room for it.
    is_extra: bool,
    slot: Option<Slot>,
}

impl Row {
    fn new(label: &'static str, value: String, room: f32) -> Self {
        Self {
            label,
            value,
            label_ink: Ink::Label,
            ink: Ink::Value,
            room,
            is_extra: false,
            slot: None,
        }
    }
}

fn line_below(line: Piece) -> Piece {
    line.padded(0.0, widget::LINE_ABOVE, 0.0, 0.0)
}

/// Splits `width` by `lengths`, where none gets less than a part needs.
fn shares(lengths: [f32; 3], width: f32) -> [f32; 3] {
    let least = widget::PART_LEAST;
    let mut scale = width / lengths.iter().sum::<f32>();
    // A part that is widened takes from the others, after which another one can be too narrow.
    for _ in lengths {
        let (mut left, mut shared) = (width, 0.0);
        for length in lengths {
            if length * scale < least {
                left -= least;
            } else {
                shared += length;
            }
        }
        scale = left / shared;
    }
    lengths.map(|length| (length * scale).max(least))
}

fn radius(points: f32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the radii of the bars are small whole numbers"
    )]
    let radius = points as u8;
    radius
}

fn corner_radius(points: f32) -> CornerRadius {
    CornerRadius::same(radius(points))
}

/// The computer that is shown.
fn monitor(ink: Ink) -> Piece {
    let screen = frame(29.0, 68.0, 227.0, 188.0);
    let stand = vec![
        pos2(102.0, 188.0),
        pos2(94.0, 222.0),
        pos2(162.0, 222.0),
        pos2(154.0, 188.0),
    ];
    icon(path::ICON, 256.0, vec![(screen, true), (stand, false)], ink)
}

/// This computer.
fn laptop(ink: Ink) -> Piece {
    let screen = frame(50.0, 70.0, 206.0, 180.0);
    let keys = frame(14.0, 180.0, 242.0, 208.0);
    icon(path::ICON, 256.0, vec![(screen, true), (keys, true)], ink)
}

/// Returns whether the two camera rectangles can hold Terminal's left and right groups.
pub fn terminal_fits_camera(areas: [Rect; 2]) -> bool {
    static WIDTHS: LazyLock<[f32; 2]> = LazyLock::new(measure_terminal_camera);
    let [left, right] = areas;
    let [need_left, need_right] = *WIDTHS;
    left.width() >= need_left && right.width() >= need_right
}

/// Measures the minimum width of each camera rectangle that holds Terminal without clipping.
fn measure_terminal_camera() -> [f32; 2] {
    let context = egui::Context::default();
    crate::side::theme::dress(&context);
    let painter = context.layer_painter(egui::LayerId::background());
    let measure = |facts: &Facts| {
        let scene = Scene {
            painter: &painter,
            facts,
            lengths: [0.0; 3],
            shape: Shape::Low,
            area: Rect::NOTHING,
            right_of_camera: Some(Rect::NOTHING),
        };
        let pen = scene.pen(terminal::TEXT).faced(Face::Number);
        let [timing, right] = scene.terminal_low(pen, table::NUMBERS);
        // Leave room for at least a short truncated computer name beside the timing group.
        let min_name = pen.write("00000", Ink::Value).size.x;
        [min_name + table::NUMBERS + timing.size.x, right.size.x]
    };
    // Measure the widest usual left group: JetKVM with unknown encode time ("over 100 ms").
    let [left, _] = measure(&Facts {
        name: String::new(),
        jetkvm: Jetkvm::Encodes,
        size: [1920, 1080],
        numbers: Ok(Numbers {
            latency: crate::measure::Latency {
                encode: None,
                network: 92.0,
                decode: 8.0,
            },
            frames: 60.0,
            loss: Some(0.0),
            rate: Some(14.0),
        }),
        verdict: Verdict::Good,
        microphone: false,
    });
    // Measure the widest usual right group: microphone on with a stopped picture.
    let [_, right] = measure(&Facts {
        name: String::new(),
        jetkvm: Jetkvm::Aside,
        size: [1920, 1080],
        numbers: Err(Stopped::Silent(99)),
        verdict: Verdict::Good,
        microphone: true,
    });
    [left, right].map(|width| width + 2.0 * table::SIDE)
}
