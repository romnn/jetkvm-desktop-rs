//! What OS Services says about a picture in its access unit, in an SEI message that decoders skip.
//!
//! It comes with the video, so a JetKVM passes it on without knowing it.
//! `PROTOCOL.md` of OS Services describes it.

use std::time::Duration;

use crate::reach::Reach;

/// The UUID of the message.
const MESSAGE: [u8; 16] = [
    0x6b, 0x1e, 0x0f, 0x5d, 0x52, 0xa7, 0x4c, 0x39, 0x9d, 0x84, 0x2f, 0xc6, 0x71, 0xe8, 0x3a, 0x95,
];

/// What is known about a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message {
    /// The positions of the mouse that reach the display it shows, which are all without a message, as
    /// for the HDMI input.
    pub reach: Reach,
    /// How long the target took from its screen showing the picture to sending it, or `None` where
    /// nothing says so, as with OS Services up to version 1.0.0.
    pub encode: Option<Duration>,
}

impl Message {
    /// Returns what `access_unit` says about the picture it holds.
    pub fn of(access_unit: &[u8]) -> Self {
        let fields = fields(access_unit).unwrap_or_default();
        let (positions, rest) = fields.split_first_chunk().unzip();
        Self {
            reach: positions
                .copied()
                .and_then(Reach::named)
                .unwrap_or(Reach::ALL),
            encode: rest
                .and_then(<[u8]>::first_chunk)
                // The highest bit is only set to keep zero bytes out of the video stream.
                .map(|tenths| u16::from_be_bytes(*tenths) & 0x7fff)
                .map(|tenths| Duration::from_micros(100) * u32::from(tenths)),
        }
    }
}

/// Returns the message's fields behind its UUID, of which a later OS Services can have more.
fn fields(access_unit: &[u8]) -> Option<&[u8]> {
    let uuid = memchr::memmem::find(access_unit, &MESSAGE)?;
    // The size of the payload is right in front of it.
    let size = usize::from(*access_unit.get(uuid.checked_sub(1)?)?);
    access_unit.get(uuid..)?.get(..size)?.get(MESSAGE.len()..)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// The positions of the left one of two equal displays, as OS Services names them.
    const LEFT: [u8; 8] = [0x80, 0x00, 0xbf, 0xff, 0x80, 0x00, 0xff, 0xff];

    /// An H.265 access unit whose message has `fields`, before its first slice.
    fn unit(fields: &[u8]) -> googletest::Result<Vec<u8>> {
        let size = u8::try_from(MESSAGE.len() + fields.len())?;
        let slice = [0, 0, 0, 1, 0x26, 0x01, 0xaf];
        let header = [0, 0, 0, 1, 0x4e, 0x01, 5, size];
        Ok([&header[..], &MESSAGE, fields, &[0x80], &slice].concat())
    }

    /// The message of version 1.0.0 has no time, which must not read as none at all, and a later one can
    /// have more fields.
    #[gtest]
    fn each_version_of_the_message_is_understood() -> googletest::Result<()> {
        let left = Reach::named(LEFT);
        let encode = [0x80, 74];
        for (fields, expected) in [
            (LEFT.to_vec(), None),
            ([&LEFT[..], &encode].concat(), Some(7400)),
            ([&LEFT[..], &encode, &[0x81, 2]].concat(), Some(7400)),
        ] {
            let Message { reach, encode } = Message::of(&unit(&fields)?);
            expect_that!(Some(reach), eq(left));
            expect_that!(encode, eq(expected.map(Duration::from_micros)));
        }
        Ok(())
    }

    /// Without a message, and with one that makes no sense, the picture is the whole desktop.
    #[gtest]
    fn a_picture_without_a_message_is_the_whole_desktop() -> googletest::Result<()> {
        let nothing = Message {
            reach: Reach::ALL,
            encode: None,
        };
        let cut_off = [&[5, 26][..], &MESSAGE, &LEFT].concat();
        for unit in [
            vec![0, 0, 0, 1, 0x26, 0x01, 0xaf],
            MESSAGE.to_vec(),
            cut_off,
            unit(&[0xff, 0xff, 0x80, 0x00, 0x80, 0x00, 0xff, 0xff])?,
        ] {
            expect_that!(Message::of(&unit), eq(nothing));
        }
        Ok(())
    }
}
