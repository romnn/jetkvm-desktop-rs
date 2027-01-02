//! Opens a video with FFmpeg, and hands out its pictures in gray and its sound in one channel.

#![expect(
    unsafe_code,
    reason = "FFmpeg is a C library; each of its objects is owned by one value here, which frees it"
)]

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::slice;

use jetkvm_desktop_ffmpeg_sys as ffi;

use crate::measure::MeasureError;

/// A picture of the video, one byte for each pixel and no gap between its rows.
pub(crate) struct Gray {
    /// When it is in the video, in microseconds.
    pub(crate) at: i64,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) pixels: Vec<u8>,
}

/// The longest video that is read, in microseconds, as all of its sound is kept.
const LONGEST: i64 = 3_600_000_000;

/// The sound of the video from its time zero on, with silence where it has none.
#[derive(Default)]
pub(crate) struct Sound {
    pub(crate) rate: u32,
    pub(crate) samples: Vec<f32>,
}

/// Reads the video at `path`: hands each picture to `show`, no larger than `side` either way, and returns the
/// sound.
pub(crate) fn read(
    path: &Path,
    side: i32,
    mut show: impl FnMut(Gray),
) -> Result<Sound, MeasureError> {
    // What it says of a broken packet is for developers, and its errors come back as such.
    // SAFETY: it has no conditions.
    unsafe { ffi::av_log_set_level(ffi::AV_LOG_QUIET) };
    let input = Input::open(path)?;
    // SAFETY: the context is open.
    let start = match unsafe { (*input.0).start_time } {
        ffi::AV_NOPTS_VALUE => 0,
        // In microseconds, and for some files hours after zero.
        start => start,
    };
    let mut video = Track::open(
        &input,
        start,
        ffi::AVMEDIA_TYPE_VIDEO,
        MeasureError::NoPicture,
    )?;
    let mut audio = Track::open(
        &input,
        start,
        ffi::AVMEDIA_TYPE_AUDIO,
        MeasureError::NoSound,
    )?;
    let mut scaler = Scaler::new()?;
    let mut mixer = Mixer::new()?;
    let mut sound = Sound::default();
    let packet = Packet::new()?;
    loop {
        // SAFETY: both are valid; the packet is emptied below before it is used again.
        let read = unsafe { ffi::av_read_frame(input.0, packet.0) };
        let is_over = read == ffi::AVERROR_EOF;
        if !is_over {
            check(read)?;
        }
        for (track, is_video) in [(&mut video, true), (&mut audio, false)] {
            // SAFETY: the packet is valid, and holds what was read last.
            if !is_over && unsafe { (*packet.0).stream_index } != track.index {
                continue;
            }
            // At the end, a decoder hands out what it still holds.
            track.send(if is_over { null() } else { packet.0 });
            while let Some(frame) = track.receive()? {
                if is_video {
                    scaler.gray(&frame, side)?.into_iter().for_each(&mut show);
                } else {
                    mixer.add(&frame, &mut sound)?;
                }
            }
        }
        if is_over {
            return Ok(sound);
        }
        // SAFETY: the packet is valid.
        unsafe { ffi::av_packet_unref(packet.0) };
    }
}

/// Returns `code` unless it is one of FFmpeg's errors.
fn check(code: c_int) -> Result<c_int, MeasureError> {
    if code >= 0 {
        return Ok(code);
    }
    let mut text: [c_char; 128] = [0; 128];
    // SAFETY: FFmpeg writes at most as many bytes as it is told there are, the zero at the end included.
    let text = unsafe {
        ffi::av_strerror(code, text.as_mut_ptr(), text.len());
        CStr::from_ptr(text.as_ptr())
    };
    Err(MeasureError::Unreadable(
        text.to_string_lossy().into_owned(),
    ))
}

/// Returns the `pointer` that FFmpeg allocated.
fn allocated<T>(pointer: *mut T) -> Result<*mut T, MeasureError> {
    if pointer.is_null() {
        return Err(MeasureError::Unreadable("out of memory".into()));
    }
    Ok(pointer)
}

/// An open file.
struct Input(*mut ffi::AVFormatContext);

impl Input {
    fn open(path: &Path) -> Result<Self, MeasureError> {
        let name = path.to_str().and_then(|path| CString::new(path).ok());
        let name = name.ok_or_else(|| MeasureError::Unreadable("its name is not text".into()))?;
        let mut input = null_mut();
        // SAFETY: the name ends with a zero, and FFmpeg allocates the context, or leaves it null and fails.
        check(unsafe {
            ffi::avformat_open_input(&raw mut input, name.as_ptr(), null(), null_mut())
        })?;
        let input = Self(input);
        // SAFETY: the context is open.
        check(unsafe { ffi::avformat_find_stream_info(input.0, null_mut()) })?;
        Ok(input)
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: the context is open, and nothing uses it after this.
        unsafe { ffi::avformat_close_input(&raw mut self.0) };
    }
}

struct Packet(*mut ffi::AVPacket);

impl Packet {
    fn new() -> Result<Self, MeasureError> {
        // SAFETY: it has no conditions.
        allocated(unsafe { ffi::av_packet_alloc() }).map(Self)
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        // SAFETY: the packet is valid, and nothing uses it after this.
        unsafe { ffi::av_packet_free(&raw mut self.0) };
    }
}

struct Frame(*mut ffi::AVFrame);

impl Frame {
    fn new() -> Result<Self, MeasureError> {
        // SAFETY: it has no conditions.
        allocated(unsafe { ffi::av_frame_alloc() }).map(Self)
    }

    fn get(&self) -> &ffi::AVFrame {
        // SAFETY: the frame is valid as long as `self` is.
        unsafe { &*self.0 }
    }

    fn get_mut(&mut self) -> &mut ffi::AVFrame {
        // SAFETY: the frame is valid as long as `self` is, which is borrowed alone.
        unsafe { &mut *self.0 }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: the frame is valid, and nothing uses it after this.
        unsafe { ffi::av_frame_free(&raw mut self.0) };
    }
}

/// The pictures or the sound of a video, and what decodes them.
struct Track {
    index: c_int,
    decoder: *mut ffi::AVCodecContext,
    /// What its times count.
    base: ffi::AVRational,
    /// When the video begins by its own clock, in microseconds, which is the same for both tracks.
    start: i64,
}

/// A decoded frame, and when it is in the video, in microseconds.
struct Decoded {
    frame: Frame,
    at: i64,
}

impl Track {
    /// Opens the track of this `kind` that the video is meant to be played with, or returns `missing`.
    fn open(
        input: &Input,
        start: i64,
        kind: ffi::AVMediaType,
        missing: MeasureError,
    ) -> Result<Self, MeasureError> {
        // SAFETY: the context is open, and no decoder is asked for.
        let index = unsafe { ffi::av_find_best_stream(input.0, kind, -1, -1, null_mut(), 0) };
        let Ok(at) = usize::try_from(index) else {
            return Err(missing);
        };
        // SAFETY: FFmpeg returned the index of a stream that the context has, whose parameters are valid too.
        let (parameters, base) = unsafe {
            let stream = *(*input.0).streams.add(at);
            ((*stream).codecpar, (*stream).time_base)
        };
        // SAFETY: the parameters are valid, and the names that FFmpeg returns live forever.
        let (codec, name) = unsafe {
            let id = (*parameters).codec_id;
            (
                ffi::avcodec_find_decoder(id),
                CStr::from_ptr(ffi::avcodec_get_name(id)),
            )
        };
        if codec.is_null() {
            return Err(MeasureError::Format(name.to_string_lossy().into_owned()));
        }
        // SAFETY: the codec is valid.
        let decoder = allocated(unsafe { ffi::avcodec_alloc_context3(codec) })?;
        let track = Self {
            index,
            decoder,
            base,
            start,
        };
        // SAFETY: the context and the parameters are valid, and it is not open yet, as both need.
        check(unsafe { ffi::avcodec_parameters_to_context(decoder, parameters) })?;
        // SAFETY: as above.
        // With the base, it takes the silence that an encoder puts in front of the sound from the times too.
        unsafe {
            (*decoder).pkt_timebase = base;
            (*decoder).thread_count = 0;
        }
        // SAFETY: the context was allocated for this codec.
        check(unsafe { ffi::avcodec_open2(decoder, codec, null_mut()) })?;
        Ok(track)
    }

    /// Hands a packet to the decoder, or null at the end.
    ///
    /// One that is broken is left out, as a player would.
    fn send(&mut self, packet: *const ffi::AVPacket) {
        // SAFETY: the decoder is open, and the packet is valid or null.
        let sent = unsafe { ffi::avcodec_send_packet(self.decoder, packet) };
        if sent < 0 {
            tracing::debug!(sent, "the video has a broken packet");
        }
    }

    /// Returns the next decoded frame, or `None` when it takes another packet first.
    fn receive(&mut self) -> Result<Option<Decoded>, MeasureError> {
        let mut frame = Frame::new()?;
        // SAFETY: the decoder is open and the frame is valid.
        if unsafe { ffi::avcodec_receive_frame(self.decoder, frame.0) } < 0 {
            return Ok(None);
        }
        let time = frame.get().best_effort_timestamp;
        let micros = ffi::AVRational {
            num: 1,
            den: 1_000_000,
        };
        if time == ffi::AV_NOPTS_VALUE {
            // Nothing says where it belongs.
            return self.receive();
        }
        // SAFETY: it only calculates.
        let at = unsafe { ffi::av_rescale_q(time, self.base, micros) }.saturating_sub(self.start);
        if !(-LONGEST..=LONGEST).contains(&at) {
            return Err(MeasureError::Unreadable("it is longer than an hour".into()));
        }
        // A code can be read from both halves of an interlaced picture together, and the scaler takes no other.
        frame.get_mut().flags &= !ffi::AV_FRAME_FLAG_INTERLACED;
        Ok(Some(Decoded { frame, at }))
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        // SAFETY: the context is valid, and nothing uses it after this.
        unsafe { ffi::avcodec_free_context(&raw mut self.decoder) };
    }
}

/// Turns pictures into small gray ones, whatever their format is.
struct Scaler(*mut ffi::SwsContext);

impl Scaler {
    fn new() -> Result<Self, MeasureError> {
        // SAFETY: it has no conditions.
        allocated(unsafe { ffi::sws_alloc_context() }).map(Self)
    }

    fn gray(&mut self, decoded: &Decoded, side: i32) -> Result<Option<Gray>, MeasureError> {
        let Decoded { frame, at } = decoded;
        let [plane, ..] = frame.get().data;
        if plane.is_null() {
            return Ok(None);
        }
        let (width, height) = (frame.get().width, frame.get().height);
        let largest = width.max(height);
        let fitted = |length: c_int| {
            if largest > side {
                (length * side / largest).max(1)
            } else {
                length
            }
        };
        let mut small = Frame::new()?;
        {
            let small = small.get_mut();
            small.width = fitted(width);
            small.height = fitted(height);
            small.format = ffi::AVPixelFormat::AV_PIX_FMT_GRAY8 as c_int;
        }
        // SAFETY: the frame has its size and format, as this needs.
        check(unsafe { ffi::av_frame_get_buffer(small.0, 0) })?;
        // SAFETY: both frames are valid, and the one to write has a buffer of its own.
        check(unsafe { ffi::sws_scale_frame(self.0, small.0, frame.0) })?;
        let small = small.get();
        let [data, ..] = small.data;
        let [stride, ..] = small.linesize;
        let sizes = [small.width, small.height, stride].map(usize::try_from);
        let [Ok(width), Ok(height), Ok(stride)] = sizes else {
            return Ok(None);
        };
        let mut pixels = Vec::with_capacity(width * height);
        for row in 0..height {
            // SAFETY: a gray picture has `height` rows of `width` bytes, each `stride` bytes after the last.
            pixels
                .extend_from_slice(unsafe { slice::from_raw_parts(data.add(row * stride), width) });
        }
        Ok(Some(Gray {
            at: *at,
            width,
            height,
            pixels,
        }))
    }
}

impl Drop for Scaler {
    fn drop(&mut self) {
        // SAFETY: the context is valid, and nothing uses it after this.
        unsafe { ffi::sws_free_context(&raw mut self.0) };
    }
}

/// Mixes sound of any format into one channel.
struct Mixer(*mut ffi::SwrContext);

impl Mixer {
    fn new() -> Result<Self, MeasureError> {
        // SAFETY: it has no conditions.
        allocated(unsafe { ffi::swr_alloc() }).map(Self)
    }

    /// Puts `decoded` where it belongs in `sound`.
    fn add(&mut self, decoded: &Decoded, sound: &mut Sound) -> Result<(), MeasureError> {
        let Decoded { frame, at } = decoded;
        let mut mono = Frame::new()?;
        {
            let mono = mono.get_mut();
            mono.sample_rate = frame.get().sample_rate;
            mono.format = ffi::AV_SAMPLE_FMT_FLT;
            // SAFETY: the layout is the frame's own, and empty.
            unsafe { ffi::av_channel_layout_default(&raw mut mono.ch_layout, 1) };
        }
        // SAFETY: both frames are valid, and the mixer sets itself up for them the first time.
        let convert = || unsafe { ffi::swr_convert_frame(self.0, mono.0, frame.0) };
        let mut converted = convert();
        if converted == ffi::AVERROR_INPUT_CHANGED {
            // SAFETY: the mixer is valid, and holds nothing back, as the rate stays the same.
            unsafe { ffi::swr_close(self.0) };
            converted = convert();
        }
        check(converted)?;
        let mono = mono.get();
        let [data, ..] = mono.data;
        let count = usize::try_from(mono.nb_samples).unwrap_or(0);
        if count == 0 || data.is_null() {
            return Ok(());
        }
        // SAFETY: a frame of one channel has all its samples in its first plane, four bytes each.
        let bytes = unsafe { slice::from_raw_parts(data, count * size_of::<f32>()) };
        let (samples, _) = bytes.as_chunks();
        let samples = samples.iter().copied().map(f32::from_ne_bytes);
        let rate = u32::try_from(mono.sample_rate).unwrap_or(0);
        if sound.rate != rate && !sound.samples.is_empty() {
            return Err(MeasureError::Unreadable(
                "its sound changes the rate".into(),
            ));
        }
        sound.rate = rate;
        let first = at * i64::from(sound.rate) / 1_000_000;
        // What lies before the time zero is not played.
        let skipped = usize::try_from(-first).unwrap_or(0);
        let first = usize::try_from(first).unwrap_or(0);
        let end = first + count.saturating_sub(skipped);
        if sound.samples.len() < end {
            sound.samples.resize(end, 0.0);
        }
        let places = sound.samples.iter_mut().skip(first);
        for (place, sample) in places.zip(samples.skip(skipped)) {
            *place = sample;
        }
        Ok(())
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        // SAFETY: the context is valid, and nothing uses it after this.
        unsafe { ffi::swr_free(&raw mut self.0) };
    }
}
