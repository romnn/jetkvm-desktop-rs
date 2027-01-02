//! Records pictures and sound that arrive at chosen times, and reads the files again.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::AtomicU64;

use googletest::prelude::*;
use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::session::VideoCodec;
use jetkvm_desktop_video::decode::VideoContext;
use jetkvm_desktop_video::{AccessUnit, Codec};
use tokio::task::block_in_place;
use webm_iterable::WebmIterator;
use webm_iterable::errors::TagIteratorError;
use webm_iterable::matroska_spec::{Master, MatroskaSpec as Element, SimpleBlock};

use super::sound::RATE;
use super::*;
use color_eyre::eyre::OptionExt as _;

/// An encoded picture with its parameter sets, and one that needs only that before it.
pub struct Clip {
    pub size: [u64; 2],
    pub sets: &'static [u8],
    pub keyframe: &'static [u8],
    pub next: &'static [u8],
}

/// A gray picture of 64 by 48, and one that follows on it, from x265.
pub const SMALL: Clip = Clip {
    size: [64, 48],
    sets: &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x92, 0x80, 0x90, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x20, 0x83, 0x16, 0x59, 0x2a, 0xe4, 0xc2, 0xf0, 0x16,
        0x80, 0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x1e, 0x04, 0x00, 0x00, 0x00, 0x01,
        0x44, 0x01, 0xc1, 0x73, 0xd0, 0x89,
    ],
    keyframe: &[
        0x00, 0x00, 0x00, 0x01, 0x28, 0x01, 0xac, 0x29, 0x80, 0x00, 0x8d, 0x36, 0x3c, 0x24, 0xbd,
        0x88,
    ],
    next: &[
        0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xd0, 0x09, 0x78, 0x43, 0x18, 0x53, 0x98, 0x9c,
    ],
};

/// A gray picture of 128 by 96, and one that follows on it, from x265.
pub const LARGE: Clip = Clip {
    size: [128, 96],
    sets: &[
        0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03,
        0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x3c, 0x92, 0x80, 0x90, 0x00, 0x00,
        0x00, 0x01, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x03, 0x00, 0x3c, 0xa0, 0x10, 0x20, 0x61, 0x65, 0x92, 0xa4, 0x93, 0x0b, 0xc0,
        0x5a, 0x02, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x78, 0x10, 0x00, 0x00,
        0x00, 0x01, 0x44, 0x01, 0xc1, 0x72, 0xb4, 0x22, 0x40,
    ],
    keyframe: &[
        0x00, 0x00, 0x00, 0x01, 0x28, 0x01, 0xac, 0x29, 0x80, 0x98, 0xa8, 0x9d, 0x8d, 0xc1, 0x81,
        0xdd, 0xe6, 0x5f, 0x78,
    ],
    next: &[
        0x00, 0x00, 0x00, 0x01, 0x02, 0x01, 0xd0, 0x09, 0x78, 0x43, 0x18, 0x53, 0x98, 0x9c,
    ],
};

/// A gray picture of 64 by 48 in H.264, and one that follows on it, from x264.
const H264: Clip = Clip {
    size: [64, 48],
    sets: &[
        0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x0a, 0xac, 0xb2, 0x08, 0xf6, 0x02, 0x20, 0x00,
        0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x0f, 0x01, 0xe2, 0x44, 0xc9, 0x00, 0x00, 0x00, 0x01,
        0x68, 0xeb, 0xc3, 0xcb, 0x22, 0xc0,
    ],
    keyframe: &[
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x08, 0xff, 0xfe, 0xf5, 0x27, 0xf9, 0xfe, 0x9e,
        0x2c, 0x2d, 0x6e, 0xcb, 0x38, 0xf0, 0x88, 0x0c, 0x9d, 0xc5, 0x5d, 0x7d, 0x37,
    ],
    next: &[
        0x00, 0x00, 0x00, 0x01, 0x41, 0x9a, 0x3b, 0x10, 0x8f, 0xfd, 0xe5, 0xa4,
    ],
};

impl Clip {
    /// Returns the keyframe with its parameter sets in front.
    pub fn start(&self) -> Vec<u8> {
        [self.sets, self.keyframe].concat()
    }
}

/// What a file has.
#[derive(Debug, Default)]
pub struct Movie {
    /// In milliseconds, if the file says so.
    pub duration: Option<f64>,
    /// The codec of the pictures, as Matroska names it.
    pub codec: String,
    pub size: [u64; 2],
    pub pictures: Vec<Picture>,
    /// The left side of the computer's sound.
    pub computer: Vec<f32>,
    pub microphone: Vec<f32>,
    /// The time of each keyframe in the index, with that of the cluster it leads to.
    pub index: Vec<[u64; 2]>,
    /// Where each cluster begins in the file, and where each block in them ends.
    clusters: Vec<usize>,
    ends: Vec<usize>,
    /// How many blocks there are, also the last one of a file that was cut off.
    blocks: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// In milliseconds.
    pub time: i64,
    pub is_keyframe: bool,
    /// As the file has it, each part of it behind its length.
    data: Vec<u8>,
}

impl Movie {
    pub fn open(path: &Path) -> eyre::Result<Self> {
        Self::read(&std::fs::read(path)?)
    }

    /// Reads a file, which may be cut off.
    ///
    /// Fails or panics when it has anything wrong before that, such as a track of sound with a gap or a step
    /// back, or something that is not where the file says.
    fn read(bytes: &[u8]) -> eyre::Result<Self> {
        let mut movie = Self::default();
        let mut elements = WebmIterator::new(Cursor::new(bytes), &[]);
        // The file names its parts by their place from the beginning of the segment on.
        let (mut segment, mut named, mut name) = (0, HashMap::new(), Vec::new());
        // The time of each cluster by its place
        let mut times = HashMap::new();
        let (mut place, mut begin, mut jump) = (0, 0, 0);
        let mut block_at = None;
        while let Some(element) = elements.next() {
            let element = match element {
                Err(TagIteratorError::UnexpectedEOF { .. }) => break,
                element => element?,
            };
            let offset = elements.last_emitted_tag_offset();
            // The end of an element has the place of its beginning.
            if block_at.is_some_and(|block| block < offset) {
                movie.ends.push(offset);
                block_at = None;
            }
            let is_named = |id: u32| {
                let place = named.get(id.to_be_bytes().as_slice());
                assert_that!(place, some(eq(&u64::try_from(offset - segment).unwrap())));
            };
            match element {
                Element::Segment(Master::Start) => segment = offset + SEGMENT,
                Element::SeekID(id) => name = id,
                Element::SeekPosition(place) => {
                    named.insert(std::mem::take(&mut name), place);
                }
                Element::Info(Master::Start) => is_named(0x1549_a966),
                Element::Tracks(Master::Start) => is_named(0x1654_ae6b),
                // A file without its end does not name it yet.
                Element::Cues(Master::Start) if movie.duration.is_some() => is_named(0x1c53_bb6b),
                Element::Duration(duration) => movie.duration = Some(duration),
                Element::CodecID(codec) if movie.codec.is_empty() => movie.codec = codec,
                Element::PixelWidth(width) => movie.size[0] = width,
                Element::PixelHeight(height) => movie.size[1] = height,
                Element::Cluster(Master::Start) => {
                    movie.clusters.push(offset);
                    place = u64::try_from(offset - segment)?;
                }
                Element::Timestamp(time) => {
                    begin = time;
                    times.insert(place, time);
                }
                Element::SimpleBlock(block) => {
                    block_at = Some(offset);
                    movie.take(&SimpleBlock::try_from(&block)?, begin)?;
                }
                Element::CueTime(time) => jump = time,
                Element::CueClusterPosition(place) => {
                    let found = times.get(&place);
                    let found = found.ok_or_else(|| eyre::eyre!("no cluster is at {place}"))?;
                    movie.index.push([jump, *found]);
                }
                _ => {}
            }
        }
        Ok(movie)
    }

    /// Returns when the pictures are, in milliseconds.
    fn times(&self) -> Vec<i64> {
        self.pictures.iter().map(|picture| picture.time).collect()
    }

    /// Returns the size of the picture that a decoder makes of each keyframe of the index, without any other.
    pub fn decode_index(&self) -> eyre::Result<Vec<[u64; 2]>> {
        let codec = match self.codec.as_str() {
            "V_MPEG4/ISO/AVC" => Codec::H264,
            _ => Codec::H265,
        };
        let decoded = self.index.iter().map(|&[time, _]| {
            let time = i64::try_from(time)?;
            let mut pictures = self.pictures.iter();
            let keyframe = pictures.find(|picture| picture.time == time && picture.is_keyframe);
            let mut rest = keyframe
                .ok_or_eyre("the index leads to no keyframe")?
                .data
                .as_slice();
            let mut data = Vec::new();
            while let Some((length, parts)) = rest.split_first_chunk() {
                let (part, others) = parts.split_at(usize::try_from(u32::from_be_bytes(*length))?);
                data.extend([&[0, 0, 0, 1], part].concat());
                rest = others;
            }
            let mut decoder = jetkvm_desktop_video::decode::Decoder::with_context(
                &VideoContext::software(),
                Arc::new(AtomicU64::new(0)),
            );
            decoder.decode(AccessUnit {
                codec,
                data: &data,
                after_loss: false,
                tag: 0,
            })?;
            let size = decoder.take_picture()?.ok_or_eyre("no picture")?.size();
            Ok([size.width.into(), size.height.into()])
        });
        decoded.collect()
    }

    /// Takes in a block of the cluster that begins then.
    fn take(&mut self, block: &SimpleBlock<'_>, begin: u64) -> eyre::Result<()> {
        self.blocks += 1;
        let time = i64::try_from(begin)? + i64::from(block.timestamp);
        let (track, channels) = match block.track {
            1 => {
                self.pictures.push(Picture {
                    time,
                    is_keyframe: block.keyframe,
                    data: block.raw_frame_data().to_vec(),
                });
                return Ok(());
            }
            2 => (&mut self.computer, 2),
            _ => (&mut self.microphone, 1),
        };
        let expected = i64::try_from(track.len() / 48)?;
        assert_that!(time, eq(expected), "sound in milliseconds");
        let (samples, _) = block.raw_frame_data().as_chunks();
        let one_side = samples.iter().step_by(channels);
        track.extend(one_side.map(|&sample| f32::from(i16::from_le_bytes(sample)) / 32_768.0));
        Ok(())
    }
}

/// How many bytes the element has that begins the segment.
const SEGMENT: usize = 12;

/// A recording in a folder of its own, of what arrives at times of choice.
struct Trial {
    recording: Recording,
    start: Instant,
    folder: tempfile::TempDir,
}

impl Trial {
    fn new(microphone: Option<u32>) -> eyre::Result<Self> {
        let folder = tempfile::tempdir()?;
        let files = Files::create(folder.path().join("demo.mkv"))?;
        Ok(Self {
            recording: Recording::new(files, microphone, Arc::default()),
            start: Instant::now(),
            folder,
        })
    }

    fn at(&self, milliseconds: u64) -> Instant {
        self.start + Duration::from_millis(milliseconds)
    }

    /// Lets a picture arrive, and the recording have it at once.
    fn picture(&mut self, milliseconds: u64, data: &[u8], keyframe: bool) -> eyre::Result<()> {
        let frame = frame(self.at(milliseconds), data, keyframe);
        self.recording.picture(&frame, Gap::None)
    }

    fn start(&mut self, clip: &Clip) -> eyre::Result<()> {
        self.picture(0, &clip.start(), true)
    }

    fn close(&mut self, milliseconds: u64) -> eyre::Result<Movie> {
        self.recording.finish(self.at(milliseconds))?;
        self.movie("demo.mkv")
    }

    fn movie(&self, name: &str) -> eyre::Result<Movie> {
        Movie::open(&self.folder.path().join(name))
    }
}

fn frame(arrived: Instant, data: &[u8], keyframe: bool) -> EncodedFrame {
    EncodedFrame {
        codec: VideoCodec::H265,
        data: data.into(),
        keyframe,
        after_loss: false,
        received: arrived,
        handed_over: arrived,
        delay: None,
        left_at: None,
        intake: None,
    }
}

/// The samples of a packet of [`tone`].
const PACKET: u64 = 160;

/// Returns the packet with this `number` of a tone in PCMU that rises from 200 Hz by 60 Hz a second, so that
/// no packet is like another, and that `arrived` then.
fn tone(number: u64, arrived: Instant) -> EncodedAudio {
    let mut levels = Vec::new();
    let codes: Vec<u8> = (0..=u8::MAX).collect();
    Decoder::new(AudioCodec::Pcmu).decode(&codes, &mut levels);
    let nearest = |sample: f64| {
        let distance = |code: &u8| (f64::from(levels[usize::from(*code)][0]) - sample).abs();
        let codes = codes.iter().copied();
        codes.min_by(|one, other| distance(one).total_cmp(&distance(other)))
    };
    let wave = |sample: u64| {
        let time = Duration::from_micros(sample * 125).as_secs_f64();
        0.5 * (std::f64::consts::TAU * (200.0 + 30.0 * time) * time).sin()
    };
    let samples = number * PACKET..(number + 1) * PACKET;
    EncodedAudio {
        codec: AudioCodec::Pcmu,
        data: samples.filter_map(|sample| nearest(wave(sample))).collect(),
        position: 1_000_000 + number * PACKET,
        contiguous: true,
        received: arrived,
    }
}

/// Returns how many frames the sound of `other` is late at most, from each tenth of a second of `one` in
/// `range` on, or `None` where it is another sound or more than 4.5 ms away.
fn shift(one: &[f32], other: &[f32], range: std::ops::Range<usize>) -> Option<usize> {
    let shifts = range.step_by(4_800).map(|at| {
        let part = one.get(at..at + 4_800)?;
        let is_same = |shift: &isize| {
            let other = at
                .checked_add_signed(*shift)
                .and_then(|at| other.get(at..at + 4_800));
            other.is_some_and(|other| {
                part.iter()
                    .zip(other)
                    .all(|(one, other)| (one - other).abs() < 0.1)
            })
        };
        (-216..=216_isize)
            .filter(is_same)
            .map(isize::unsigned_abs)
            .min()
    });
    shifts.collect::<Option<Vec<_>>>()?.into_iter().max()
}

/// The tone as it arrives evenly, for so many packets of 20 ms.
fn even_tone(packets: u64) -> eyre::Result<Vec<f32>> {
    let mut trial = Trial::new(None)?;
    trial.start(&SMALL)?;
    for number in 0..packets {
        let packet = tone(number, trial.at(number * 20));
        trial.recording.sound(&packet, number == 0)?;
    }
    Ok(trial.close(packets * 20)?.computer)
}

/// A network that stands still and then delivers all at once costs no sample, and moves none.
#[gtest]
fn a_burst_after_a_stall_is_whole_and_in_place() -> eyre::Result<()> {
    let even = even_tone(300)?;
    // It is the tone, and a packet more or less would show.
    expect_that!(shift(&even, &even, 0..280_000), some(eq(0)));
    expect_that!(shift(&even[960..], &even, 0..270_000), none());
    for stall in [150, 900, 3_500] {
        let mut trial = Trial::new(None)?;
        trial.start(&SMALL)?;
        for number in 0..300 {
            let sent = number * 20;
            let is_held = (1_000..1_000 + stall).contains(&sent);
            let arrived = trial.at(if is_held { 1_000 + stall } else { sent });
            trial.recording.sound(&tone(number, arrived), number == 0)?;
        }
        let uneven = trial.close(6_000)?.computer;
        expect_that!(uneven.len().abs_diff(even.len()), le(480), "{stall}");
        // What came late seems to be from a slow clock, which is followed by a thousandth at most.
        let most = usize::try_from(48 * stall / 1_000)? + 24;
        expect_that!(shift(&even, &uneven, 0..280_000), some(le(most)), "{stall}");
    }
    Ok(())
}

/// A packet that is lost is silence of its length, and what follows stays where it belongs.
#[gtest]
fn a_lost_packet_is_silence_of_its_length() -> eyre::Result<()> {
    let even = even_tone(100)?;
    let mut trial = Trial::new(None)?;
    trial.start(&SMALL)?;
    for number in (0..100).filter(|number| !(50..53).contains(number)) {
        let packet = tone(number, trial.at(number * 20));
        trial.recording.sound(&packet, number == 0)?;
    }
    let lossy = trial.close(2_000)?.computer;
    expect_that!(lossy.len(), eq(even.len()));
    let is_silent = |sample: &&f32| sample.abs() < 0.001;
    let longest = lossy[40_000..60_000]
        .split(|sample| !is_silent(&sample))
        .map(<[f32]>::len)
        .max();
    expect_that!(longest, some(all!(ge(60 * 48 - 10), le(60 * 48 + 10))));
    expect_that!(shift(&even, &lossy, 0..43_000), some(le(2)));
    expect_that!(shift(&even, &lossy, 52_000..90_000), some(le(2)));
    Ok(())
}

/// Silence that was not sent lasts as long as the sender's clock says, and a new session begins when it
/// arrives.
#[gtest]
fn a_pause_lasts_as_long_as_it_did() -> eyre::Result<()> {
    for (pause, follows) in [(500, true), (20_000, true), (2_000, false)] {
        let mut trial = Trial::new(None)?;
        trial.start(&SMALL)?;
        for number in 0..50 {
            let packet = tone(number, trial.at(number * 20));
            trial.recording.sound(&packet, number == 0)?;
        }
        for number in 50..100 {
            let position = if follows { pause / 20 } else { 77_777 };
            let packet = tone(number + position, trial.at(number * 20 + pause));
            trial.recording.sound(&packet, !follows && number == 50)?;
        }
        let sound = trial.close(2_000 + pause)?.computer;
        let heard: Vec<_> = (0..sound.len())
            .filter(|&at| sound[at].abs() > 0.1)
            .collect();
        let (before, after): (Vec<_>, Vec<_>) = heard.into_iter().partition(|&at| at < 60_000);
        let silence = after
            .first()
            .zip(before.last())
            .map(|(after, before)| after - before);
        let expected = usize::try_from(pause * 48)?;
        expect_that!(
            silence.map(|it| it.abs_diff(expected)),
            some(le(480)),
            "{pause} {follows}"
        );
    }
    Ok(())
}

/// A clock that is off by 0.09 % either way, which in these minutes adds up to what 100 ppm do in half an
/// hour, stays a few milliseconds away, and the sound goes on without a jump.
#[gtest]
fn another_clock_does_not_drift_away() -> eyre::Result<()> {
    for microseconds in [9_991, 10_009] {
        let mut stream = Stream::<1>::new(8_000, 0)?;
        let (mut next, mut furthest) = (0, 0);
        for part in 0..20_000 {
            let arrived = frames(Duration::from_micros(part * microseconds));
            let Placed { at, frames } = stream.take(&[[0.0]; 80], arrived, 0);
            assert_that!(at, eq(next));
            next = at + frames.len() as u64;
            furthest = furthest.max(at.abs_diff(arrived));
        }
        expect_that!(furthest, lt(48 * 15), "{microseconds}");
    }
    Ok(())
}

/// Nothing at all comes for longer than the time within a cluster reaches, as with a broken network and
/// without a microphone.
#[gtest]
fn the_file_goes_on_while_nothing_comes() -> eyre::Result<()> {
    let mut trial = Trial::new(None)?;
    trial.start(&SMALL)?;
    trial.recording.sound(&tone(0, trial.at(0)), true)?;
    trial.recording.advance(trial.at(40_000))?;
    let waiting = trial.movie("demo.mkv")?;
    expect_that!(waiting.computer.len() / 48, eq(36_000));

    trial
        .recording
        .sound(&tone(9_999, trial.at(41_000)), true)?;
    trial.picture(41_000, SMALL.next, false)?;
    let movie = trial.close(42_000)?;
    expect_that!(movie.computer.len() / 48, eq(42_000));
    let first = movie
        .computer
        .iter()
        .skip(4_800)
        .position(|sample| sample.abs() > 0.1);
    expect_that!(
        first.map(|at| (at + 4_800) / 48),
        some(all!(ge(41_000), le(41_010)))
    );
    expect_that!(movie.duration, some(near(42_000.0, 0.1)));
    expect_that!(
        movie.pictures.last().map(|picture| picture.time),
        some(eq(41_000))
    );
    Ok(())
}

/// Parameter sets that come on their own are no picture, and the file begins with the keyframe that needs
/// them.
#[gtest]
fn parameter_sets_can_come_apart_from_the_keyframe() -> eyre::Result<()> {
    let mut trial = Trial::new(None)?;
    trial.picture(0, SMALL.next, false)?;
    trial.picture(10, SMALL.sets, false)?;
    trial.picture(20, SMALL.keyframe, true)?;
    trial.picture(40, SMALL.next, false)?;
    // Another size, whose sets come the same way.
    trial.picture(60, LARGE.sets, false)?;
    trial.picture(80, LARGE.keyframe, true)?;
    let movie = trial.close(100)?;
    expect_that!(movie.size, eq(SMALL.size));
    expect_that!(movie.times(), eq(&[0, 20]));
    expect_that!(movie.decode_index()?, eq(&[SMALL.size]));
    let next = trial.movie("demo-2.mkv")?;
    expect_that!(next.size, eq(LARGE.size));
    expect_that!(next.times(), eq(&[0]));
    expect_that!(next.decode_index()?, eq(&[LARGE.size]));
    Ok(())
}

/// Another size goes on in another file, where the sound goes on from the sample at which it stopped, and a
/// name that is taken is left alone.
#[gtest]
fn another_size_goes_on_in_a_file_of_its_own() -> eyre::Result<()> {
    let even = even_tone(200)?;
    let mut trial = Trial::new(None)?;
    let taken = trial.folder.path().join("demo-2.mkv");
    std::fs::write(&taken, "somebody else's")?;
    trial.start(&SMALL)?;
    for number in 0..200 {
        if number == 100 {
            // Its first packet came long before its last one.
            let mut keyframe = frame(trial.at(1_700), &LARGE.start(), true);
            keyframe.handed_over = trial.at(2_000);
            trial.recording.picture(&keyframe, Gap::None)?;
        }
        // The sound comes a little late.
        let packet = tone(number, trial.at(number * 20 + 5));
        trial.recording.sound(&packet, number == 0)?;
    }
    let first = trial.close(4_000)?;
    expect_that!(std::fs::read_to_string(&taken)?, eq("somebody else's"));
    let next = trial.movie("demo-3.mkv")?;
    expect_that!(next.times(), eq(&[0]));
    expect_that!(first.computer.len(), eq(96_000));
    let both = [first.computer, next.computer].concat();
    expect_that!(shift(&even, &both[240..], 0..185_000), some(le(2)));
    Ok(())
}

/// Another codec of the same size goes on in a file of its own too, and both files say what they have.
#[gtest]
fn another_codec_goes_on_in_a_file_of_its_own() -> eyre::Result<()> {
    let mut trial = Trial::new(None)?;
    trial.start(&SMALL)?;
    for (time, data, is_keyframe) in [
        (1_000, H264.start(), true),
        (1_020, H264.next.into(), false),
    ] {
        let mut picture = frame(trial.at(time), &data, is_keyframe);
        picture.codec = VideoCodec::H264;
        trial.recording.picture(&picture, Gap::None)?;
    }
    let first = trial.close(2_000)?;
    expect_that!(first.codec, eq("V_MPEGH/ISO/HEVC"));
    expect_that!(first.duration, some(eq(1_000.0)));
    let next = trial.movie("demo-2.mkv")?;
    expect_that!(next.codec, eq("V_MPEG4/ISO/AVC"));
    expect_that!(next.size, eq(H264.size));
    expect_that!(next.pictures.len(), eq(2));
    expect_that!(next.decode_index()?, eq(&[H264.size]));
    Ok(())
}

/// After a picture is missing, the file goes on with the next keyframe.
#[gtest]
fn a_missing_picture_leaves_no_broken_ones() -> eyre::Result<()> {
    let mut trial = Trial::new(None)?;
    trial.start(&SMALL)?;
    let missed = frame(trial.at(20), SMALL.next, false);
    trial.recording.picture(&missed, Gap::Loss)?;
    trial.picture(40, SMALL.next, false)?;
    trial.picture(60, SMALL.keyframe, true)?;
    trial.picture(80, SMALL.next, false)?;
    let movie = trial.close(100)?;
    expect_that!(movie.times(), eq(&[0, 60, 80]));
    expect_that!(movie.decode_index()?, eq(&[SMALL.size; 2]));
    Ok(())
}

/// The codes of silence and of the loudest sample in PCMU
const SILENCE: u8 = 0xff;
const LOUDEST: u8 = 0x80;

fn pcmu(data: Vec<u8>, position: u64, arrived: Instant) -> EncodedAudio {
    EncodedAudio {
        codec: AudioCodec::Pcmu,
        data: data.into(),
        position,
        contiguous: true,
        received: arrived,
    }
}

/// Returns how loud this part of a track is.
fn loudness(sound: &[f32]) -> f32 {
    sound.iter().map(|sample| sample.abs()).fold(0.0, f32::max)
}

impl Trial {
    /// Begins with a tenth of a second of silence in both tracks, whose very last sample is loud.
    ///
    /// The microphone's ends with a part of what its resampler takes at once.
    fn click(&mut self) -> eyre::Result<()> {
        self.start(&SMALL)?;
        for number in 0..5 {
            let mut data = vec![SILENCE; 160];
            if number == 4 {
                data[159] = LOUDEST;
            }
            let packet = pcmu(data, number * PACKET, self.at(number * 20));
            self.recording.sound(&packet, number == 0)?;
        }
        let mut voice = vec![[0.0]; 4_410];
        voice[4_409] = [1.0];
        for (number, part) in voice.chunks(256).enumerate() {
            let recorded = self.at(0) + microphone::length(number * 256, 44_100);
            self.recording.voice(recorded, part)?;
        }
        Ok(())
    }
}

/// The last sample before each edge is in the file, where it belongs, and nothing of it comes later.
#[gtest]
fn no_sound_is_lost_at_an_edge() -> eyre::Result<()> {
    /// What comes after the sample.
    #[derive(Debug, Clone, Copy)]
    enum Edge {
        End,
        Session,
        Codec,
        /// So many milliseconds without sound.
        Pause(u64),
    }
    for edge in [
        Edge::End,
        Edge::Session,
        Edge::Codec,
        Edge::Pause(20),
        Edge::Pause(700),
        Edge::Pause(9_000),
    ] {
        let mut trial = Trial::new(Some(44_100))?;
        trial.click()?;
        let after = match edge {
            Edge::End => None,
            Edge::Session => Some((100, pcmu(vec![SILENCE; 160], 0, trial.at(100)), true)),
            Edge::Codec => {
                let mut packet = pcmu(Vec::new(), 5 * PACKET, trial.at(100));
                packet.codec = AudioCodec::Opus;
                Some((100, packet, false))
            }
            Edge::Pause(pause) => {
                let position = 5 * PACKET + pause * 8;
                let packet = pcmu(vec![SILENCE; 160], position, trial.at(100 + pause));
                Some((100 + pause, packet, false))
            }
        };
        let end = after.as_ref().map_or(100, |(time, ..)| time + 20);
        if let Some((time, packet, begins)) = after {
            trial.recording.sound(&packet, begins)?;
            let recorded = trial.at(time);
            trial.recording.voice(recorded, &[[0.0]; 256])?;
        }
        let movie = trial.close(end)?;
        for sound in [movie.computer, movie.microphone] {
            expect_that!(sound.len(), ge(4_800), "{edge:?}");
            expect_that!(loudness(&sound[4_775..4_800]), gt(0.5), "{edge:?}");
            expect_that!(loudness(&sound[0..4_700]), lt(0.1), "{edge:?}");
            expect_that!(loudness(&sound[4_800..]), lt(0.5), "{edge:?}");
        }
    }
    Ok(())
}

/// The last sample before a change of the size stays in its file, also when no sound follows, and the next
/// file begins without it.
#[gtest]
fn a_cut_takes_no_sound_along() -> eyre::Result<()> {
    for cut in [101, 1_000, 9_000] {
        let mut trial = Trial::new(Some(44_100))?;
        trial.click()?;
        trial.picture(cut, &LARGE.start(), true)?;
        let first = trial.close(cut + 1_000)?;
        for sound in [first.computer, first.microphone] {
            expect_that!(sound.len() as u64, eq(cut * 48));
            expect_that!(loudness(&sound[4_775..4_800]), gt(0.5), "{cut}");
        }
        let next = trial.movie("demo-2.mkv")?;
        for sound in [next.computer, next.microphone] {
            expect_that!(sound.len(), eq(48_000));
            expect_that!(loudness(&sound), eq(0.0), "{cut}");
        }
    }
    Ok(())
}

/// The index has every keyframe, also as many as come in an hour from a sender that sends one a second.
#[gtest]
fn the_index_is_complete() -> eyre::Result<()> {
    let mut trial = Trial::new(None)?;
    for number in 0..3_600 {
        trial.picture(number * 10, &SMALL.start(), true)?;
    }
    let movie = trial.close(36_000)?;
    expect_that!(movie.pictures.len(), eq(3_600));
    let expected: Vec<_> = (0..3_600).map(|number| [number * 10; 2]).collect();
    expect_that!(movie.index, eq(&expected));
    Ok(())
}

/// Wherever the writer is stopped, the file has exactly what was written before.
#[gtest]
fn a_file_without_its_end_plays() -> eyre::Result<()> {
    let mut trial = Trial::new(Some(RATE))?;
    let path = trial.folder.path().join("demo.mkv");
    trial.start(&SMALL)?;
    let mut lengths = Vec::new();
    for number in 1..250_u64 {
        trial
            .recording
            .sound(&tone(number, trial.at(number * 20)), number == 1)?;
        trial.picture(number * 20, SMALL.next, false)?;
        lengths.push(usize::try_from(path.metadata()?.len())?);
    }
    lengths.dedup();
    let beginning = std::fs::read(&path)?[..matroska::BEGINNING].to_vec();
    let whole = trial.close(5_000)?;
    expect_that!(whole.pictures.len(), eq(250));
    expect_that!(whole.microphone.len(), eq(whole.computer.len()));
    expect_that!(whole.ends.len(), eq(whole.blocks));

    // The index is there, and the beginning does not say so yet.
    let mut unfinished = std::fs::read(&path)?;
    unfinished[..matroska::BEGINNING].copy_from_slice(&beginning);
    // It grew by whole clusters.
    expect_that!(lengths.len(), ge(4));
    for length in &lengths {
        expect_that!(whole.clusters, contains(eq(length)));
    }
    // A disk can lose the end of one, anywhere.
    let within = whole
        .clusters
        .iter()
        .flat_map(|at| [at + 1, at + 9, at + 5_000]);
    let all = unfinished.len();
    for length in lengths.into_iter().chain(within).chain([all]) {
        let movie = Movie::read(&unfinished[..length])?;
        let blocks = whole.ends.partition_point(|end| *end <= length);
        expect_that!(movie.blocks, eq(blocks), "{length} of {all} bytes");
        expect_that!(movie.size, eq(SMALL.size));
        expect_that!(movie.duration, none());
        expect_that!(whole.pictures.starts_with(&movie.pictures), eq(true));
        expect_that!(whole.computer.starts_with(&movie.computer), eq(true));
        expect_that!(whole.microphone.starts_with(&movie.microphone), eq(true));
    }
    Ok(())
}

/// A keyframe is asked for while the session has sent none, and some time after the last one, whoever asked for
/// that.
///
/// OS Services is asked much sooner than a JetKVM, which would stop the picture for it.
#[gtest]
fn keyframes_are_asked_for_when_the_last_one_is_old() {
    for (kind, pause) in [(Kind::Computer, 5), (Kind::JetKvm, 60)] {
        let start = Instant::now();
        let mut keyframes = Keyframes::default();
        let mut are_due = |seconds: u64, keyframe, follows| {
            let arrived = start + Duration::from_secs(seconds);
            keyframes.are_due(&frame(arrived, &[], keyframe), kind, follows)
        };
        expect_that!(are_due(0, false, false), eq(true));
        expect_that!(are_due(1, false, true), eq(false));
        // That one got lost.
        expect_that!(are_due(2, false, true), eq(true));
        expect_that!(are_due(3, true, true), eq(false));
        // One that nobody here asked for
        expect_that!(are_due(4, true, true), eq(false));
        expect_that!(are_due(3 + pause, false, true), eq(false));
        expect_that!(are_due(4 + pause, false, true), eq(true));
        // The next session has sent none yet, also when the last one was asked just now.
        expect_that!(are_due(5 + pause, false, false), eq(true));
        // One that begins with a keyframe
        expect_that!(are_due(6 + pause, true, false), eq(false));
        expect_that!(are_due(7 + pause, false, true), eq(false));
    }
}

impl Trial {
    /// Returns a feed whose queue has room for so many items, with the queue and the news.
    fn feed(&self, room: usize) -> (Feed, Receiver<Item>, Receiver<News>) {
        let (items, queue) = crossbeam_channel::bounded(room);
        let (tell, news) = crossbeam_channel::unbounded();
        let feed = Feed {
            items,
            lost: Arc::clone(&self.recording.lost),
            progress: Mutex::default(),
            tell: Arc::new(move |news| tell.send(news).unwrap_or_default()),
        };
        (feed, queue, news)
    }

    /// Takes in the pictures that wait in the `queue`.
    fn drain(&mut self, queue: &Receiver<Item>) -> eyre::Result<()> {
        queue.try_iter().try_for_each(|item| match item {
            Item::Picture { frame, gap } => self.recording.picture(&frame, gap),
            _ => Ok(()),
        })
    }
}

/// What finds no room in the queue is lost to the recording alone: whoever hands it over goes on, no keyframe
/// is asked for, and the file goes on with the next one.
#[gtest]
fn a_full_queue_costs_only_the_recording() -> eyre::Result<()> {
    let mut trial = Trial::new(None)?;
    let (feed, queue, news) = trial.feed(3);
    let lost = || feed.lost.load(Ordering::Relaxed);
    let hand_over = |trial: &Trial, number: u64, data: &[u8], keyframe| {
        let frame = frame(trial.at(number * 20), data, keyframe);
        feed.picture(&frame, Kind::Computer, number > 0, number > 0);
    };
    hand_over(&trial, 0, &SMALL.start(), true);
    feed.sound(&tone(0, trial.at(0)), false);
    for number in 1..10 {
        hand_over(&trial, number, SMALL.next, false);
        feed.sound(&tone(number, trial.at(number * 20)), true);
    }
    expect_that!(lost(), eq(17));
    trial.drain(&queue)?;
    hand_over(&trial, 10, SMALL.next, false);
    trial.drain(&queue)?;
    // The session is the same, so the next keyframe needs no new parameter sets.
    hand_over(&trial, 11, SMALL.keyframe, true);
    hand_over(&trial, 12, SMALL.next, false);
    trial.drain(&queue)?;
    expect_that!(lost(), eq(0));
    // A loss that no picture follows is reported at the end.
    for number in 13..17 {
        feed.sound(&tone(number, trial.at(number * 20)), true);
    }
    expect_that!(lost(), eq(1));
    expect_that!(trial.close(300)?.times(), eq(&[0, 20, 220, 240]));
    expect_that!(lost(), eq(0));
    expect_that!(news.try_iter().count(), eq(0));
    Ok(())
}

/// The parameter sets of a session are never used for the next one, also when its first picture, or its first
/// packet of sound, finds no room.
#[gtest]
fn a_session_begins_anew_also_with_a_full_queue() -> eyre::Result<()> {
    let mut trial = Trial::new(None)?;
    let (feed, queue, _news) = trial.feed(1);
    feed.picture(
        &frame(trial.at(0), &SMALL.start(), true),
        Kind::Computer,
        true,
        false,
    );
    // The next session, whose first ones are lost.
    feed.picture(
        &frame(trial.at(20), SMALL.sets, false),
        Kind::Computer,
        true,
        false,
    );
    feed.sound(&tone(0, trial.at(20)), false);
    trial.drain(&queue)?;
    feed.sound(&tone(1, trial.at(30)), true);
    let item = queue.try_recv()?;
    expect_that!(matches!(item, Item::Sound { begins: true, .. }), eq(true));
    for (time, data, is_keyframe) in [
        (40, SMALL.keyframe.to_vec(), true),
        (60, SMALL.start(), true),
        (80, SMALL.next.to_vec(), false),
    ] {
        feed.picture(
            &frame(trial.at(time), &data, is_keyframe),
            Kind::Computer,
            true,
            true,
        );
        trial.drain(&queue)?;
    }
    expect_that!(trial.close(100)?.times(), eq(&[0, 60, 80]));
    Ok(())
}

/// How long a busy computer may take for what has to happen.
const LIMIT: Duration = Duration::from_secs(60);

/// Stands in for a microphone of this computer, until it is dropped.
struct Microphone;

impl Input for Microphone {
    fn start(&self) -> eyre::Result<()> {
        Ok(())
    }
}

/// How long ago a [`voice`] began.
const AGO: Duration = Duration::from_secs(1);

/// Opens a [`Microphone`] that gives a tenth of a second at once, recorded [`AGO`], and then whatever comes into the sink that
/// `sinks` gets.
fn voice(sinks: Sender<Sink>) -> impl FnOnce(Sink) -> eyre::Result<Opened<Microphone>> {
    move |mut sink| {
        sink.write(RATE, Some(AGO), std::iter::repeat_n(0.5, 4_800));
        sinks.send(sink).ok();
        Ok(Opened {
            input: Microphone,
            name: "Test".into(),
            rate: RATE,
        })
    }
}

/// A microphone that is unplugged ends the recording with a file that is whole and has all it gave before.
#[gtest]
#[tokio::test(flavor = "multi_thread")]
async fn an_unplugged_microphone_ends_the_recording() -> eyre::Result<()> {
    let (items, heard) = crossbeam_channel::unbounded();
    let (sinks, sink) = crossbeam_channel::bounded(1);
    let rate = block_in_place(|| listen(voice(sinks), &Handle::current(), items))?;
    let (items, queue) = crossbeam_channel::unbounded();
    let mut samples = 0;
    while samples < 4_800 {
        let item = block_in_place(|| heard.recv_timeout(LIMIT))?;
        let Item::Voice {
            recorded,
            samples: part,
        } = &item
        else {
            eyre::bail!("the microphone failed early");
        };
        if samples == 0 {
            items.send(Item::Picture {
                frame: frame(*recorded, &SMALL.start(), true),
                gap: Gap::Session,
            })?;
        }
        samples += part.len();
        items.send(item)?;
    }
    // All of it has arrived, and the sink outlives the failure.
    let sink = sink.recv_timeout(LIMIT)?;
    sink.signs.fail("it was unplugged");
    items.send(block_in_place(|| heard.recv_timeout(LIMIT))?)?;

    let folder = tempfile::tempdir()?;
    let path = folder.path().join("demo.mkv");
    let recording = Recording::new(Files::create(path.clone())?, Some(rate), Arc::default());
    let ended = recording.write(&queue).map_err(|err| format!("{err:#}"));
    expect_that!(ended, err(contains_substring("it was unplugged")));
    let movie = Movie::open(&path)?;
    expect_that!(movie.duration, some(ge(1_000.0)));
    expect_that!(movie.index, eq(&[[0, 0]]));
    // Past the ringing of the filter at both edges
    expect_that!(movie.microphone[100..4_700], each(near(0.5, 0.01)));
    expect_that!(movie.microphone[4_900..48_000], each(near(0.0, 0.01)));
    Ok(())
}

/// The end of the app waits no longer than it has to for a disk that takes nothing, here with a full queue, and
/// the thread ends by itself once it can.
#[gtest]
#[tokio::test(flavor = "multi_thread")]
async fn a_writer_that_hangs_does_not_hold_up_the_end() -> eyre::Result<()> {
    let folder = tempfile::tempdir()?;
    let files = Files::create(folder.path().join("demo.mkv"))?;
    let (sinks, sink) = crossbeam_channel::bounded(1);
    let (held, is_held) = crossbeam_channel::bounded(1);
    let (release, released) = crossbeam_channel::bounded::<()>(0);
    // The thread of the writer is the one that says that it broke off, so that is where it can be held.
    let tell = move |news| {
        if let News::BrokeOff = news {
            held.send(()).ok();
            released.recv().ok();
        }
    };
    let runtime = Handle::current();
    let recorder = block_in_place(|| Recorder::with(files, Some(voice(sinks)), &runtime, tell))?;
    let sink = sink.recv_timeout(LIMIT)?;
    sink.signs.fail("it was unplugged");
    block_in_place(|| is_held.recv_timeout(LIMIT))?;

    let feed = recorder.feed();
    let now = Instant::now();
    while feed.lost.load(Ordering::Relaxed) == 0 {
        feed.picture(&frame(now, SMALL.next, false), Kind::Computer, true, true);
    }
    let ended = block_in_place(|| recorder.finish(Duration::from_millis(1)));
    let ended = ended.map_err(|err| err.to_string());
    expect_that!(ended, err(contains_substring("too slow")));

    // ast-grep-ignore: no-explicit-drop
    drop(release);
    // The queue, which is still full, goes with the thread.
    let is_gone = block_in_place(|| {
        let sent = feed.items.send_timeout(Item::End, LIMIT);
        matches!(sent, Err(SendTimeoutError::Disconnected(_)))
    });
    expect_that!(is_gone, eq(true));
    Ok(())
}

/// A file that exists stays as it is, and a recording that never had a picture leaves none, also where the
/// microphone cannot be opened.
#[gtest]
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_left_of_a_recording_without_a_picture() -> eyre::Result<()> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("demo.mkv");
    let runtime = Handle::current();
    let start = || {
        let (path, microphone) = (path.clone(), None);
        Recorder::start(Options { path, microphone }, &runtime, |_| ())
    };
    let recorder = start()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = path.metadata()?.permissions().mode();
        expect_that!(mode & 0o777, eq(0o600));
    }
    expect_that!(start().is_err(), eq(true));
    block_in_place(|| recorder.finish(LIMIT))?;
    expect_that!(path.exists(), eq(false));

    let none = |_| -> eyre::Result<Opened<Microphone>> { eyre::bail!("no microphone is there") };
    let files = Files::create(path.clone())?;
    let refused = block_in_place(|| Recorder::with(files, Some(none), &runtime, |_| ()));
    expect_that!(refused.is_err(), eq(true));
    expect_that!(path.exists(), eq(false));

    // Somebody took the empty one away and put another one there.
    let recorder = start()?;
    std::fs::remove_file(&path)?;
    std::fs::write(&path, "somebody else's")?;
    block_in_place(|| recorder.finish(LIMIT))?;
    expect_that!(start().is_err(), eq(true));
    expect_that!(std::fs::read_to_string(&path)?, eq("somebody else's"));
    Ok(())
}
