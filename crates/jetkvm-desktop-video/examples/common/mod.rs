//! What the examples share: reading Annex B files.

use jetkvm_desktop_video::Codec;

/// Returns the codec of the Annex B file at `path` from its extension: H.264 for `.h264`,
/// H.265 otherwise.
pub fn codec_of(path: &str) -> Codec {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str());
    if extension.is_some_and(|extension| extension.eq_ignore_ascii_case("h264")) {
        Codec::H264
    } else {
        Codec::H265
    }
}

/// Splits an Annex B stream into access units, each with its start codes.
pub fn access_units(data: &[u8], codec: Codec) -> Vec<&[u8]> {
    let starts: Vec<usize> = (0..data.len().saturating_sub(2))
        .filter(|&at| data.get(at..at + 3) == Some(&[0, 0, 1]))
        .map(|at| {
            if at > 0 && data.get(at - 1) == Some(&0) {
                at - 1
            } else {
                at
            }
        })
        .collect();
    let mut units = Vec::new();
    let mut unit_start = None;
    let mut has_picture = false;
    for (index, &start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(data.len());
        let header = data.get(start..end).map_or(&[][..], |nal| {
            let offset = if nal.starts_with(&[0, 0, 0, 1]) { 4 } else { 3 };
            nal.get(offset..).unwrap_or_default()
        });
        let Nal {
            picture,
            opens_unit,
        } = classify(header, codec);
        // A new access unit begins at its first picture's first slice, or at the parameter
        // sets and messages that come before it.
        if opens_unit
            && has_picture
            && let Some(begin) = unit_start.replace(start)
        {
            units.extend(data.get(begin..start));
            has_picture = false;
        }
        unit_start.get_or_insert(start);
        has_picture |= picture;
    }
    if let Some(begin) = unit_start {
        units.extend(data.get(begin..));
    }
    units
}

/// What a NAL unit means for splitting a stream into access units.
struct Nal {
    /// Whether it carries a slice of a picture.
    picture: bool,
    /// Whether it opens a new access unit when the current one already has a picture.
    opens_unit: bool,
}

/// Returns what the NAL unit starting with `header` means for splitting the stream.
fn classify(header: &[u8], codec: Codec) -> Nal {
    let (Some(&first), second) = (header.first(), header.get(1).copied().unwrap_or(0)) else {
        return Nal {
            picture: false,
            opens_unit: false,
        };
    };
    match codec {
        Codec::H264 => {
            let kind = first & 0x1f;
            // A slice whose first macroblock is 0 starts a picture.
            let slice = (1..=5).contains(&kind);
            Nal {
                picture: slice,
                opens_unit: matches!(kind, 6..=9 | 14..=18) || (slice && second & 0x80 != 0),
            }
        }
        Codec::H265 => {
            let kind = (first >> 1) & 0x3f;
            let third = header.get(2).copied().unwrap_or(0);
            // A slice segment flagged first in its picture starts one.
            let slice = kind <= 31;
            Nal {
                picture: slice,
                opens_unit: matches!(kind, 32..=35 | 39 | 41..=44 | 48..=55)
                    || (slice && third & 0x80 != 0),
            }
        }
    }
}
