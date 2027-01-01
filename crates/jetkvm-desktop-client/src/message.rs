//! What OS Services says about a picture in its access unit, in an SEI message that decoders skip.
//!
//! It comes with the video, so a JetKVM passes it on without knowing it.
//! `PROTOCOL.md` of OS Services describes it.

use std::time::Duration;

use memchr::memmem;

use crate::reach::Reach;
use crate::session::VideoCodec;

/// The UUID of the message.
const MESSAGE: [u8; 16] = [
    0x6b, 0x1e, 0x0f, 0x5d, 0x52, 0xa7, 0x4c, 0x39, 0x9d, 0x84, 0x2f, 0xc6, 0x71, 0xe8, 0x3a, 0x95,
];

/// The number in place of a display choice when nothing was chosen.
const NO_CHOICE: u32 = (1 << 30) - 1;

/// The bits that [`Message::changed`] can have.
const CHANGED: u64 = (1 << 45) - 1;

/// What is known about a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message {
    /// The positions of the mouse that reach the display it shows, which are all without a message, as
    /// for the HDMI input.
    pub reach: Reach,
    /// True only when the capture left the pointer for the viewer to draw.
    pub local_pointer: bool,
    /// How long the target took from its screen showing the picture to sending it, or `None` where
    /// nothing says so, as with OS Services up to version 1.0.0.
    pub encode: Option<Duration>,
    /// The display request that led to this picture, on a direct connection.
    pub choice: Option<u32>,
    /// When the target's screen showed the change that the picture shows, in microseconds on a clock of
    /// the target, which newer versions of OS Services say.
    ///
    /// A picture that shows a still screen once more has the moment of the one before.
    pub changed: Option<u64>,
}

impl Message {
    /// Returns what `access_unit` says about the picture it holds.
    #[must_use]
    pub fn of(codec: VideoCodec, access_unit: &[u8]) -> Self {
        let fields = fields(codec, access_unit).unwrap_or_default();
        let (positions, rest) = fields.split_first_chunk().unzip();
        // The time and choice have their high bits set to keep start codes out of the video.
        let word = |bytes| u16::from_be_bytes(bytes) & 0x7fff;
        let (time, rest) = rest.and_then(<[u8]>::split_first_chunk).unzip();
        let (choice, rest) = rest.and_then(<[u8]>::split_first_chunk).unzip();
        let choice =
            choice.map(|&[a, b, c, d]| (u32::from(word([a, b])) << 15) | u32::from(word([c, d])));
        let changed = rest
            .and_then(<[u8]>::first_chunk)
            .map(|&[a, b, c, d, e, f]| {
                [[a, b], [c, d], [e, f]]
                    .into_iter()
                    .fold(0, |bits, field| (bits << 15) | u64::from(word(field)))
            });
        Self {
            reach: positions.copied().map_or(Reach::ALL, Reach::named),
            // Older senders always set the high bit of first_x.
            local_pointer: positions.is_some_and(|[first, ..]| first & 0x80 == 0),
            encode: time
                .copied()
                .map(word)
                .filter(|&tenths| choice.is_none() || tenths != 0x7fff)
                .map(|tenths| Duration::from_micros(100) * u32::from(tenths)),
            choice: choice.filter(|&choice| choice != NO_CHOICE),
            changed,
        }
    }

    /// Returns how long the target needed for the picture until its last packet left at `left_at`, in
    /// microseconds on the clock of [`Self::changed`].
    #[must_use]
    pub fn until(&self, left_at: u64) -> Option<Duration> {
        let took = left_at.wrapping_sub(self.changed?) & CHANGED;
        Some(Duration::from_micros(took))
    }
}

/// Returns the message's fields behind its UUID, of which a later OS Services can have more.
fn fields(codec: VideoCodec, access_unit: &[u8]) -> Option<&[u8]> {
    const START_CODE: [u8; 3] = [0, 0, 1];
    // The headers of an SEI unit, then the type of the message.
    let sei: &[u8] = match codec {
        VideoCodec::H264 => &[0x06, 5],
        VideoCodec::H265 => &[0x4e, 0x01, 5],
    };
    let mut rest = access_unit;
    loop {
        let start = memmem::find(rest, &START_CODE)?;
        rest = rest.get(start + START_CODE.len()..)?;
        let header = *rest.first()?;
        let is_slice = match codec {
            VideoCodec::H264 => (1..=5).contains(&(header & 0x1f)),
            VideoCodec::H265 => (header >> 1) & 0x3f < 32,
        };
        // The message comes before the picture, which is too large to search.
        if is_slice {
            return None;
        }
        let Some(message) = rest.strip_prefix(sei) else {
            continue;
        };
        let end = memmem::find(message, &START_CODE).unwrap_or(message.len());
        let (size, message) = message.get(..end)?.split_first()?;
        if let Some((payload, [0x80, ..])) = message.split_at_checked(usize::from(*size))
            && let Some(fields) = payload.strip_prefix(&MESSAGE)
        {
            return Some(fields);
        }
    }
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
            let Message {
                reach,
                local_pointer,
                encode,
                choice,
                changed,
            } = Message::of(VideoCodec::H265, &unit(&fields)?);
            expect_that!(reach, eq(left));
            expect_that!(local_pointer, eq(false));
            expect_that!(choice, none());
            expect_that!(changed, none());
            expect_that!(encode, eq(expected.map(Duration::from_micros)));
        }
        Ok(())
    }

    /// Only the high bit of the first position changes when the capture leaves out the pointer.
    #[gtest]
    fn the_pointer_belongs_to_each_picture() -> googletest::Result<()> {
        let fields = [
            0, 0, 0xbf, 0xff, 0x80, 0, 0xff, 0xff, 0x80, 74, 0x80, 0, 0x80, 3,
        ];
        let h265 = unit(&fields)?;
        let h264 = [
            &[0, 0, 1, 6, 5, 30][..],
            &MESSAGE,
            &fields,
            &[0x80, 0, 0, 1, 0x65],
        ]
        .concat();
        for (codec, picture) in [(VideoCodec::H264, h264), (VideoCodec::H265, h265)] {
            let message = Message::of(codec, &picture);
            expect_that!(message.local_pointer, eq(true));
            expect_that!(message.reach, eq(Reach::named(LEFT)));
            expect_that!(message.encode, some(eq(Duration::from_micros(7400))));
            expect_that!(message.choice, some(eq(3)));
        }
        Ok(())
    }

    /// The display choice survives a missing encode time.
    #[gtest]
    fn pictures_identify_the_display_choice() -> googletest::Result<()> {
        for (time, expected) in [([0x80, 74], Some(7400)), ([0xff, 0xff], None)] {
            let fields = [&LEFT[..], &time, &[0x80, 2, 0x80, 3]].concat();
            let message = Message::of(VideoCodec::H265, &unit(&fields)?);
            expect_that!(message.choice, some(eq(65539)));
            expect_that!(message.encode, eq(expected.map(Duration::from_micros)));
        }
        Ok(())
    }

    /// The moment of the change comes behind the choice, also where nothing was chosen, and the time since
    /// then is right when the clock has more bits than the message.
    #[gtest]
    fn pictures_say_when_the_screen_changed() -> googletest::Result<()> {
        let moment = [0x80, 1, 0x80, 2, 0x80, 3];
        for (choice, expected) in [([0x80, 2, 0x80, 3], Some(65539)), ([0xff; 4], None)] {
            let fields = [&LEFT[..], &[0x80, 74], &choice, &moment].concat();
            let message = Message::of(VideoCodec::H265, &unit(&fields)?);
            expect_that!(message.choice, eq(expected));
            expect_that!(message.encode, some(eq(Duration::from_micros(7400))));
            let changed = (1 << 30) | (2 << 15) | 3;
            expect_that!(message.changed, some(eq(changed)));
            let left_at = (1 << 46) + changed + 9_000;
            expect_that!(
                message.until(left_at),
                some(eq(Duration::from_micros(9_000)))
            );
        }
        Ok(())
    }

    /// Without a message, and with one that makes no sense, the picture is the whole desktop.
    #[gtest]
    fn a_picture_without_a_message_is_the_whole_desktop() -> googletest::Result<()> {
        let nothing = Message {
            reach: Reach::ALL,
            local_pointer: false,
            encode: None,
            choice: None,
            changed: None,
        };
        let slice = [0, 0, 0, 1, 0x26, 0x01, 0xaf];
        let whole = unit(&[&LEFT[..], &[0x80, 74]].concat())?;
        // The size of the message reaches into the slice, whose bytes are no part of it.
        let message = whole.strip_suffix(&slice).unwrap_or_default();
        let (cut_off, _) = message.split_at(message.len() - 3);
        for unit in [
            slice.to_vec(),
            unit(&[0, 0])?,
            MESSAGE.to_vec(),
            [cut_off, &slice, &[0x80; 8]].concat(),
            // The picture itself can have any bytes.
            [&slice[..], &whole].concat(),
        ] {
            expect_that!(Message::of(VideoCodec::H265, &unit), eq(nothing));
        }
        Ok(())
    }
}
