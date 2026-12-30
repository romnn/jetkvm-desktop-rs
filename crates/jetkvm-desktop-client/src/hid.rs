//! The binary HID protocol of the `hidrpc` data channels.
//!
//! Every message is one type byte followed by its payload.
//! Multi-byte integers are big-endian.
//! The layouts follow the firmware's decoder in `internal/hidrpc/message.go`
//! and the web UI's encoder in `ui/src/hooks/hidRpc.ts`.

/// The HID protocol version this client speaks.
pub const PROTOCOL_VERSION: u8 = 1;

/// The largest absolute pointer coordinate, from the device's HID report descriptor.
pub const ABSOLUTE_MAX: u16 = 32767;

const TYPE_HANDSHAKE: u8 = 0x01;
const TYPE_KEYBOARD_REPORT: u8 = 0x02;
const TYPE_POINTER_REPORT: u8 = 0x03;
const TYPE_WHEEL_REPORT: u8 = 0x04;
const TYPE_KEYPRESS_REPORT: u8 = 0x05;
const TYPE_KEYPRESS_KEEP_ALIVE: u8 = 0x09;
const TYPE_TYPE_TEXT: u8 = 0x0A;
/// Only OS Services itself takes it, once it said so.
const TYPE_SCROLL_REPORT: u8 = 0x80;
const TYPE_MEDIA_KEY: u8 = 0x81;
const TYPE_MOVE_REPORT: u8 = 0x82;
const TYPE_KEYBOARD_LED_STATE: u8 = 0x32;
const TYPE_KEYDOWN_STATE: u8 = 0x33;
const TYPE_KEYBOARD_MACRO_STATE: u8 = 0x34;

/// A USB HID keyboard usage from usage page 7, such as `0x04` for the A key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyUsage(pub u8);

/// USB consumer page usages that OS Services accepts as taps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum MediaKey {
    /// Increase display brightness.
    BrightnessUp = 0x6F,
    /// Decrease display brightness.
    BrightnessDown = 0x70,
    /// Skip to the next track.
    NextTrack = 0xB5,
    /// Return to the previous track.
    PreviousTrack = 0xB6,
    /// Stop playback.
    Stop = 0xB7,
    /// Toggle playback.
    PlayPause = 0xCD,
}

/// The modifier byte of a keyboard report: one bit per modifier key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers(pub u8);

/// The pressed mouse buttons, as the bits of the device's pointer report.
///
/// Bit 0 is the primary button, then secondary, middle, back and forward.
/// The device's absolute and relative reports both declare these five buttons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MouseButtons(u8);

impl MouseButtons {
    /// The primary, usually left, button.
    pub const PRIMARY: Self = Self(1 << 0);
    /// The secondary, usually right, button.
    pub const SECONDARY: Self = Self(1 << 1);
    /// The middle button or wheel click.
    pub const MIDDLE: Self = Self(1 << 2);
    /// The back side button.
    pub const BACK: Self = Self(1 << 3);
    /// The forward side button.
    pub const FORWARD: Self = Self(1 << 4);

    /// Returns these buttons with `button` pressed or released.
    #[must_use]
    pub fn with(self, button: Self, pressed: bool) -> Self {
        if pressed {
            Self(self.0 | button.0)
        } else {
            Self(self.0 & !button.0)
        }
    }

    /// Returns the report byte.
    #[must_use]
    pub fn bits(self) -> u8 {
        self.0
    }
}

/// A position on one axis of the absolute pointer, from `0` to [`ABSOLUTE_MAX`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AbsoluteCoordinate(u16);

impl AbsoluteCoordinate {
    /// The left or top edge.
    pub const FIRST: Self = Self(0);
    /// The right or bottom edge.
    pub const LAST: Self = Self(ABSOLUTE_MAX);

    /// Returns the coordinate at `fraction` of the axis, clamping to the screen.
    ///
    /// `0.0` is the left or top edge and `1.0` the right or bottom edge.
    /// Non-finite values map to `0`.
    #[must_use]
    pub fn from_fraction(fraction: f64) -> Self {
        Self::between(Self::FIRST, Self::LAST, fraction)
    }

    /// Returns the coordinate with the report value `value`, or [`Self::LAST`] beyond it.
    #[must_use]
    pub fn from_value(value: u16) -> Self {
        Self(value.min(ABSOLUTE_MAX))
    }

    /// Returns the coordinate at `fraction` of the way from `first` to `last`, clamping to them.
    ///
    /// Non-finite values map to `first`.
    #[must_use]
    pub fn between(first: Self, last: Self, fraction: f64) -> Self {
        if !fraction.is_finite() {
            return first;
        }
        let (first, last) = (f64::from(first.0), f64::from(last.0));
        // Each of the coordinates has an equal share of the way, the last one too.
        // The clamp keeps the value between two coordinates, so the cast cannot truncate.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the value lies between two values of 0..=32767"
        )]
        let value = (first + fraction * (last - first + 1.0))
            .floor()
            .clamp(first, last) as u16;
        Self(value)
    }

    /// Returns the coordinate as the device's report value.
    #[must_use]
    pub fn value(self) -> u16 {
        self.0
    }
}

/// A message from the client to the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMessage {
    /// Opens the protocol; the device answers with its own handshake.
    Handshake,
    /// Replaces the whole keyboard state, which resets stuck keys.
    KeyboardReport {
        /// The modifiers held.
        modifiers: Modifiers,
        /// Up to six non-modifier keys held.
        keys: Vec<KeyUsage>,
    },
    /// Presses or releases one key, modifiers included.
    Keypress {
        /// The key.
        key: KeyUsage,
        /// Whether the key goes down rather than up.
        pressed: bool,
    },
    /// Presses and releases a consumer key in one report on a direct connection.
    /// Older versions of OS Services ignore it.
    TapMediaKey(MediaKey),
    /// Keeps the held keys down: the device releases a key it hears nothing about for 100 ms.
    KeypressKeepAlive,
    /// Moves the absolute pointer and sets the buttons.
    Pointer {
        /// The horizontal position.
        x: AbsoluteCoordinate,
        /// The vertical position.
        y: AbsoluteCoordinate,
        /// The buttons held.
        buttons: MouseButtons,
    },
    /// Moves the pointer relatively and sets the buttons on a direct connection.
    Move {
        /// Horizontal counts; positive moves right.
        x: i16,
        /// Vertical counts; positive moves down.
        y: i16,
        /// The buttons held.
        buttons: MouseButtons,
    },
    /// Turns the wheel by whole notches.
    Wheel {
        /// Vertical notches; positive scrolls up, as in a HID wheel report.
        vertical: i8,
        /// Horizontal notches; positive scrolls right.
        horizontal: i8,
    },
    /// Scrolls by less than a notch, or by any distance.
    ///
    /// Only for a target whose [`GuestInput::fine_wheel`](crate::state::GuestInput::fine_wheel) says
    /// that it takes this; a JetKVM has no such report.
    Scroll {
        /// The distance up, in parts of a notch, which has 120.
        vertical: i16,
        /// The distance to the right, in the same parts.
        horizontal: i16,
    },
    /// Types text on the target with the device's configured keyboard layout.
    TypeText {
        /// The text, at most 512 characters for a single message.
        text: String,
    },
}

/// The delay between typed characters, in milliseconds, that the web UI uses.
const TYPE_TEXT_DELAY_MS: u16 = 20;

impl ClientMessage {
    /// Encodes the message for a `hidrpc` data channel.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Handshake => vec![TYPE_HANDSHAKE, PROTOCOL_VERSION],
            Self::KeyboardReport { modifiers, keys } => {
                let mut bytes = Vec::with_capacity(2 + keys.len());
                bytes.push(TYPE_KEYBOARD_REPORT);
                bytes.push(modifiers.0);
                bytes.extend(keys.iter().map(|key| key.0));
                bytes
            }
            Self::Keypress { key, pressed } => {
                vec![TYPE_KEYPRESS_REPORT, key.0, u8::from(*pressed)]
            }
            Self::TapMediaKey(key) => {
                let [high, low] = (*key as u16).to_be_bytes();
                vec![TYPE_MEDIA_KEY, high, low]
            }
            Self::KeypressKeepAlive => vec![TYPE_KEYPRESS_KEEP_ALIVE],
            Self::Pointer { x, y, buttons } => {
                let mut bytes = Vec::with_capacity(10);
                bytes.push(TYPE_POINTER_REPORT);
                // The decoder reads each coordinate as a 32-bit big-endian integer.
                bytes.extend_from_slice(&u32::from(x.value()).to_be_bytes());
                bytes.extend_from_slice(&u32::from(y.value()).to_be_bytes());
                bytes.push(buttons.bits());
                bytes
            }
            Self::Move { x, y, buttons } => {
                let ([x0, x1], [y0, y1]) = (x.to_be_bytes(), y.to_be_bytes());
                vec![TYPE_MOVE_REPORT, x0, x1, y0, y1, buttons.bits()]
            }
            Self::Wheel {
                vertical,
                horizontal,
            } => vec![
                TYPE_WHEEL_REPORT,
                vertical.to_be_bytes()[0],
                horizontal.to_be_bytes()[0],
            ],
            Self::Scroll {
                vertical,
                horizontal,
            } => {
                let [v0, v1] = vertical.to_be_bytes();
                let [h0, h1] = horizontal.to_be_bytes();
                vec![TYPE_SCROLL_REPORT, v0, v1, h0, h1]
            }
            Self::TypeText { text } => {
                let mut bytes = Vec::with_capacity(5 + text.len());
                bytes.push(TYPE_TYPE_TEXT);
                // No paste flags and run 0: one self-contained typing run.
                bytes.push(0);
                bytes.push(0);
                bytes.extend_from_slice(&TYPE_TEXT_DELAY_MS.to_be_bytes());
                bytes.extend_from_slice(text.as_bytes());
                bytes
            }
        }
    }
}

/// The keyboard LEDs the target has switched on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyboardLeds(u8);

impl KeyboardLeds {
    /// Whether Num Lock is on.
    #[must_use]
    pub fn num_lock(self) -> bool {
        self.0 & 0x01 != 0
    }

    /// Whether Caps Lock is on.
    #[must_use]
    pub fn caps_lock(self) -> bool {
        self.0 & 0x02 != 0
    }

    /// Whether Scroll Lock is on.
    #[must_use]
    pub fn scroll_lock(self) -> bool {
        self.0 & 0x04 != 0
    }
}

/// A message from the device to the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceMessage {
    /// The device accepted the protocol at `version`.
    Handshake {
        /// The device's protocol version.
        version: u8,
    },
    /// The target changed its keyboard LEDs.
    KeyboardLeds(KeyboardLeds),
    /// The keys the device currently holds down on the target.
    KeysDown {
        /// The modifiers held.
        modifiers: Modifiers,
        /// The other keys held.
        keys: Vec<KeyUsage>,
    },
    /// A keyboard macro run started or ended.
    MacroState {
        /// Whether the run is starting rather than ending.
        running: bool,
        /// The run's identifier.
        run: u8,
    },
}

/// A device message that could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The message had no bytes.
    #[error("empty hid message")]
    Empty,
    /// The message type is not one the device sends.
    #[error("unknown hid message type {0:#04x}")]
    UnknownType(u8),
    /// The payload is shorter than its type requires.
    #[error("hid message type {message_type:#04x} is too short")]
    Truncated {
        /// The message type.
        message_type: u8,
    },
}

impl DeviceMessage {
    /// Decodes a message received on a `hidrpc` data channel.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] when the bytes are empty, of an unknown type, or truncated.
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let Some((&message_type, payload)) = bytes.split_first() else {
            return Err(DecodeError::Empty);
        };
        let truncated = DecodeError::Truncated { message_type };
        match message_type {
            TYPE_HANDSHAKE => {
                let &version = payload.first().ok_or(truncated)?;
                Ok(Self::Handshake { version })
            }
            TYPE_KEYBOARD_LED_STATE => {
                let &leds = payload.first().ok_or(truncated)?;
                Ok(Self::KeyboardLeds(KeyboardLeds(leds)))
            }
            TYPE_KEYDOWN_STATE => {
                let Some((&modifiers, keys)) = payload.split_first() else {
                    return Err(truncated);
                };
                Ok(Self::KeysDown {
                    modifiers: Modifiers(modifiers),
                    keys: keys
                        .iter()
                        .filter(|&&key| key != 0)
                        .map(|&key| KeyUsage(key))
                        .collect(),
                })
            }
            TYPE_KEYBOARD_MACRO_STATE => {
                let [state, run, ..] = *payload else {
                    return Err(truncated);
                };
                Ok(Self::MacroState {
                    running: state == 1,
                    run,
                })
            }
            other => Err(DecodeError::UnknownType(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Each encoding matches the byte layout the firmware decodes.
    #[test]
    fn client_messages_encode_to_the_firmware_layout() {
        // Handshake at version 1
        assert_that!(ClientMessage::Handshake.encode(), eq(&[0x01, 0x01]));

        // Key A down, then up
        let key_a = KeyUsage(0x04);
        assert_that!(
            ClientMessage::Keypress {
                key: key_a,
                pressed: true
            }
            .encode(),
            eq(&[0x05, 0x04, 0x01])
        );
        assert_that!(
            ClientMessage::Keypress {
                key: key_a,
                pressed: false
            }
            .encode(),
            eq(&[0x05, 0x04, 0x00])
        );

        // Pointer at the bottom-right corner with the primary button held
        let corner = AbsoluteCoordinate::from_fraction(1.0);
        assert_that!(
            ClientMessage::Pointer {
                x: corner,
                y: corner,
                buttons: MouseButtons::default().with(MouseButtons::PRIMARY, true),
            }
            .encode(),
            eq(&[0x03, 0, 0, 0x7f, 0xff, 0, 0, 0x7f, 0xff, 0x01])
        );

        assert_that!(
            ClientMessage::Move {
                x: 12,
                y: -5,
                buttons: MouseButtons::PRIMARY
            }
            .encode(),
            eq(&[0x82, 0, 12, 0xff, 0xfb, 0x01])
        );

        // One notch down and one notch left, as two's complement bytes
        assert_that!(
            ClientMessage::Wheel {
                vertical: -1,
                horizontal: -1
            }
            .encode(),
            eq(&[0x04, 0xff, 0xff])
        );

        // An eighth of a notch up and two and a half to the left
        assert_that!(
            ClientMessage::Scroll {
                vertical: 15,
                horizontal: -300
            }
            .encode(),
            eq(&[0x80, 0, 15, 0xfe, 0xd4])
        );

        // Text typed with the web UI's 20 ms delay
        assert_that!(
            ClientMessage::TypeText { text: "hi".into() }.encode(),
            eq(&[0x0a, 0, 0, 0, 20, b'h', b'i'])
        );
    }

    /// Fractions outside the screen clamp to its edges, and non-finite inputs map to zero.
    #[test]
    fn absolute_coordinates_clamp_to_the_screen() {
        assert_that!(AbsoluteCoordinate::from_fraction(-0.5).value(), eq(0));
        assert_that!(AbsoluteCoordinate::from_fraction(0.5).value(), eq(16384));
        assert_that!(
            AbsoluteCoordinate::from_fraction(7.0).value(),
            eq(ABSOLUTE_MAX)
        );
        assert_that!(AbsoluteCoordinate::from_fraction(f64::NAN).value(), eq(0));
        assert_that!(
            AbsoluteCoordinate::from_fraction(f64::INFINITY).value(),
            eq(0)
        );
        assert_that!(
            AbsoluteCoordinate::from_fraction(f64::NEG_INFINITY).value(),
            eq(0)
        );
    }

    /// Device messages decode, and malformed ones are rejected rather than misread.
    #[test]
    fn device_messages_decode() {
        assert_that!(
            DeviceMessage::decode(&[0x01, 0x01]),
            ok(eq(&DeviceMessage::Handshake { version: 1 }))
        );

        // Caps Lock only
        let Ok(DeviceMessage::KeyboardLeds(leds)) = DeviceMessage::decode(&[0x32, 0x02]) else {
            panic!("expected keyboard leds");
        };
        assert_that!(leds.caps_lock(), eq(true));
        assert_that!(leds.num_lock(), eq(false));

        // Left shift and A held; the empty slots of the six-key array are dropped
        assert_that!(
            DeviceMessage::decode(&[0x33, 0x02, 0x04, 0, 0, 0, 0, 0]),
            ok(eq(&DeviceMessage::KeysDown {
                modifiers: Modifiers(0x02),
                keys: vec![KeyUsage(0x04)],
            }))
        );

        assert_that!(DeviceMessage::decode(&[]), err(eq(&DecodeError::Empty)));
        assert_that!(
            DeviceMessage::decode(&[0x34, 0x01]),
            err(eq(&DecodeError::Truncated { message_type: 0x34 }))
        );
        assert_that!(
            DeviceMessage::decode(&[0x7f]),
            err(eq(&DecodeError::UnknownType(0x7f)))
        );
    }
}
