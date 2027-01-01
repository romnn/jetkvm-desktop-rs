//! Writes one Matroska file of a recording: the video as it arrived, and the sound in 16-bit samples.
//!
//! What a player needs is in front, and then comes a cluster for every second.
//! So a file whose writer was killed plays up to its last whole cluster.
//! Its duration and the index for jumps are only there once it was [closed](Matroska::close).

use std::fs::File;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use jetkvm_desktop_video::Codec;
use shiguredo_mp4::Encode as _;
use shiguredo_mp4::bitstream::h264::{self, LengthSize};
use shiguredo_mp4::bitstream::h265;
use webm_iterable::matroska_spec::{Master, MatroskaSpec as Element};
use webm_iterable::{WebmWriter, WriteOptions};

use super::sound::{RATE, frames};

/// How much media the file gets at once, and so how much of it a crash can cost.
pub const PIECE: Duration = Duration::from_secs(1);

/// How late sound can still come, as a session without a word for so long has ended.
///
/// Silence fills only what is older.
pub const OVERDUE: Duration = Duration::from_secs(4);

/// How many bytes the file has in front of its tracks, whether or not it was closed.
pub const BEGINNING: usize = 256;

/// How many bytes the crate writes for the beginning of a segment without a size.
const SEGMENT: usize = 12;

/// How many frames a block of sound has, as players take one whole: a tenth of a second.
const BLOCK: usize = 4_800;

/// The number of the track with the pictures.
const VIDEO: u8 = 1;

/// What a file says of its video in front, which holds for all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Format {
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    /// The parameter sets, as a decoder reads them before the first picture.
    configuration: Vec<u8>,
}

impl Format {
    /// Reads it from a keyframe with its parameter sets in front, in Annex B format.
    pub fn read(codec: Codec, keyframe: &[u8]) -> eyre::Result<Self> {
        let length_size = LengthSize::FourBytes;
        let (visual, configuration) = match codec {
            Codec::H264 => {
                let config = h264::H264SampleEntryConfig { length_size };
                let entry = h264::build_avc1_box_from_annexb(keyframe, &config)?;
                (entry.visual, entry.avcc_box.encode_to_vec()?)
            }
            Codec::H265 => {
                let config = h265::H265SampleEntryConfig {
                    length_size,
                    avg_frame_rate: h265::H265SampleEntryConfig::AVG_FRAME_RATE_UNSPECIFIED,
                    constant_frame_rate: h265::H265ConstantFrameRate::Unknown,
                };
                let entry = h265::build_hev1_box_from_annexb(keyframe, &config)?;
                (entry.visual, entry.hvcc_box.encode_to_vec()?)
            }
        };
        // Matroska takes the same bytes as MP4, without the size and the name of the box.
        let configuration = configuration.get(8..).ok_or_eyre("no configuration")?;
        Ok(Self {
            codec,
            width: visual.width,
            height: visual.height,
            configuration: configuration.to_vec(),
        })
    }

    /// Whether pictures of the `other` format can go on in the same file.
    ///
    /// Each keyframe has its own parameter sets, so only the codec and the size have to stay.
    pub fn shows_like(&self, other: &Self) -> bool {
        (self.codec, self.width, self.height) == (other.codec, other.width, other.height)
    }
}

/// Which sound it is, by the number of its track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Computer = 2,
    Microphone = 3,
}

/// A track of sound, which goes on from one file to the next.
pub struct Track {
    source: Source,
    channels: usize,
    /// How many frames of it the file has.
    written: u64,
    /// The samples behind those.
    pending: Vec<i16>,
}

impl Track {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            channels: match source {
                Source::Computer => 2,
                Source::Microphone => 1,
            },
            written: 0,
            pending: Vec::new(),
        }
    }

    /// Returns how many frames there are so far.
    fn end(&self) -> u64 {
        self.written + (self.pending.len() / self.channels) as u64
    }

    /// Returns how many samples lie between its first pending one and the frame `until`.
    fn samples(&self, until: u64) -> usize {
        let frames = until.saturating_sub(self.written);
        usize::try_from(frames).map_or(usize::MAX, |frames| frames.saturating_mul(self.channels))
    }

    /// Adds silence up to the frame `until`, if it ends before that.
    fn fill(&mut self, until: u64) {
        let length = self.samples(until).max(self.pending.len());
        self.pending.resize(length, 0);
    }

    /// Takes the whole blocks there are up to the frame `until`, and the rest too if it is the `last` time.
    fn take(&mut self, until: u64, last: bool) -> Vec<Block> {
        let whole = self.channels * BLOCK;
        let mut length = self.samples(until).min(self.pending.len());
        if !last {
            length -= length % whole;
        }
        let taken: Vec<_> = self.pending.drain(..length).collect();
        let samples = taken.chunks(whole);
        samples
            .map(|samples| {
                let bytes: Vec<u8> = samples.iter().flat_map(|it| it.to_le_bytes()).collect();
                let time = Duration::from_micros(self.written * 1_000_000 / u64::from(RATE));
                self.written += (samples.len() / self.channels) as u64;
                Block {
                    time,
                    bytes: block(self.source as u8, true, &bytes),
                }
            })
            .collect()
    }
}

/// A part of a track.
struct Block {
    time: Duration,
    /// As the file has it, without the time within its cluster.
    bytes: Vec<u8>,
}

/// A keyframe, and where the cluster that begins with it is in the segment.
struct Keyframe {
    time: Duration,
    place: u64,
}

/// What only the end of the file tells.
struct Ending {
    duration: Duration,
    /// Where the index is in the segment.
    index: u64,
}

/// A file that is being written.
pub struct Matroska {
    file: File,
    /// Where the one segment of the file begins, from which places count.
    segment: u64,
    index: Vec<Keyframe>,
    /// The time that the next picture has at least.
    next_picture: Duration,
    sound: Vec<Track>,
    /// When the piece that is being collected began, and its pictures.
    begin: Duration,
    pictures: Vec<Block>,
}

impl Matroska {
    /// Begins a file with this `format`, in which the tracks of `sound` go on with what they still have.
    pub fn new(mut file: File, format: &Format, mut sound: Vec<Track>) -> eyre::Result<Self> {
        let mut tracks = vec![video_track(format)];
        for track in &mut sound {
            track.written = 0;
            tracks.push(sound_track(track));
        }
        file.write_all(&beginning(None)?)?;
        file.write_all(&encode(&Element::Tracks(Master::Full(tracks)))?)?;
        Ok(Self {
            file,
            segment: u64::try_from(header()?.len() + SEGMENT)?,
            index: Vec::new(),
            next_picture: Duration::ZERO,
            sound,
            begin: Duration::ZERO,
            pictures: Vec::new(),
        })
    }

    /// Adds a picture in Annex B format that arrived at this `time`.
    pub fn picture(&mut self, time: Duration, keyframe: bool, unit: &[u8]) -> eyre::Result<()> {
        // Two pictures that arrived together still follow on each other.
        let time = time.max(self.next_picture);
        self.next_picture = time + Duration::from_millis(1);
        self.advance(time)?;
        if keyframe {
            self.write_piece(time, false)?;
            let place = self.file.stream_position()? - self.segment;
            self.index.push(Keyframe { time, place });
        }
        // The same for both codecs.
        let unit = h265::annexb_to_length_prefixed(unit, LengthSize::FourBytes)?;
        let bytes = block(VIDEO, keyframe, &unit);
        self.pictures.push(Block { time, bytes });
        Ok(())
    }

    /// Adds `samples` of a track from its frame `at` on, which is not before its [end](Self::end).
    ///
    /// Silence goes where nothing was before that.
    pub fn sound(&mut self, source: Source, at: u64, samples: &[f32]) {
        if let Some(track) = self.sound.iter_mut().find(|track| track.source == source) {
            track.fill(at);
            let samples = samples.iter().map(|&sample| to_pcm(sample));
            track.pending.extend(samples);
        }
    }

    /// Returns how many frames a track has.
    pub fn end(&self, source: Source) -> u64 {
        let track = self.sound.iter().find(|track| track.source == source);
        track.map_or(0, Track::end)
    }

    /// Returns when the last sample ends.
    pub fn end_of_sound(&self) -> Duration {
        let end = self.sound.iter().map(Track::end).max();
        Duration::from_secs(end.unwrap_or(0)) / RATE
    }

    /// Writes every whole piece there is until `time`.
    pub fn advance(&mut self, time: Duration) -> eyre::Result<()> {
        while time >= self.begin + PIECE {
            self.write_piece(self.begin + PIECE, false)?;
        }
        Ok(())
    }

    /// Ends the file at `time`, with the duration and the index, and returns the sound, which still has what
    /// comes after that.
    pub fn close(mut self, time: Duration) -> eyre::Result<Vec<Track>> {
        self.advance(time)?;
        self.write_piece(time, true)?;
        let index = self.file.stream_position()? - self.segment;
        let points = self.index.iter().map(|keyframe| {
            Element::CuePoint(Master::Full(vec![
                Element::CueTime(milliseconds(keyframe.time)),
                Element::CueTrackPositions(Master::Full(vec![
                    Element::CueTrack(VIDEO.into()),
                    Element::CueClusterPosition(keyframe.place),
                ])),
            ]))
        });
        let points = Element::Cues(Master::Full(points.collect()));
        self.file.write_all(&encode(&points)?)?;
        self.file.seek(SeekFrom::Start(0))?;
        let ending = Ending {
            duration: time,
            index,
        };
        self.file.write_all(&beginning(Some(&ending))?)?;
        // Some disks tell only now that there was no room.
        self.file.sync_all()?;
        Ok(self.sound)
    }

    /// Writes what there is until `time`, when the next piece begins, or the file ends with the `last` one.
    ///
    /// Silence fills the tracks up to where no sound can come any more, so that a player does not search the
    /// file for the next one.
    fn write_piece(&mut self, time: Duration, last: bool) -> eyre::Result<()> {
        let late = if last { Duration::ZERO } else { OVERDUE };
        let mut blocks = std::mem::take(&mut self.pictures);
        for track in &mut self.sound {
            track.fill(frames(time.saturating_sub(late)));
            blocks.extend(track.take(frames(time), last));
        }
        let begin = milliseconds(std::mem::replace(&mut self.begin, time));
        if blocks.is_empty() {
            return Ok(());
        }
        blocks.sort_by_key(|block| block.time);
        let mut children = vec![Element::Timestamp(begin)];
        for Block { time, mut bytes } in blocks {
            // Sound can come after the piece in which it belongs, and then has a time before that.
            let after = milliseconds(time).cast_signed() - begin.cast_signed();
            if let Some(place) = bytes.get_mut(1..3) {
                place.copy_from_slice(&i16::try_from(after)?.to_be_bytes());
            }
            children.push(Element::SimpleBlock(bytes));
        }
        let cluster = Element::Cluster(Master::Full(children));
        self.file.write_all(&encode(&cluster)?)?;
        Ok(())
    }
}

/// Returns what says that the file is Matroska.
fn header() -> eyre::Result<Vec<u8>> {
    let mut writer = WebmWriter::new(Vec::new());
    writer.write(&Element::Ebml(Master::Full(vec![
        Element::DocType("matroska".into()),
        Element::DocTypeVersion(4),
        Element::DocTypeReadVersion(2),
    ])))?;
    Ok(writer.into_inner()?)
}

/// Returns all that is in front of the tracks, always of the same size, so that the `ending` can be written
/// over what was there without one.
fn beginning(ending: Option<&Ending>) -> eyre::Result<Vec<u8>> {
    let mut info = vec![
        Element::TimestampScale(1_000_000),
        Element::MuxingApp(crate::NAME.into()),
        Element::WritingApp(format!("{} {}", crate::NAME, crate::VERSION)),
    ];
    let header = header()?;
    let begin = header.len() + SEGMENT;
    let mut writer = WebmWriter::new(header);
    writer.write_advanced(
        &Element::Segment(Master::Start),
        WriteOptions::is_unknown_sized_element(),
    )?;
    // Where the three elements are that a player needs besides the pictures and the sound
    let (info_id, tracks_id, cues_id) = (0x1549_a966_u32, 0x1654_ae6b_u32, 0x1c53_bb6b_u32);
    let mut places = vec![(tracks_id, u64::try_from(BEGINNING - begin)?)];
    if let Some(Ending { duration, index }) = ending {
        info.push(Element::Duration(duration.as_secs_f64() * 1000.0));
        places.push((cues_id, *index));
    }
    let directory = |info: u64| {
        let places = std::iter::once((info_id, info)).chain(places.iter().copied());
        let places = places.map(|(id, place)| {
            Element::Seek(Master::Full(vec![
                Element::SeekID(id.to_be_bytes().into()),
                Element::SeekPosition(place),
            ]))
        });
        Element::SeekHead(Master::Full(places.collect()))
    };
    // The information follows on the directory itself, which is as long with any place below 256.
    let length = encode(&directory(u8::MAX.into()))?.len();
    writer.write(&directory(u64::try_from(length)?))?;
    writer.write(&Element::Info(Master::Full(info)))?;
    // An element without a meaning takes the rest, behind a name of one byte and a size of two.
    let rest = (BEGINNING - 3)
        .checked_sub(writer.get_ref().len())
        .ok_or_eyre("the beginning of the file has no room")?;
    let options = WriteOptions::set_size_byte_count(2);
    writer.write_advanced(&Element::RawTag(0xec, vec![0; rest]), options)?;
    Ok(writer.into_inner()?)
}

/// Returns the bytes of an `element` of the segment.
fn encode(element: &Element) -> eyre::Result<Vec<u8>> {
    // The crate writes it only within the segment.
    let mut writer = WebmWriter::new(Vec::new());
    writer.write_advanced(
        &Element::Segment(Master::Start),
        WriteOptions::is_unknown_sized_element(),
    )?;
    writer.write(element)?;
    Ok(writer.into_inner()?.split_off(SEGMENT))
}

/// Returns a block of the track with this number, whose time within its cluster is still missing.
fn block(track: u8, keyframe: bool, data: &[u8]) -> Vec<u8> {
    let flags = if keyframe { 0x80 } else { 0 };
    [&[track | 0x80, 0, 0, flags], data].concat()
}

/// Converts a sample in `-1.0..1.0` to 16 bits.
fn to_pcm(sample: f32) -> i16 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the cast keeps to i16's range, which a loud sound may leave"
    )]
    let pcm = (sample * 32_768.0).round() as i16;
    pcm
}

fn milliseconds(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

fn video_track(format: &Format) -> Element {
    let codec = match format.codec {
        Codec::H264 => "V_MPEG4/ISO/AVC",
        Codec::H265 => "V_MPEGH/ISO/HEVC",
    };
    Element::TrackEntry(Master::Full(vec![
        Element::TrackNumber(VIDEO.into()),
        Element::TrackUID(VIDEO.into()),
        Element::TrackType(1),
        Element::FlagLacing(0),
        Element::CodecID(codec.into()),
        Element::CodecPrivate(format.configuration.clone()),
        Element::Video(Master::Full(vec![
            Element::PixelWidth(format.width.into()),
            Element::PixelHeight(format.height.into()),
        ])),
    ]))
}

fn sound_track(track: &Track) -> Element {
    let number = track.source as u64;
    let name = match track.source {
        Source::Computer => "Computer",
        Source::Microphone => "Microphone",
    };
    Element::TrackEntry(Master::Full(vec![
        Element::TrackNumber(number),
        Element::TrackUID(number),
        Element::TrackType(2),
        Element::FlagLacing(0),
        Element::Name(name.into()),
        Element::CodecID("A_PCM/INT/LIT".into()),
        Element::Audio(Master::Full(vec![
            Element::SamplingFrequency(f64::from(RATE)),
            Element::Channels(track.channels as u64),
            Element::BitDepth(16),
        ])),
    ]))
}
