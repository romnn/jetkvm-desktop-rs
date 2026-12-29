//! The device's side of the binary HID protocol on the `hidrpc` channel.

/// The handshake, which both sides send: its type and the protocol's version.
pub(crate) const HANDSHAKE: [u8; 2] = [0x01, 0x01];

/// The type of the report with the keys that are down.
const KEYS_DOWN: u8 = 0x33;

/// An input message as it arrived, with the plain numbers of the protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HidInput {
    /// The whole state of the keyboard.
    Keyboard {
        /// One bit for each modifier held.
        modifiers: u8,
        /// The usages of the other keys held.
        keys: Vec<u8>,
    },
    /// One key that goes down or up.
    Key {
        /// The key's usage.
        key: u8,
        /// Whether it goes down.
        pressed: bool,
    },
    /// A tap on the USB consumer page, understood only by a directly connected computer.
    MediaKey {
        /// The consumer usage.
        usage: u16,
    },
    /// The keys that are down stay down.
    KeepAlive,
    /// The absolute pointer.
    Pointer {
        /// The horizontal position, from 0 to 32767.
        x: u32,
        /// The vertical position, from 0 to 32767.
        y: u32,
        /// One bit for each button held.
        buttons: u8,
    },
    /// The wheel, in notches.
    Wheel {
        /// Up is positive.
        vertical: i8,
        /// Right is positive.
        horizontal: i8,
    },
    /// A scroll in parts of a notch, which has 120; only a computer takes it.
    Scroll {
        /// Up is positive.
        vertical: i16,
        /// Right is positive.
        horizontal: i16,
    },
    /// Text to type.
    Text {
        /// The delay between two characters.
        delay_ms: u16,
        /// The text.
        text: String,
    },
    /// A message the protocol does not have.
    Unknown(Vec<u8>),
}

impl HidInput {
    pub(crate) fn decode(message: &[u8]) -> Self {
        match *message {
            [0x02, modifiers, ref keys @ ..] => Self::Keyboard {
                modifiers,
                keys: keys.to_vec(),
            },
            [0x03, x0, x1, x2, x3, y0, y1, y2, y3, buttons] => Self::Pointer {
                x: u32::from_be_bytes([x0, x1, x2, x3]),
                y: u32::from_be_bytes([y0, y1, y2, y3]),
                buttons,
            },
            [0x04, vertical, horizontal] => Self::Wheel {
                vertical: i8::from_be_bytes([vertical]),
                horizontal: i8::from_be_bytes([horizontal]),
            },
            [0x80, v0, v1, h0, h1] => Self::Scroll {
                vertical: i16::from_be_bytes([v0, v1]),
                horizontal: i16::from_be_bytes([h0, h1]),
            },
            [0x05, key, pressed @ (0 | 1)] => Self::Key {
                key,
                pressed: pressed == 1,
            },
            [0x81, high, low] => Self::MediaKey {
                usage: u16::from_be_bytes([high, low]),
            },
            [0x09] => Self::KeepAlive,
            // After the type come the paste flags and the number of the run.
            [0x0a, _, _, d0, d1, ref text @ ..] => match std::str::from_utf8(text) {
                Ok(text) => Self::Text {
                    delay_ms: u16::from_be_bytes([d0, d1]),
                    text: text.into(),
                },
                Err(_) => Self::Unknown(message.into()),
            },
            _ => Self::Unknown(message.into()),
        }
    }
}

/// Encodes the report with the keys that are down.
pub(crate) fn keys_down(modifiers: u8, keys: &[u8]) -> Vec<u8> {
    [&[KEYS_DOWN, modifiers], keys].concat()
}
