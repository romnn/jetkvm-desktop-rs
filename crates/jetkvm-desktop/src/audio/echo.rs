//! Takes the sound the viewer plays out of the voice it records.
//!
//! See [ADR 87](../../../../adr/0087-cancel-the-echo-where-the-viewer-plays-it.md).

use std::time::{Duration, Instant};

use aec3::api::config::EchoCanceller3Config;
use aec3::audio_processing::aec3::aec3_common::{
    SUB_FRAME_LENGTH, num_bands_for_rate, valid_full_band_rate,
};
use aec3::audio_processing::aec3::block::Block;
use aec3::audio_processing::aec3::block_framer::BlockFramer;
use aec3::audio_processing::aec3::echo_path_variability::{DelayAdjustment, EchoPathVariability};
use aec3::audio_processing::aec3::echo_remover::EchoRemover;
use aec3::audio_processing::aec3::frame_blocker::FrameBlocker;
use aec3::audio_processing::aec3::render_delay_buffer::{BufferingEvent, RenderDelayBuffer};
use aec3::audio_processing::aec3::render_delay_controller::RenderDelayController;
use aec3::audio_processing::audio_buffer::AudioBuffer;
use aec3::audio_processing::stream_config::StreamConfig;
use color_eyre::eyre;
use jetkvm_desktop_client::microphone::{GAP, MOST_AGE, VoicePacket};
use parking_lot::{MappedMutexGuard, Mutex, MutexGuard};
use rtrb::{Consumer, Producer, RingBuffer};

use super::resample::Resampler;

const CHUNK: usize = 256;
const QUEUE: usize = 128;
const RENDER_CHANNELS: usize = 2;
const CAPTURE_CHANNELS: usize = 1;
const SUB_FRAMES_PER_FRAME: usize = AudioBuffer::SPLIT_BAND_SIZE / SUB_FRAME_LENGTH;
const SATURATION_LIMIT: f32 = 32_700.0;

type SubFrame = Vec<Vec<Vec<f32>>>;

/// One session's playback reference, present only while its microphone is recording.
#[derive(Debug, Default)]
pub(super) struct Reference(Mutex<Option<Producer<Rendered>>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RenderStream {
    pub rate: u32,
    pub opened: Instant,
}

#[derive(Debug)]
struct Rendered {
    stream: RenderStream,
    /// Output frame index of the first sample in `samples`, counted from when `stream` opened.
    first_frame: u64,
    sent: Instant,
    len: usize,
    samples: [[f32; 2]; CHUNK],
}

impl Reference {
    pub(super) fn listen(&self, rate: u32) -> eyre::Result<Capture<'_>> {
        let canceller = Canceller::new(rate)?;
        let (writer, reader) = RingBuffer::new(QUEUE);
        *self.0.lock() = Some(writer);
        Ok(Capture {
            reference: self,
            reader,
            rate,
            canceller,
            playback: None,
            end: None,
        })
    }

    pub(super) fn writer(&self, stream: RenderStream, first_frame: u64) -> Option<Writer<'_>> {
        let queue = MutexGuard::try_map(self.0.try_lock()?, Option::as_mut).ok()?;
        Some(Writer {
            queue,
            block: Rendered {
                stream,
                first_frame,
                sent: Instant::now(),
                len: 0,
                samples: [[0.0; 2]; CHUNK],
            },
        })
    }
}

/// Copies what one output callback plays into the recording's bounded queue.
#[derive(Debug)]
pub(super) struct Writer<'a> {
    queue: MappedMutexGuard<'a, Producer<Rendered>>,
    block: Rendered,
}

impl Writer<'_> {
    pub(super) fn push(&mut self, frame: [f32; 2]) {
        if let Some(slot) = self.block.samples.get_mut(self.block.len) {
            *slot = frame;
            self.block.len += 1;
        }
        if self.block.len == CHUNK {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let len = std::mem::take(&mut self.block.len);
        let first_frame = self.block.first_frame;
        let sent = self.block.sent;
        self.block.first_frame += len as u64;
        self.block.sent += Duration::from_secs(len as u64) / self.block.stream.rate.max(1);
        let block = Rendered {
            stream: self.block.stream,
            first_frame,
            sent,
            len,
            samples: self.block.samples,
        };
        let _ = self.queue.push(block);
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        if self.block.len > 0 {
            self.flush();
        }
    }
}

/// Runs on the recording thread, at the codec's rate and cadence.
pub(super) struct Capture<'a> {
    reference: &'a Reference,
    reader: Consumer<Rendered>,
    rate: u32,
    canceller: Canceller,
    playback: Option<Playback>,
    end: Option<Instant>,
}

impl Capture<'_> {
    pub(super) fn cancel(&mut self, packet: &mut VoicePacket) {
        let packet_end =
            packet.recorded + Duration::from_secs(packet.samples.len() as u64) / self.rate;
        let capture_gap = self.end.is_some_and(|end| packet.recorded > end + GAP);
        let playback_stalled = self
            .playback
            .as_ref()
            .is_some_and(|playback| packet_end.saturating_duration_since(playback.sent) > MOST_AGE);
        if capture_gap || playback_stalled {
            self.reset_render();
        }
        self.end = Some(packet_end);

        for _ in 0..self.reader.slots() {
            if self
                .reader
                .peek()
                .is_ok_and(|block| block.sent >= packet_end)
            {
                break;
            }
            let Ok(block) = self.reader.pop() else { break };
            if packet_end.saturating_duration_since(block.sent) > MOST_AGE {
                continue;
            }
            let Some(input) = block.samples.get(..block.len) else {
                continue;
            };
            self.take_render(block.stream, block.first_frame, block.sent, input);
        }
        self.canceller.cancel(&mut packet.samples);
    }

    fn take_render(
        &mut self,
        stream: RenderStream,
        first_frame: u64,
        sent: Instant,
        input: &[[f32; 2]],
    ) {
        let discontinuity = self.playback.as_ref().is_some_and(|playback| {
            playback.stream != stream || playback.next_frame != first_frame
        });
        if discontinuity {
            self.reset_render();
        }
        if self.playback.is_none() {
            let frame_len = self.canceller.stereo.num_frames();
            self.playback = Playback::new(stream, sent, first_frame, self.rate, frame_len).ok();
        }
        if let Some(playback) = &mut self.playback {
            playback.sent = sent;
            playback.next_frame = first_frame + input.len() as u64;
            playback.push(input, |left, right| {
                self.canceller.push_render_frame(left, right);
            });
        }
    }

    fn reset_render(&mut self) {
        if self.playback.take().is_some() {
            self.canceller.reset_render();
        }
    }
}

impl Drop for Capture<'_> {
    fn drop(&mut self) {
        *self.reference.0.lock() = None;
    }
}

/// Converts one playback stream to the codec's rate and frames it in 10 ms stereo chunks.
struct Playback {
    stream: RenderStream,
    sent: Instant,
    /// Output frame index expected from the next contiguous block of `stream`.
    next_frame: u64,
    frame_len: usize,
    resampler: Option<Resampler>,
    left: Vec<f32>,
    right: Vec<f32>,
}

impl Playback {
    fn new(
        stream: RenderStream,
        sent: Instant,
        first_frame: u64,
        rate: u32,
        frame_len: usize,
    ) -> eyre::Result<Self> {
        let resampler = (stream.rate != rate)
            .then(|| Resampler::new(stream.rate, rate))
            .transpose()?;
        Ok(Self {
            stream,
            sent,
            next_frame: first_frame,
            frame_len,
            resampler,
            left: Vec::with_capacity(frame_len),
            right: Vec::with_capacity(frame_len),
        })
    }

    fn push(&mut self, samples: &[[f32; 2]], mut emit: impl FnMut(&[f32], &[f32])) {
        let mut frame = |[left, right]: [f32; 2]| {
            self.left.push(left);
            self.right.push(right);
            if self.left.len() == self.frame_len {
                emit(&self.left, &self.right);
                self.left.clear();
                self.right.clear();
            }
        };
        if let Some(resampler) = &mut self.resampler {
            resampler.process(samples, frame);
        } else {
            samples.iter().copied().for_each(&mut frame);
        }
    }
}

/// Keeps one continuous capture framer and overlap-add state while letting render alignment reset.
struct Canceller {
    config: EchoCanceller3Config,
    rate_hz: i32,
    hz: usize,
    num_bands: usize,
    stereo: StreamConfig,
    mono: StreamConfig,
    // Capture-side state stays alive for the whole recording so playback changes never insert a gap.
    capture: AudioBuffer,
    capture_blocker: FrameBlocker,
    /// Whether `capture_blocker` currently holds a 32-sample remainder before the next 10 ms frame.
    capture_half_block: bool,
    output_framer: BlockFramer,
    echo_remover: EchoRemover,
    capture_block: Block,
    capture_sub_frame: SubFrame,
    // Render-side state resets when playback changes, stalls or loses frames.
    render: AudioBuffer,
    render_blocker: FrameBlocker,
    render_block: Block,
    render_sub_frame: SubFrame,
    zero_render: Block,
    render_buffer: RenderDelayBuffer,
    delay_controller: RenderDelayController,
    /// Render blocks queued into a fresh `render_buffer` before the first active capture packet.
    initial_render_blocks: Option<usize>,
    echo_path_reset: bool,
}

impl Canceller {
    fn new(rate: u32) -> eyre::Result<Self> {
        let hz = usize::try_from(rate)?;
        let rate_hz = i32::try_from(rate)?;
        eyre::ensure!(
            valid_full_band_rate(rate_hz),
            "unsupported echo cancellation rate {rate}"
        );
        let num_bands = num_bands_for_rate(rate_hz);
        let config = EchoCanceller3Config::create_default_multichannel_config();
        let stereo = StreamConfig::new(hz, RENDER_CHANNELS, false);
        let mono = StreamConfig::new(hz, CAPTURE_CHANNELS, false);
        Ok(Self {
            capture: AudioBuffer::from_sample_rates(hz, CAPTURE_CHANNELS, hz, CAPTURE_CHANNELS, hz),
            capture_blocker: FrameBlocker::new(num_bands, CAPTURE_CHANNELS),
            capture_half_block: false,
            output_framer: BlockFramer::new(num_bands, CAPTURE_CHANNELS),
            echo_remover: EchoRemover::new(
                config.clone(),
                rate_hz,
                RENDER_CHANNELS,
                CAPTURE_CHANNELS,
            ),
            capture_block: Block::new(num_bands, CAPTURE_CHANNELS),
            capture_sub_frame: allocate_sub_frame(num_bands, CAPTURE_CHANNELS),
            render: AudioBuffer::from_sample_rates(hz, RENDER_CHANNELS, hz, RENDER_CHANNELS, hz),
            render_blocker: FrameBlocker::new(num_bands, RENDER_CHANNELS),
            render_block: Block::new(num_bands, RENDER_CHANNELS),
            render_sub_frame: allocate_sub_frame(num_bands, RENDER_CHANNELS),
            zero_render: Block::new(num_bands, RENDER_CHANNELS),
            render_buffer: RenderDelayBuffer::new(config.clone(), rate_hz, RENDER_CHANNELS),
            delay_controller: RenderDelayController::new(&config, rate_hz, CAPTURE_CHANNELS),
            initial_render_blocks: Some(0),
            echo_path_reset: false,
            config,
            rate_hz,
            hz,
            num_bands,
            stereo,
            mono,
        })
    }

    fn reset_render(&mut self) {
        self.render = AudioBuffer::from_sample_rates(
            self.hz,
            RENDER_CHANNELS,
            self.hz,
            RENDER_CHANNELS,
            self.hz,
        );
        self.render_blocker = FrameBlocker::new(self.num_bands, RENDER_CHANNELS);
        self.render_buffer =
            RenderDelayBuffer::new(self.config.clone(), self.rate_hz, RENDER_CHANNELS);
        self.initial_render_blocks = Some(0);
        self.echo_path_reset = true;
    }

    fn insert_render_block(&mut self) {
        if matches!(
            self.render_buffer.insert(&self.render_block),
            BufferingEvent::RenderOverrun
        ) {
            self.echo_path_reset = true;
            if let Some(count) = &mut self.initial_render_blocks {
                *count = 0;
            }
        } else if let Some(count) = &mut self.initial_render_blocks {
            *count += 1;
        }
    }

    fn push_render_frame(&mut self, left: &[f32], right: &[f32]) {
        self.render.copy_from(&[left, right], &self.stereo);
        self.render.split_into_frequency_bands();
        for index in 0..SUB_FRAMES_PER_FRAME {
            load_sub_frame(&self.render, index, &mut self.render_sub_frame);
            self.render_blocker
                .insert_sub_frame_and_extract_block(&self.render_sub_frame, &mut self.render_block);
            self.insert_render_block();
        }
        while self.render_blocker.is_block_available() {
            self.render_blocker.extract_block(&mut self.render_block);
            self.insert_render_block();
        }
    }

    fn cancel(&mut self, samples: &mut [f32]) {
        let silent_render = self.initial_render_blocks == Some(0);
        if !silent_render && let Some(inserted) = self.initial_render_blocks.take() {
            // Keep the queued render history in `render_buffer` while catching its read cursor up
            // to this packet, so shorter acoustic delays stay causal from the first word on.
            let frames = samples.len() / self.mono.num_frames();
            let needed = usize::midpoint(frames * 5, usize::from(self.capture_half_block));
            for _ in 0..inserted.saturating_sub(needed) {
                self.render_buffer.prepare_capture_processing();
            }
        }
        for frame in samples.chunks_exact_mut(self.mono.num_frames()) {
            self.capture.copy_from(&[frame], &self.mono);
            let saturated = self
                .capture
                .channel(0)
                .iter()
                .any(|&sample| sample.abs() >= SATURATION_LIMIT);
            self.capture.split_into_frequency_bands();
            for index in 0..SUB_FRAMES_PER_FRAME {
                load_sub_frame(&self.capture, index, &mut self.capture_sub_frame);
                self.capture_blocker.insert_sub_frame_and_extract_block(
                    &self.capture_sub_frame,
                    &mut self.capture_block,
                );
                self.process_capture_block(saturated, silent_render);
                self.output_framer.insert_block_and_extract_sub_frame(
                    &self.capture_block,
                    &mut self.capture_sub_frame,
                );
                store_sub_frame(&mut self.capture, index, &self.capture_sub_frame);
            }
            if self.capture_blocker.is_block_available() {
                self.capture_blocker.extract_block(&mut self.capture_block);
                self.process_capture_block(saturated, silent_render);
                self.output_framer.insert_block(&self.capture_block);
            }
            self.capture_half_block = !self.capture_half_block;
            self.capture.merge_frequency_bands();
            self.capture.copy_to_stream(&self.mono, &mut [frame]);
        }
    }

    fn process_capture_block(&mut self, saturated: bool, silent_render: bool) {
        if silent_render {
            self.render_buffer.insert(&self.zero_render);
        }
        let mut variability = EchoPathVariability::new(false, DelayAdjustment::None, false);
        match self.render_buffer.prepare_capture_processing() {
            BufferingEvent::RenderOverrun => self.echo_path_reset = true,
            BufferingEvent::RenderUnderrun => self.delay_controller.reset(false),
            BufferingEvent::None | BufferingEvent::ApiCallSkew => {}
        }
        if std::mem::take(&mut self.echo_path_reset) {
            variability.delay_change = DelayAdjustment::BufferFlush;
            self.delay_controller.reset(true);
        }

        let estimated_delay = self.delay_controller.get_delay(
            self.render_buffer.downsampled_render_buffer(),
            self.render_buffer.delay(),
            &self.capture_block,
        );
        if let Some(delay) = estimated_delay
            && self.render_buffer.align_from_delay(delay.delay)
        {
            variability.delay_change = DelayAdjustment::NewDetectedDelay;
        }
        variability.clock_drift = self.delay_controller.has_clockdrift();

        let render_view = self.render_buffer.render_buffer();
        self.echo_remover.process_capture(
            variability,
            saturated,
            estimated_delay,
            &render_view,
            None,
            &mut self.capture_block,
        );
    }
}

fn allocate_sub_frame(num_bands: usize, num_channels: usize) -> SubFrame {
    (0..num_bands)
        .map(|_| {
            (0..num_channels)
                .map(|_| vec![0.0; SUB_FRAME_LENGTH])
                .collect()
        })
        .collect()
}

fn load_sub_frame(buffer: &AudioBuffer, index: usize, sub_frame: &mut [Vec<Vec<f32>>]) {
    for (band, channels) in sub_frame.iter_mut().enumerate() {
        for (channel, destination) in channels.iter_mut().enumerate() {
            let (chunks, _) = buffer
                .split_band(channel, band)
                .as_chunks::<SUB_FRAME_LENGTH>();
            if let Some(source) = chunks.get(index) {
                destination.copy_from_slice(source);
            }
        }
    }
}

fn store_sub_frame(buffer: &mut AudioBuffer, index: usize, sub_frame: &[Vec<Vec<f32>>]) {
    for (band, channels) in sub_frame.iter().enumerate() {
        for (channel, source) in channels.iter().enumerate() {
            let (chunks, _) = buffer
                .split_band_mut(channel, band)
                .as_chunks_mut::<SUB_FRAME_LENGTH>();
            if let Some(destination) = chunks.get_mut(index) {
                destination.copy_from_slice(source);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::microphone::VoiceCodec;

    fn noise(mut state: u32) -> impl Iterator<Item = f32> {
        let mut previous = 0.0;
        std::iter::from_fn(move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [a, b, _, _] = state.to_be_bytes();
            let white = f32::from(u16::from_be_bytes([a, b])) / 32_768.0 - 1.0;
            previous = 0.6 * previous + 0.4 * white;
            Some(previous)
        })
    }

    fn power(samples: &[f32]) -> f32 {
        samples.iter().map(|sample| sample * sample).sum()
    }

    /// Correlation with the independent voice measures its gain and delay during double talk.
    fn voice_delay_and_gain(voice: &[f32], cleaned: &[f32], window: usize) -> Option<(usize, f32)> {
        let power = power(voice);
        (0..window)
            .map(|delay| {
                let heard = cleaned.iter().skip(delay);
                let product: f32 = voice.iter().zip(heard).map(|(a, b)| a * b).sum();
                (delay, product / power)
            })
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
    }

    fn write_frames(
        reference: &Reference,
        stream: RenderStream,
        first_frame: &mut u64,
        sent: Instant,
        frames: &[[f32; 2]],
    ) -> eyre::Result<()> {
        let mut writer = reference
            .writer(stream, *first_frame)
            .ok_or_else(|| eyre::eyre!("no playback tap"))?;
        writer.block.sent = sent;
        for &frame in frames {
            writer.push(frame);
        }
        *first_frame += frames.len() as u64;
        Ok(())
    }

    #[test]
    fn the_reference_belongs_to_one_recording() -> eyre::Result<()> {
        let reference = Reference::default();
        let stream = RenderStream {
            rate: 48_000,
            opened: Instant::now(),
        };
        assert_that!(reference.writer(stream, 0), none());
        {
            let mut capture = reference.listen(stream.rate)?;
            {
                let mut writer = reference
                    .writer(stream, 17)
                    .ok_or_else(|| eyre::eyre!("no playback tap"))?;
                writer.push([0.25, -0.5]);
            }
            let block = capture.reader.pop()?;
            assert_that!(block.first_frame, eq(17));
            assert_that!(block.samples.get(..block.len), some(eq(&[[0.25, -0.5]])));
        }
        assert_that!(reference.writer(stream, 18), none());
        let mut next = reference.listen(stream.rate)?;
        assert_that!(next.reader.pop(), err(anything()));
        // Once the capture framer is primed, steady input passes through without attenuation.
        let start = Instant::now();
        let mut last = Vec::new();
        for index in 0..5_u64 {
            let recorded = start + Duration::from_millis(10 * index);
            let mut packet = VoicePacket {
                samples: vec![0.125; 480],
                recorded,
            };
            next.cancel(&mut packet);
            last = packet.samples;
        }
        for &sample in &last {
            assert_that!((sample - 0.125).abs(), lt(0.01));
        }
        Ok(())
    }

    fn check_cancellation(codec: VoiceCodec, stereo: bool) -> eyre::Result<()> {
        let rate = codec.sample_rate();
        let rate_usize = usize::try_from(rate)?;
        let packet_len = usize::try_from(codec.samples(codec.packet_time()))?;
        let start = Instant::now();
        let stream = RenderStream {
            rate: 48_000,
            opened: start,
        };
        let playback_ratio = usize::try_from(stream.rate / rate)?;
        let reference = Reference::default();
        let mut capture = reference.listen(rate)?;
        let left: Vec<_> = noise(3)
            .map(|sample| sample * 0.25)
            .take(4 * rate_usize)
            .collect();
        let right: Vec<_> = if stereo {
            noise(19)
                .map(|sample| sample * 0.25)
                .take(left.len())
                .collect()
        } else {
            left.clone()
        };
        let near: Vec<_> = noise(61)
            .map(|sample| sample * 0.6)
            .take(left.len())
            .collect();
        let mut echo = left.iter().zip(&right).enumerate().map(|(i, _)| {
            let reflected = |speaker: &[f32], ms| {
                i.checked_sub(rate_usize * ms / 1_000)
                    .and_then(|sample| speaker.get(sample))
                    .copied()
                    .unwrap_or_default()
            };
            0.6 * reflected(&left, 43) + 0.45 * reflected(&right, 49) + 0.12 * reflected(&left, 58)
        });
        let mut cleaned = Vec::new();
        let mut echo_before = 0.0;
        let mut echo_after = 0.0;
        let mut first_frame = 0_u64;
        for (index, ((left, right), near)) in left
            .chunks_exact(packet_len)
            .zip(right.chunks_exact(packet_len))
            .zip(near.chunks_exact(packet_len))
            .enumerate()
        {
            let played: Vec<_> = left
                .iter()
                .zip(right)
                .flat_map(|(&left, &right)| std::iter::repeat_n([left, right], playback_ratio))
                .collect();
            let offset = index * packet_len;
            let recorded = start + Duration::from_secs(u64::try_from(offset)?) / rate;
            for frames in played.chunks(137) {
                write_frames(&reference, stream, &mut first_frame, recorded, frames)?;
            }
            let mut packet = VoicePacket {
                samples: echo
                    .by_ref()
                    .take(packet_len)
                    .zip(near)
                    .map(|(echo, voice)| {
                        if offset >= 3 * rate_usize {
                            echo + voice
                        } else {
                            echo
                        }
                    })
                    .collect(),
                recorded,
            };
            let measuring_echo = (2 * rate_usize..3 * rate_usize).contains(&offset);
            if measuring_echo {
                echo_before += power(&packet.samples);
            }
            capture.cancel(&mut packet);
            assert_that!(packet.samples, len(eq(packet_len)));
            assert_that!(packet.recorded, eq(recorded));
            if measuring_echo {
                echo_after += power(&packet.samples);
            }
            cleaned.extend(packet.samples);
        }
        assert_that!(
            echo_after / echo_before,
            lt(0.1),
            "{codec:?} stereo={stereo}"
        );

        let compare_from = 7 * rate_usize / 2;
        let voice = near
            .get(compare_from..compare_from + rate_usize / 4)
            .unwrap_or_default();
        let heard = cleaned.get(compare_from..).unwrap_or_default();
        let (delay, gain) = voice_delay_and_gain(voice, heard, rate_usize / 50)
            .ok_or_else(|| eyre::eyre!("no voice to compare"))?;
        assert_that!(gain, gt(0.4), "{codec:?} stereo={stereo}");
        assert_that!(delay, le(rate_usize / 100), "{codec:?} stereo={stereo}");
        Ok(())
    }

    /// Two speakers leak into the microphone at different delays before the user starts speaking.
    #[test]
    fn removes_echo_and_keeps_the_near_voice_within_ten_milliseconds() -> eyre::Result<()> {
        for codec in [VoiceCodec::Opus, VoiceCodec::G722] {
            for stereo in [true, false] {
                check_cancellation(codec, stereo)?;
            }
        }
        Ok(())
    }

    /// Near-end speech stays continuous without silence drops when playback starts, stalls or
    /// reopens on a new output stream mid-sentence.
    #[test]
    fn speech_stays_continuous_across_playback_starts_stalls_and_reopens() -> eyre::Result<()> {
        let rate = VoiceCodec::Opus.sample_rate();
        let rate_usize = usize::try_from(rate)?;
        let packet_len = 480;
        let start = Instant::now();
        let reference = Reference::default();
        let mut capture = reference.listen(rate)?;

        let total_packets = 120;
        let near: Vec<f32> = noise(73)
            .map(|sample| sample * 0.5)
            .take(total_packets * packet_len)
            .collect();
        let first_stream = RenderStream {
            rate,
            opened: start,
        };
        let second_stream = RenderStream {
            rate: 44_100,
            opened: start + Duration::from_secs(1),
        };
        let mut first_frame = 0_u64;
        let mut second_frame = 0_u64;
        let mut cleaned = Vec::new();
        for (index, chunk) in near.chunks_exact(packet_len).enumerate() {
            let recorded = start + Duration::from_millis(10 * u64::try_from(index)?);
            // Phases: no playback yet, silent playback, active playback, stall past MOST_AGE,
            // then a reopened output at another rate.
            if (20..40).contains(&index) {
                write_frames(
                    &reference,
                    first_stream,
                    &mut first_frame,
                    recorded,
                    &[[0.0; 2]; 480],
                )?;
            } else if (40..60).contains(&index) {
                let played = [[0.01, -0.01]; 480];
                write_frames(
                    &reference,
                    first_stream,
                    &mut first_frame,
                    recorded,
                    &played,
                )?;
            } else if index >= 90 {
                let played = [[0.0; 2]; 441];
                write_frames(
                    &reference,
                    second_stream,
                    &mut second_frame,
                    recorded,
                    &played,
                )?;
            }
            let mut packet = VoicePacket {
                samples: chunk.to_vec(),
                recorded,
            };
            capture.cancel(&mut packet);
            cleaned.extend(packet.samples);
        }

        // Measure the steady delay once after startup, then verify every subsequent packet stays
        // aligned at that exact delay with no silence hole or dropped speech across transitions.
        let reference_from = 5 * packet_len;
        let voice = near
            .get(reference_from..reference_from + 10 * packet_len)
            .unwrap_or_default();
        let heard = cleaned.get(reference_from..).unwrap_or_default();
        let (delay, gain) = voice_delay_and_gain(voice, heard, rate_usize / 50)
            .ok_or_else(|| eyre::eyre!("no voice to compare"))?;
        assert_that!(gain, gt(0.8));
        assert_that!(delay, le(rate_usize / 100));

        for packet_index in 5..total_packets - 1 {
            let offset = packet_index * packet_len;
            let source = &near[offset..offset + packet_len];
            let output = &cleaned[offset + delay..offset + delay + packet_len];
            let correlation: f32 = source.iter().zip(output).map(|(a, b)| a * b).sum();
            assert_that!(
                correlation / power(source),
                gt(0.7),
                "discontinuity in packet {packet_index}"
            );
        }
        Ok(())
    }

    /// Dropping reference blocks when the queue fills leaves a frame-number gap that triggers
    /// render re-alignment so echo after the gap is still cancelled.
    #[test]
    fn realigns_after_dropped_reference_blocks() -> eyre::Result<()> {
        let rate = VoiceCodec::Opus.sample_rate();
        let rate_usize = usize::try_from(rate)?;
        let packet_len = 480;
        let start = Instant::now();
        let stream = RenderStream {
            rate,
            opened: start,
        };
        let reference = Reference::default();
        let mut capture = reference.listen(rate)?;

        let total = 6 * rate_usize;
        let left: Vec<_> = noise(7).map(|sample| sample * 0.25).take(total).collect();
        let right: Vec<_> = noise(23).map(|sample| sample * 0.25).take(total).collect();
        let echo: Vec<_> = (0..total)
            .map(|i| {
                let reflected = |speaker: &[f32], ms| {
                    i.checked_sub(rate_usize * ms / 1_000)
                        .and_then(|sample| speaker.get(sample))
                        .copied()
                        .unwrap_or_default()
                };
                0.6 * reflected(&left, 43) + 0.45 * reflected(&right, 49)
            })
            .collect();

        // Simulate a 60 ms reference drop at 2.0 s: speakers still play, echo still arrives,
        // and the next accepted reference block carries the skipped frame number.
        let drop_range = 200..206;
        let mut first_frame = 0_u64;
        let mut echo_before = 0.0;
        let mut echo_after = 0.0;
        for (index, ((left, right), echo_chunk)) in left
            .chunks_exact(packet_len)
            .zip(right.chunks_exact(packet_len))
            .zip(echo.chunks_exact(packet_len))
            .enumerate()
        {
            let recorded = start + Duration::from_millis(10 * u64::try_from(index)?);
            if drop_range.contains(&index) {
                first_frame += packet_len as u64;
            } else {
                let played: Vec<_> = left.iter().zip(right).map(|(&l, &r)| [l, r]).collect();
                write_frames(&reference, stream, &mut first_frame, recorded, &played)?;
            }
            let mut packet = VoicePacket {
                samples: echo_chunk.to_vec(),
                recorded,
            };
            let measuring = (500..600).contains(&index);
            if measuring {
                echo_before += power(&packet.samples);
            }
            capture.cancel(&mut packet);
            if measuring {
                echo_after += power(&packet.samples);
            }
        }
        assert_that!(echo_after / echo_before, lt(0.1));
        Ok(())
    }

    /// Reopening the output on another device with a different acoustic delay resets render
    /// alignment without breaking cancellation on the new output.
    #[test]
    fn realigns_when_the_output_stream_changes_delay() -> eyre::Result<()> {
        let rate = VoiceCodec::Opus.sample_rate();
        let rate_usize = usize::try_from(rate)?;
        let packet_len = 480;
        let start = Instant::now();
        let first_stream = RenderStream {
            rate,
            opened: start,
        };
        let second_stream = RenderStream {
            rate,
            opened: start + Duration::from_secs(3),
        };
        let reference = Reference::default();
        let mut capture = reference.listen(rate)?;

        let total = 7 * rate_usize;
        let switch = 3 * rate_usize;
        let left: Vec<_> = noise(11).map(|sample| sample * 0.25).take(total).collect();
        let right: Vec<_> = noise(29).map(|sample| sample * 0.25).take(total).collect();
        let echo: Vec<_> = (0..total)
            .map(|i| {
                let (left_ms, right_ms) = if i < switch { (43, 49) } else { (110, 118) };
                let reflected = |speaker: &[f32], ms| {
                    i.checked_sub(rate_usize * ms / 1_000)
                        .and_then(|sample| speaker.get(sample))
                        .copied()
                        .unwrap_or_default()
                };
                0.6 * reflected(&left, left_ms) + 0.45 * reflected(&right, right_ms)
            })
            .collect();

        let mut first_frame = 0_u64;
        let mut second_frame = 0_u64;
        let mut echo_before = 0.0;
        let mut echo_after = 0.0;
        for (index, ((left, right), echo_chunk)) in left
            .chunks_exact(packet_len)
            .zip(right.chunks_exact(packet_len))
            .zip(echo.chunks_exact(packet_len))
            .enumerate()
        {
            let offset = index * packet_len;
            let recorded = start + Duration::from_millis(10 * u64::try_from(index)?);
            let played: Vec<_> = left.iter().zip(right).map(|(&l, &r)| [l, r]).collect();
            if offset < switch {
                write_frames(
                    &reference,
                    first_stream,
                    &mut first_frame,
                    recorded,
                    &played,
                )?;
            } else {
                write_frames(
                    &reference,
                    second_stream,
                    &mut second_frame,
                    recorded,
                    &played,
                )?;
            }
            let mut packet = VoicePacket {
                samples: echo_chunk.to_vec(),
                recorded,
            };
            let measuring = (6 * rate_usize..7 * rate_usize).contains(&offset);
            if measuring {
                echo_before += power(&packet.samples);
            }
            capture.cancel(&mut packet);
            if measuring {
                echo_after += power(&packet.samples);
            }
        }
        assert_that!(echo_after / echo_before, lt(0.1));
        Ok(())
    }

    /// `Feed::fill` advances the output frame number across callbacks, `CHUNK` splits and
    /// queue overflow so dropped blocks appear as an exact gap to the consumer.
    #[test]
    fn feed_tags_blocks_with_output_frame_numbers_across_overflow() -> eyre::Result<()> {
        let start = Instant::now();
        let audio = std::sync::Arc::new(super::super::SessionAudio::default());
        let (_playout, feed) = super::super::playout::Playout::new(
            jetkvm_desktop_client::audio::AudioCodec::Opus,
            48_000,
            false,
            start,
        )?;
        let mut feed = feed.with_reference(std::sync::Arc::clone(&audio), 48_000, start);

        // Callbacks before recording still advance the output's frame clock.
        let mut output = [0.0_f32; 200];
        feed.fill(&mut output, 2, |sample| sample);

        let mut capture = audio.echo.listen(48_000)?;
        let mut large = [0.0_f32; 800];
        feed.fill(&mut large, 2, |sample| sample);
        let first = capture.reader.pop()?;
        let second = capture.reader.pop()?;
        assert_that!(first.first_frame, eq(100));
        assert_that!(first.len, eq(256));
        assert_that!(second.first_frame, eq(356));
        assert_that!(second.len, eq(144));

        // Fill the queue completely, then drop one callback of 100 frames on overflow.
        for _ in 0..=QUEUE {
            feed.fill(&mut output, 2, |sample| sample);
        }
        for _ in 0..QUEUE {
            capture.reader.pop()?;
        }
        feed.fill(&mut output, 2, |sample| sample);
        let after_drop = capture.reader.pop()?;
        assert_that!(after_drop.first_frame, eq(500 + (QUEUE as u64 + 1) * 100));
        assert_that!(after_drop.len, eq(100));
        Ok(())
    }

    /// Even when playback has already queued 80–250 ms before the first capture packet arrives,
    /// echo at a short acoustic delay is cancelled well before AEC3's one-second excess-render
    /// flush timer.
    #[test]
    fn cancels_echo_immediately_when_the_microphone_starts_late() -> eyre::Result<()> {
        for (codec, start_delay_ms, callback_ms) in [
            (VoiceCodec::Opus, 80_usize, 10_usize),
            (VoiceCodec::Opus, 250, 10),
            (VoiceCodec::Opus, 80, 20),
            (VoiceCodec::G722, 80, 20),
        ] {
            let rate = codec.sample_rate();
            let rate_usize = usize::try_from(rate)?;
            let packet_len = usize::try_from(codec.samples(codec.packet_time()))?;
            let packet_ms = usize::try_from(codec.packet_time().as_millis())?;
            let start = Instant::now();
            let stream = RenderStream {
                rate: 48_000,
                opened: start,
            };
            let playback_ratio = usize::try_from(stream.rate / rate)?;
            let reference = Reference::default();
            let mut capture = reference.listen(rate)?;

            let total_ms = start_delay_ms + 900;
            let total_samples = total_ms * rate_usize / 1_000;
            let left: Vec<_> = noise(41)
                .map(|sample| sample * 0.25)
                .take(total_samples)
                .collect();
            let right: Vec<_> = noise(59)
                .map(|sample| sample * 0.25)
                .take(total_samples)
                .collect();
            let echo: Vec<_> = (0..total_samples)
                .map(|i| {
                    let reflected = |speaker: &[f32], ms| {
                        i.checked_sub(rate_usize * ms / 1_000)
                            .and_then(|sample| speaker.get(sample))
                            .copied()
                            .unwrap_or_default()
                    };
                    0.6 * reflected(&left, 20) + 0.45 * reflected(&right, 24)
                })
                .collect();

            let mut first_frame = 0_u64;
            let mut pushed_ms = 0_usize;
            let mut echo_before = 0.0;
            let mut echo_after = 0.0;
            let mut capture_ms = start_delay_ms;
            while capture_ms + packet_ms <= total_ms {
                let packet_end_ms = capture_ms + packet_ms;
                while pushed_ms < packet_end_ms {
                    let chunk_start = pushed_ms * rate_usize / 1_000;
                    let chunk_end = (pushed_ms + callback_ms).min(total_ms) * rate_usize / 1_000;
                    let played: Vec<_> = left[chunk_start..chunk_end]
                        .iter()
                        .zip(&right[chunk_start..chunk_end])
                        .flat_map(|(&l, &r)| std::iter::repeat_n([l, r], playback_ratio))
                        .collect();
                    let sent = start + Duration::from_millis(u64::try_from(pushed_ms)?);
                    write_frames(&reference, stream, &mut first_frame, sent, &played)?;
                    pushed_ms += callback_ms;
                }

                let offset = capture_ms * rate_usize / 1_000;
                let recorded = start + Duration::from_millis(u64::try_from(capture_ms)?);
                let mut packet = VoicePacket {
                    samples: echo[offset..offset + packet_len].to_vec(),
                    recorded,
                };
                let measuring = (start_delay_ms + 300..start_delay_ms + 800).contains(&capture_ms);
                if measuring {
                    echo_before += power(&packet.samples);
                }
                capture.cancel(&mut packet);
                if measuring {
                    echo_after += power(&packet.samples);
                }
                capture_ms += packet_ms;
            }
            assert_that!(
                echo_after / echo_before,
                lt(0.1),
                "{codec:?} start_delay={start_delay_ms}ms callback={callback_ms}ms"
            );
        }
        Ok(())
    }

    /// After an 80 ms microphone stall mid-call, echo at a short acoustic delay is cancelled right
    /// after capture resumes instead of waiting a second for excess-render detection.
    #[test]
    fn cancels_echo_immediately_after_a_capture_stall() -> eyre::Result<()> {
        let rate = VoiceCodec::Opus.sample_rate();
        let rate_usize = usize::try_from(rate)?;
        let packet_len = 480;
        let start = Instant::now();
        let stream = RenderStream {
            rate,
            opened: start,
        };
        let reference = Reference::default();
        let mut capture = reference.listen(rate)?;

        let total_packets = 200;
        let total = total_packets * packet_len;
        let left: Vec<_> = noise(71).map(|sample| sample * 0.25).take(total).collect();
        let right: Vec<_> = noise(89).map(|sample| sample * 0.25).take(total).collect();
        let echo: Vec<_> = (0..total)
            .map(|i| {
                let reflected = |speaker: &[f32], ms| {
                    i.checked_sub(rate_usize * ms / 1_000)
                        .and_then(|sample| speaker.get(sample))
                        .copied()
                        .unwrap_or_default()
                };
                0.6 * reflected(&left, 20) + 0.45 * reflected(&right, 24)
            })
            .collect();

        // Stall capture for 80 ms at 1.0 s while playback keeps writing to the reference queue.
        let stall = 100..108;
        let mut first_frame = 0_u64;
        let mut echo_before = 0.0;
        let mut echo_after = 0.0;
        for (index, ((left, right), echo_chunk)) in left
            .chunks_exact(packet_len)
            .zip(right.chunks_exact(packet_len))
            .zip(echo.chunks_exact(packet_len))
            .enumerate()
        {
            let recorded = start + Duration::from_millis(10 * u64::try_from(index)?);
            let played: Vec<_> = left.iter().zip(right).map(|(&l, &r)| [l, r]).collect();
            write_frames(&reference, stream, &mut first_frame, recorded, &played)?;
            if stall.contains(&index) {
                continue;
            }
            let mut packet = VoicePacket {
                samples: echo_chunk.to_vec(),
                recorded,
            };
            let measuring = (140..190).contains(&index);
            if measuring {
                echo_before += power(&packet.samples);
            }
            capture.cancel(&mut packet);
            if measuring {
                echo_after += power(&packet.samples);
            }
        }
        assert_that!(echo_after / echo_before, lt(0.1));
        Ok(())
    }
}
