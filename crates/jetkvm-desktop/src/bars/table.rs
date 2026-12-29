//! Every number of the bars: places and sizes in points, and times.
//!
//! These values follow the approved prototype.

use egui::Color32;

use crate::motion::Timing;

/// How thick a bar is before it shows anything, and from which on it is a thick one.
pub struct Room {
    pub least: f32,
    pub thick: f32,
}

/// A bar above or below the picture.
pub const LYING: Room = Room {
    least: 28.0,
    thick: 110.0,
};
/// A bar beside the picture.
pub const STANDING: Room = Room {
    least: 96.0,
    thick: 170.0,
};

/// The space between the end of a bar and what is in it.
pub const SIDE: f32 = 24.0;
/// The same in a thin bar that stands.
pub const SIDE_SLIM: f32 = 10.0;
/// The space below the last line, where that does not stand in the middle.
pub const BOTTOM: f32 = 22.0;
/// The most that the name of the computer takes of a bar that lies.
pub const NAME: f32 = 200.0;
/// The room of three digits and of two, as a share of the size of the text.
pub const THREE_DIGITS: f32 = 1.83;
pub const TWO_DIGITS: f32 = 1.22;
/// The space between a number and its unit.
pub const UNIT: f32 = 4.0;
/// The space between the numbers in a bar that stands.
pub const NUMBERS: f32 = 12.0;
pub const MICROPHONE: f32 = 16.0;

/// A size of text, and the height of its lines.
#[derive(Debug, Clone, Copy)]
pub struct Type {
    pub size: f32,
    pub line: f32,
}

const fn text(size: f32, line: f32) -> Type {
    Type { size, line }
}

pub const TEXT: Type = text(13.0, 18.0);
pub const SLIM: Type = text(12.0, 18.0);
/// What is wrong, in a thin bar that stands.
pub const SLIM_TROUBLE: Type = text(10.5, 18.0);

pub mod quiet {
    pub const GAP: f32 = 14.0;
    /// The number has the room of three digits, which looks wider than it is.
    pub const BEFORE_NUMBER: f32 = 10.0;
    /// The space below what is wrong, in a bar that stands.
    pub const BELOW_TROUBLE: f32 = 4.0;
}

pub mod sentence {
    use super::{Type, text};

    pub const LARGE: Type = text(15.0, 23.0);
    pub const SLIM_TROUBLE: Type = text(11.5, 18.0);
    pub const GAP: f32 = 5.0;
    pub const BETWEEN: f32 = 4.0;
    /// Its lines are taller, so that its text ends where that of the others does.
    pub const BOTTOM_LARGE: f32 = 20.0;
}

pub mod widget {
    use egui::{Vec2, vec2};

    use super::{Type, text};

    pub const PILL_HEIGHT: f32 = 34.0;
    pub const PILL_RADIUS: f32 = 17.0;
    pub const PILL_PADDING: f32 = 17.0;
    pub const PILL_GAP: f32 = 12.0;
    /// The least room of the numbers, which what stopped takes too.
    pub const PILL_NUMBERS: f32 = 174.0;
    pub const PILL_LINE: f32 = 64.0;
    /// The space between the pill and what is slow, and the room that it has from the start.
    pub const PILL_TROUBLE_GAP: f32 = 14.0;
    pub const PILL_TROUBLE: f32 = 86.0;

    /// A card that is not a pill.
    pub struct Card {
        pub width: f32,
        pub radius: f32,
        pub top: f32,
        pub side: f32,
        pub bottom: f32,
        /// The height of the latency and what is beside or below it.
        pub middle: f32,
        pub text: Type,
        pub latency: Type,
        /// The latency where a word stands before it.
        pub latency_over: Type,
    }

    const LATENCY: Type = text(32.0, 38.0);

    pub const TALL: Card = Card {
        width: 252.0,
        radius: 18.0,
        top: 12.0,
        side: 18.0,
        bottom: 16.0,
        middle: 38.0,
        text: super::TEXT,
        latency: LATENCY,
        latency_over: LATENCY,
    };
    pub const WIDE: Card = Card {
        width: 172.0,
        radius: 18.0,
        top: 13.0,
        side: 16.0,
        bottom: 15.0,
        middle: 38.0,
        text: super::TEXT,
        latency: LATENCY,
        latency_over: LATENCY,
    };
    pub const SLIM: Card = Card {
        width: 84.0,
        radius: 14.0,
        top: 9.0,
        side: 7.0,
        bottom: 11.0,
        middle: 45.0,
        text: text(11.0, 15.0),
        latency: text(25.0, 30.0),
        latency_over: text(18.0, 30.0),
    };
    pub const HEADER_GAP: f32 = 8.0;
    /// The most that the name takes of the header in which what is slow stands too.
    pub const TALL_NAME: f32 = 96.0;
    pub const TALL_TROUBLE: Type = text(12.0, 18.0);
    pub const SLIM_TROUBLE: Type = text(10.5, 15.0);
    pub const SLIM_JETKVM: Type = text(12.0, 15.0);
    /// The space between the card and what stands above it.
    pub const ABOVE: f32 = 10.0;
    pub const ABOVE_SLIM: f32 = 4.0;

    /// The line of the three parts.
    pub const LINE: f32 = 4.0;
    pub const LINE_GAP: f32 = 2.0;
    pub const LINE_ABOVE: f32 = 7.0;
    pub const PART_LEAST: f32 = 6.0;
    /// How round the ends of the line are, and those of its parts.
    pub const ENDS: Vec2 = vec2(2.0, 1.0);
}

pub mod path {
    use egui::{Vec2, vec2};

    use super::{Type, text};

    pub const GAP: f32 = 10.0;
    pub const LINE: f32 = 2.0;
    pub const LINE_GAP: f32 = 3.0;
    pub const ICON: f32 = 20.0;
    /// The length of a millisecond, in a thin bar and in a thick one.
    pub const MILLISECOND: f32 = 3.0;
    pub const MILLISECOND_THICK: f32 = 9.0;
    /// The longest that the line gets; the part that has no room in it has a mark.
    pub const LONGEST: f32 = 240.0;
    pub const MARK: Vec2 = vec2(7.0, 10.0);
    /// How far the strokes of the mark lean over their height.
    pub const MARK_LEAN: f32 = 3.6;
    /// The cable from the computer to the JetKVM that encodes.
    pub const CABLE: f32 = 30.0;
    pub const DASH: f32 = 3.0;
    pub const JETKVM: Type = text(12.0, 18.0);
    pub const JETKVM_PADDING: f32 = 5.0;
    /// The room of the numbers, which what stopped takes too, so that the line stays where it is.
    pub const NUMBERS: f32 = 146.0;
    pub const LABEL: Type = text(11.0, 16.0);
    pub const LABEL_BELOW: f32 = 9.0;
    /// How long a part is at least that has its name below it.
    pub const NAMED: f32 = 52.0;

    // In a bar that stands, the parts are strokes of the same length.
    pub const STROKE: f32 = 28.0;
    pub const STROKE_LEFT: f32 = 1.0;
    pub const STROKE_LABEL: Type = text(12.0, 18.0);
    pub const STROKE_LABEL_LEFT: f32 = 12.0;
    pub const BELOW_STROKES: f32 = 8.0;
    pub const BELOW_TROUBLE: f32 = 6.0;
    /// Where the microphone stands in a thin bar, from its right and its lower edge.
    pub const MICROPHONE_SLIM: Vec2 = vec2(12.0, 23.0);
}

pub mod terminal {
    use super::{Type, text};

    pub const TEXT: Type = text(12.0, 18.0);
    pub const SLIM: Type = text(11.0, 18.0);
    pub const GAP: f32 = 20.0;
    /// The space between a label and its value, in a line and at least in a block.
    pub const VALUE_GAP: f32 = 8.0;
    pub const VALUE_GAP_SLIM: f32 = 3.0;
    /// The least width of a block.
    pub const BLOCK: f32 = 104.0;
    pub const BLOCK_SLIM: f32 = 73.0;
    pub const BLOCK_HEIGHT: f32 = 72.0;
    pub const BETWEEN: f32 = 52.0;
    pub const BETWEEN_STANDING: f32 = 14.0;
}

/// The line between the picture and the bar, in the bar.
pub const EDGE: f32 = 1.0;

/// How strong everything is while nobody looks, and while something is bad.
pub const REST: f32 = 0.7;
pub const REST_BAD: f32 = 0.8;

/// How long everything takes to get bright, and to rest again.
pub const TO_BRIGHT: Timing = Timing(0, 150);
pub const TO_REST: Timing = Timing(0, 600);
/// How long a word or an icon takes to appear.
pub const APPEAR: Timing = Timing(0, 300);
/// How long a line takes to its new length and color.
pub const CHANGE: Timing = Timing(0, 400);

/// The lighter gray at rest keeps a contrast of 4.9 to 1 on black.
pub const QUIET_AT_REST: Color32 = Color32::from_rgb(0xad, 0xad, 0xb3);
pub const CARD: Color32 = Color32::from_rgb(0x1c, 0x1c, 0x1e);
pub const CARD_IDLE: Color32 = Color32::from_rgb(0x3a, 0x3a, 0x3d);
/// The greens of the terminal: of a label, also while everything rests, of a value, and of the latency.
pub const LABEL: Color32 = Color32::from_rgb(0x6b, 0xa8, 0x7e);
pub const LABEL_AT_REST: Color32 = Color32::from_rgb(0x73, 0xb4, 0x87);
pub const VALUE: Color32 = Color32::from_rgb(0x8f, 0xd6, 0xa4);
pub const LATENCY: Color32 = Color32::from_rgb(0xd2, 0xfa, 0xdd);

/// How far a measurement must move in ms or frames per second, percent lost and Mbit/s.
pub const WHOLE: f64 = 0.8;
pub const LOSS: f64 = 0.2;
pub const RATE: f64 = 2.0;
/// From how many milliseconds on a line follows a part, and from which share of its length on.
pub const LENGTH: f64 = 3.0;
pub const LENGTH_SHARE: f64 = 0.1;
/// How long the line of a part is that nobody measures, in milliseconds.
pub const UNKNOWN: f64 = 7.0;
