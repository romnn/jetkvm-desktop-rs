//! Records pictures and sound that arrive at chosen times, and reads the files again.

use std::collections::HashMap;
use std::io::Cursor;

use googletest::prelude::*;
use jetkvm_desktop_client::session::VideoCodec;
use tokio::task::block_in_place;
use webm_iterable::WebmIterator;
use webm_iterable::matroska_spec::{Master, MatroskaSpec as Element, SimpleBlock};

use super::sound::RATE;
use super::*;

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// In milliseconds.
    pub time: i64,
    pub is_keyframe: bool,
}

impl Movie {
    pub fn open(path: &Path) -> eyre::Result<Self> {
        Self::read(&std::fs::read(path)?)
    }

    /// Reads a file, whose last cluster may be cut off.
    ///
    /// Fails or panics when a track of sound has a gap or a step back, or when something is not where the file
    /// says.
    fn read(bytes: &[u8]) -> eyre::Result<Self> {
        let mut movie = Self::default();
        let mut elements = WebmIterator::new(Cursor::new(bytes), &[]);
        // Places count from the beginning of the segment, and the index belongs where the file says.
        let (mut segment, mut index) = (0, None);
        // Where each cluster is, and its time
        let mut clusters = HashMap::new();
        let (mut cluster, mut begin, mut jump) = (0, 0, 0);
        while let Some(element) = elements.next() {
            // The cluster that was being written
            let Ok(element) = element else { break };
            let offset = u64::try_from(elements.last_emitted_tag_offset())?;
            match element {
                Element::Segment(Master::Start) => segment = offset + SEGMENT,
                Element::SeekPosition(place) => index = Some(place),
                Element::Duration(duration) => movie.duration = Some(duration),
                Element::CodecID(codec) if movie.codec.is_empty() => movie.codec = codec,
                Element::PixelWidth(width) => movie.size[0] = width,
                Element::PixelHeight(height) => movie.size[1] = height,
                Element::Cluster(Master::Start) => cluster = offset - segment,
                Element::Timestamp(time) => {
                    begin = time;
                    clusters.insert(cluster, time);
                }
                Element::SimpleBlock(block) => {
                    movie.take(&SimpleBlock::try_from(&block)?, begin)?;
                }
                Element::Cues(Master::Start) if index.is_some() => {
                    assert_that!(index, some(eq(offset - segment)));
                }
                Element::CueTime(time) => jump = time,
                Element::CueClusterPosition(place) => {
                    let found = clusters.get(&place);
                    let found = found.ok_or_else(|| eyre::eyre!("no cluster is at {place}"))?;
                    movie.index.push([jump, *found]);
                }
                _ => {}
            }
        }
        Ok(movie)
    }

    /// Takes in a block of the cluster that begins then.
    fn take(&mut self, block: &SimpleBlock<'_>, begin: u64) -> eyre::Result<()> {
        let time = i64::try_from(begin)? + i64::from(block.timestamp);
        let (track, channels) = match block.track {
            1 => {
                let is_keyframe = block.keyframe;
                self.pictures.push(Picture { time, is_keyframe });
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
const SEGMENT: u64 = 12;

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
            recording: Recording::new(files, microphone),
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
        self.recording.picture(&frame, true)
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

/// Returns the packet with this `number` of a tone in PCMU that rises from 200 Hz by 20 Hz a second, so that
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
        0.5 * (std::f64::consts::TAU * (200.0 + 10.0 * time) * time).sin()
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
        trial.recording.sound(&packet, number > 0)?;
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
            trial.recording.sound(&tone(number, arrived), number > 0)?;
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
        trial.recording.sound(&packet, number > 0)?;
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
            trial.recording.sound(&packet, number > 0)?;
        }
        for number in 50..100 {
            let position = if follows { pause / 20 } else { 77_777 };
            let packet = tone(number + position, trial.at(number * 20 + pause));
            trial.recording.sound(&packet, follows || number > 50)?;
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
    trial.recording.sound(&tone(0, trial.at(0)), false)?;
    trial.recording.advance(trial.at(40_000))?;
    let waiting = trial.movie("demo.mkv")?;
    expect_that!(waiting.computer.len() / 48, eq(36_000));

    trial
        .recording
        .sound(&tone(9_999, trial.at(41_000)), false)?;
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
    let picture = |time, is_keyframe| Picture { time, is_keyframe };
    expect_that!(movie.size, eq(SMALL.size));
    expect_that!(movie.pictures, eq(&[picture(0, true), picture(20, false)]));
    let next = trial.movie("demo-2.mkv")?;
    expect_that!(next.size, eq(LARGE.size));
    expect_that!(next.pictures, eq(&[picture(0, true)]));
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
            trial.recording.picture(&keyframe, true)?;
        }
        // The sound comes a little late.
        let packet = tone(number, trial.at(number * 20 + 5));
        trial.recording.sound(&packet, number > 0)?;
    }
    let first = trial.close(4_000)?;
    expect_that!(std::fs::read_to_string(&taken)?, eq("somebody else's"));
    let next = trial.movie("demo-3.mkv")?;
    expect_that!(
        next.pictures.first().map(|picture| picture.time),
        some(eq(0))
    );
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
        trial.recording.picture(&picture, true)?;
    }
    let first = trial.close(2_000)?;
    expect_that!(first.codec, eq("V_MPEGH/ISO/HEVC"));
    expect_that!(first.duration, some(eq(1_000.0)));
    let next = trial.movie("demo-2.mkv")?;
    expect_that!(next.codec, eq("V_MPEG4/ISO/AVC"));
    expect_that!(next.size, eq(H264.size));
    expect_that!(next.pictures.len(), eq(2));
    Ok(())
}

/// After a picture is missing, the file goes on with the next keyframe.
#[gtest]
fn a_missing_picture_leaves_no_broken_ones() -> eyre::Result<()> {
    let mut trial = Trial::new(None)?;
    trial.start(&SMALL)?;
    let missed = frame(trial.at(20), SMALL.next, false);
    trial.recording.picture(&missed, false)?;
    trial.picture(40, SMALL.next, false)?;
    trial.picture(60, SMALL.keyframe, true)?;
    trial.picture(80, SMALL.next, false)?;
    let times = trial
        .close(100)?
        .pictures
        .into_iter()
        .map(|picture| picture.time);
    expect_that!(times.collect::<Vec<_>>(), eq(&[0, 60, 80]));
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

/// Wherever the writer is stopped, the file has all that was written before.
#[gtest]
fn a_file_without_its_end_plays() -> eyre::Result<()> {
    let mut trial = Trial::new(Some(RATE))?;
    let path = trial.folder.path().join("demo.mkv");
    trial.start(&SMALL)?;
    let mut states = Vec::new();
    for number in 1..500_u64 {
        trial
            .recording
            .sound(&tone(number, trial.at(number * 20)), number > 1)?;
        trial.picture(number * 20, SMALL.next, false)?;
        states.push(std::fs::read(&path)?);
    }
    // It grows once a second.
    states.dedup();
    let unfinished = states.last().cloned().unwrap_or_default();
    let whole = trial.close(10_000)?;
    let finished = std::fs::read(&path)?;
    // The index is there, and the beginning does not say so yet.
    let (beginning, _) = unfinished.split_at(matroska::BEGINNING);
    let (_, rest) = finished.split_at(matroska::BEGINNING);
    states.push([beginning, rest].concat());
    // Anywhere within the last clusters
    states.extend((1..200).map(|cut| unfinished[..unfinished.len() - cut * 97].to_vec()));

    for state in states {
        let movie = Movie::read(&state)?;
        expect_that!(movie.size, eq(SMALL.size));
        expect_that!(movie.duration, none());
        expect_that!(whole.pictures.starts_with(&movie.pictures), eq(true));
        expect_that!(whole.computer.starts_with(&movie.computer), eq(true));
    }
    expect_that!(Movie::read(&unfinished)?.pictures.len(), ge(400));
    expect_that!(whole.pictures.len(), eq(500));
    expect_that!(whole.microphone.len(), eq(480_000));
    Ok(())
}

/// A keyframe is asked for while the session has sent none, and a minute after the last one, whoever asked
/// for that.
#[gtest]
fn keyframes_are_asked_for_once_a_minute() {
    let start = Instant::now();
    let mut keyframes = Keyframes::default();
    let mut are_due = |seconds: u64, keyframe, follows| {
        let arrived = start + Duration::from_secs(seconds);
        keyframes.are_due(&frame(arrived, &[], keyframe), follows)
    };
    expect_that!(are_due(0, false, false), eq(true));
    expect_that!(are_due(1, false, true), eq(false));
    // That one got lost.
    expect_that!(are_due(2, false, true), eq(true));
    expect_that!(are_due(3, true, true), eq(false));
    expect_that!(are_due(50, true, true), eq(false));
    expect_that!(are_due(109, false, true), eq(false));
    expect_that!(are_due(110, false, true), eq(true));
    expect_that!(are_due(111, true, true), eq(false));
    // A new session that begins with one
    expect_that!(are_due(112, true, false), eq(false));
    expect_that!(are_due(113, false, true), eq(false));
}

/// What finds no room in the queue is lost to the recording alone: whoever hands it over goes on, no keyframe
/// is asked for, and the file goes on with the next one.
#[gtest]
fn a_full_queue_costs_only_the_recording() -> eyre::Result<()> {
    let (items, queue) = mpsc::sync_channel(3);
    let (tell, news) = mpsc::channel();
    let feed = Feed {
        items,
        missed: AtomicBool::new(false),
        keyframes: Mutex::default(),
        tell: Box::new(move |news| tell.send(news).unwrap_or_default()),
    };
    let mut trial = Trial::new(None)?;
    let hand_over = |trial: &Trial, number: u64, keyframe| {
        let data = if keyframe {
            SMALL.start()
        } else {
            SMALL.next.into()
        };
        feed.picture(
            &frame(trial.at(number * 20), &data, keyframe),
            number > 0,
            number > 0,
        );
    };
    for number in 0..10 {
        hand_over(&trial, number, number == 0);
        feed.sound(&tone(number, trial.at(number * 20)), number > 0);
    }
    let drain = |trial: &mut Trial| {
        queue.try_iter().try_for_each(|item| match item {
            Item::Picture { frame, contiguous } => trial.recording.picture(&frame, contiguous),
            _ => Ok(()),
        })
    };
    drain(&mut trial)?;
    hand_over(&trial, 10, false);
    hand_over(&trial, 11, true);
    hand_over(&trial, 12, false);
    drain(&mut trial)?;
    let times = trial
        .close(300)?
        .pictures
        .into_iter()
        .map(|picture| picture.time);
    expect_that!(times.collect::<Vec<_>>(), eq(&[0, 20, 220, 240]));
    expect_that!(news.try_iter().count(), eq(0));
    Ok(())
}

/// Ends a recording however long the disk takes, as a busy computer may take longer than the app waits.
fn finish(mut recorder: Recorder) -> eyre::Result<()> {
    let thread = recorder.thread.take();
    thread.map_or(Ok(()), |thread| end(&recorder.feed, thread))
}

/// Stands in for a microphone of this computer, until it is dropped.
struct Microphone;

impl Input for Microphone {
    fn start(&self) -> eyre::Result<()> {
        Ok(())
    }
}

/// Opens a [`Microphone`], whose recording comes from whoever gets the sink.
fn quiet(sinks: mpsc::Sender<Sink>) -> impl FnOnce(Sink) -> eyre::Result<Opened<Microphone>> {
    move |sink| {
        sinks
            .send(sink)
            .map_err(|_| eyre::eyre!("nobody wants it"))?;
        Ok(Opened {
            input: Microphone,
            name: "Test".into(),
            rate: RATE,
        })
    }
}

/// A microphone that is unplugged ends the recording with a file that is whole, and the app hears of it.
#[gtest]
#[tokio::test(flavor = "multi_thread")]
async fn an_unplugged_microphone_ends_the_recording() -> eyre::Result<()> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("demo.mkv");
    let (sinks, sink) = mpsc::channel();
    let (tell, news) = mpsc::channel();
    let recorder = block_in_place(|| {
        let tell = move |news| tell.send(news).unwrap_or_default();
        Recorder::with(
            Files::create(path.clone())?,
            Some(quiet(sinks)),
            &Handle::current(),
            tell,
        )
    })?;
    let now = Instant::now();
    recorder
        .feed()
        .picture(&frame(now, &SMALL.start(), true), false, false);
    let mut sink = sink.recv()?;
    sink.write(RATE, None, std::iter::repeat_n(0.5, 4_800));
    sink.signs.fail("it was unplugged");
    let broke_off = block_in_place(|| news.recv())?;
    assert_that!(broke_off, matches_pattern!(News::BrokeOff));
    // What comes now has nowhere to go.
    recorder
        .feed()
        .picture(&frame(now, SMALL.next, false), true, true);

    let movie = Movie::open(&path)?;
    expect_that!(movie.duration, some(anything()));
    expect_that!(movie.index, eq(&[[0, 0]]));
    let ended = block_in_place(|| finish(recorder)).map_err(|err| format!("{err:#}"));
    expect_that!(ended, err(contains_substring("it was unplugged")));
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
    block_in_place(|| finish(recorder))?;
    expect_that!(path.exists(), eq(false));

    let none = |_| -> eyre::Result<Opened<Microphone>> { eyre::bail!("no microphone is there") };
    let files = Files::create(path.clone())?;
    let refused = block_in_place(|| Recorder::with(files, Some(none), &runtime, |_| ()));
    expect_that!(refused.is_err(), eq(true));
    expect_that!(path.exists(), eq(false));

    std::fs::write(&path, "somebody else's")?;
    expect_that!(start().is_err(), eq(true));
    expect_that!(std::fs::read_to_string(&path)?, eq("somebody else's"));
    Ok(())
}
