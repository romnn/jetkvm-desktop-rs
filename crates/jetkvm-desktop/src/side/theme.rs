//! The side window's colors and type.

use std::sync::Arc;

use egui::epaint::text::VariationCoords;
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextFormat, Theme};

const ICONS: &str = "icons";
const TABULAR: &str = "tabular";

/// Icons of `Icons.ttf`, a subset of Phosphor's light weight.
pub const POWER: &str = "\u{e3da}";
pub const RESET: &str = "\u{e036}";
pub const FORCE_OFF: &str = "\u{e2e0}";
pub const CHOICES: &str = "\u{e140}";
pub const FULL_SCREEN: &str = "\u{e1d0}";
pub const EXIT_FULL_SCREEN: &str = "\u{e1ce}";
pub const MICROPHONE: &str = "\u{e326}";
pub const MICROPHONE_OFF: &str = "\u{e328}";
pub const TV: &str = "\u{e404}";
pub const SPEAKER: &str = "\u{e44a}";
pub const SPEAKER_OFF: &str = "\u{e45a}";

/// The colors of one theme.
///
/// In both, any two of `encode`, `network`, `client` and `trouble` stay apart with each kind
/// of color blindness, as a part of the latency turns from its own color to `trouble`.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub surface: Color32,
    pub raised: Color32,
    pub hovered: Color32,
    pub selected: Color32,
    /// What floats above the window, such as a menu.
    pub floating: Color32,
    pub ink: Color32,
    pub quiet: Color32,
    /// For what is not connected, weaker than any text.
    pub idle: Color32,
    pub line: Color32,
    /// For whoever encodes the picture: the target or the JetKVM.
    pub encode: Color32,
    pub network: Color32,
    pub client: Color32,
    pub trouble: Color32,
    /// `trouble` for text, which needs more contrast than an area.
    pub trouble_ink: Color32,
    /// For controls, dark or light enough for `on_accent` text.
    pub accent: Color32,
    pub on_accent: Color32,
    /// The power button while the target's power LED is lit.
    pub lit: Color32,
}

const LIGHT: Palette = Palette {
    surface: Color32::WHITE,
    raised: Color32::from_rgb(0xf4, 0xf4, 0xf5),
    hovered: Color32::from_rgb(0xea, 0xea, 0xec),
    selected: Color32::WHITE,
    floating: Color32::WHITE,
    ink: Color32::from_rgb(0x1d, 0x1d, 0x1f),
    quiet: Color32::from_rgb(0x6e, 0x6e, 0x73),
    idle: Color32::from_rgb(0xb9, 0xb9, 0xbe),
    line: Color32::from_rgba_premultiplied(0, 0, 0, 20),
    encode: Color32::from_rgb(0xea, 0xa8, 0x43),
    network: Color32::from_rgb(0xa7, 0x87, 0x91),
    client: Color32::from_rgb(0x8a, 0x5a, 0xd1),
    trouble: Color32::from_rgb(0xe5, 0x3e, 0x44),
    trouble_ink: Color32::from_rgb(0xd0, 0x3f, 0x4f),
    accent: Color32::from_rgb(0x8a, 0x5a, 0xd1),
    on_accent: Color32::WHITE,
    lit: Color32::from_rgb(0x28, 0xa9, 0x4a),
};

const DARK: Palette = Palette {
    surface: Color32::from_rgb(0x1a, 0x1a, 0x1b),
    raised: Color32::from_rgb(0x26, 0x26, 0x28),
    hovered: Color32::from_rgb(0x32, 0x32, 0x34),
    selected: Color32::from_rgb(0x3d, 0x3d, 0x40),
    floating: Color32::from_rgb(0x32, 0x32, 0x34),
    ink: Color32::from_rgb(0xf5, 0xf5, 0xf7),
    quiet: Color32::from_rgb(0x98, 0x98, 0x9d),
    idle: Color32::from_rgb(0x5c, 0x5c, 0x60),
    line: Color32::from_rgba_premultiplied(20, 20, 20, 20),
    encode: Color32::from_rgb(0xec, 0xc1, 0x6c),
    network: Color32::from_rgb(0xc2, 0x8f, 0x9a),
    client: Color32::from_rgb(0x8b, 0x6f, 0xde),
    trouble: Color32::from_rgb(0xf8, 0x3b, 0x4c),
    trouble_ink: Color32::from_rgb(0xff, 0x80, 0x88),
    accent: Color32::from_rgb(0x8b, 0x6f, 0xde),
    on_accent: Color32::from_rgb(0x1a, 0x1a, 0x1b),
    lit: Color32::from_rgb(0x32, 0xd1, 0x5a),
};

impl Palette {
    pub fn of(theme: Theme) -> Self {
        match theme {
            Theme::Light => LIGHT,
            Theme::Dark => DARK,
        }
    }

    /// The colors for controls on what floats, each a step from its background.
    pub fn on_floating(&self) -> Self {
        Self {
            raised: mix(self.floating, self.ink, 0.06),
            hovered: mix(self.floating, self.ink, 0.12),
            ..*self
        }
    }
}

/// A text style of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Regular,
    Medium,
    Semibold,
    /// Digits, each as wide as the others, so a number stands still while it counts.
    Number,
    /// The same as strong as [`Self::Medium`].
    MediumNumber,
    /// The large number at the top.
    Headline,
    /// Text whose digits are each as wide as the others, in the shapes of the text.
    Tabular,
    TabularMedium,
    Icon,
}

impl Face {
    pub fn format(self, size: f32, color: Color32) -> TextFormat {
        let (family, weight) = match self {
            Self::Regular => (FontFamily::Proportional, 400.0),
            Self::Medium => (FontFamily::Proportional, 500.0),
            Self::Semibold => (FontFamily::Proportional, 600.0),
            Self::Number => (FontFamily::Monospace, 400.0),
            Self::MediumNumber | Self::Headline => (FontFamily::Monospace, 500.0),
            Self::Tabular => (FontFamily::Name(TABULAR.into()), 400.0),
            Self::TabularMedium => (FontFamily::Name(TABULAR.into()), 500.0),
            Self::Icon => (FontFamily::Name(ICONS.into()), 300.0),
        };
        let mut format = TextFormat::simple(FontId::new(size, family), color);
        if self != Self::Icon {
            format.coords = VariationCoords::new([(b"wght", weight)]);
        }
        if self == Self::Headline {
            format.extra_letter_spacing = -0.045 * size;
        }
        format
    }
}

/// Gives `context` the fonts, and carets in the accent's color.
pub fn dress(context: &egui::Context) {
    context.set_fonts(fonts());
    for theme in [Theme::Light, Theme::Dark] {
        context.style_mut_of(theme, |style| {
            style.visuals.text_cursor.stroke = Stroke::new(1.5, Palette::of(theme).accent);
        });
    }
}

/// The viewer embeds subsets of Geist, Geist Mono and the icons and uses egui's fonts for the rest.
/// Geist's fixed-width digits have their own subset because egui cannot select that feature.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let embedded: [(&str, &'static [u8]); 4] = [
        ("Geist", include_bytes!("../../assets/fonts/Geist.ttf")),
        (
            "Geist Mono",
            include_bytes!("../../assets/fonts/GeistMono.ttf"),
        ),
        (
            TABULAR,
            include_bytes!("../../assets/fonts/GeistDigits.ttf"),
        ),
        (ICONS, include_bytes!("../../assets/fonts/Icons.ttf")),
    ];
    for (name, bytes) in embedded {
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }
    let mut prefer = |family: FontFamily, name: &str| {
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(0, name.to_owned());
    };
    prefer(FontFamily::Proportional, "Geist");
    prefer(FontFamily::Monospace, "Geist Mono");
    prefer(FontFamily::Name(ICONS.into()), ICONS);
    // Everything but the digits is that of the usual text.
    let text = fonts.families.get(&FontFamily::Proportional);
    let mut tabular = text.cloned().unwrap_or_default();
    tabular.insert(0, TABULAR.to_owned());
    let family = FontFamily::Name(TABULAR.into());
    fonts.families.insert(family, tabular);
    fonts
}

/// `from` moved towards `to` by `share`, from 0 to 1.
pub fn mix(from: Color32, to: Color32, share: f32) -> Color32 {
    from.lerp_to_gamma(to, share)
}

/// Near-black or white, whichever reads better on `color`.
pub fn ink_on(color: Color32) -> Color32 {
    let [red, green, blue, _] = color.to_array().map(f32::from);
    if 0.299 * red + 0.587 * green + 0.114 * blue > 125.0 {
        Color32::from_rgb(0x1a, 0x1a, 0x1b)
    } else {
        Color32::WHITE
    }
}
