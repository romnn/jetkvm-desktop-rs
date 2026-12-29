//! Shows the stream on a TV: hands the media of each session to a [`Cast`], while the user
//! wants one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use color_eyre::eyre;
use jetkvm_desktop_cast::{
    Cast, Codec, Event, Feed, Options, Picture, PinRequest, Sound, Stage, Status, Tv as Device,
};
use jetkvm_desktop_client::audio::EncodedAudio;
use jetkvm_desktop_client::session::{EncodedFrame, Tap, VideoCodec};
use parking_lot::Mutex;
use tokio::sync::watch;
use winit::event_loop::EventLoopProxy;

use crate::audio::codec::Decoder;
use crate::audio::resample::Resampler;
use crate::pairing::Folder;
use crate::{NAME, UserEvent};

/// This computer's identity to the TVs and the paired ones, in the [`Folder`] of this program, and the
/// folder there for the same of the TVs that need no app.
const IDENTITY: &str = "tv.pem";
const PAIRINGS: &str = "tvs";

/// How streaming to TVs is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Off,
    /// It is on, but no TV can play it yet, and why.
    Waiting(String),
    /// It is on, and TVs can pair with it and play it.
    On(Status),
    /// It cannot run, and why.
    Failed(String),
}

impl State {
    /// Returns when the picture was received from which on a TV plays the stream, if one does.
    pub fn plays_from(&self) -> Option<Instant> {
        let Self::On(status) = self else {
            return None;
        };
        let playing = status.playing.as_ref()?;
        playing.from.filter(|_| playing.stage == Stage::Streaming)
    }
}

/// What the connection has to do with the TVs.
pub struct Link {
    /// Where the sessions hand their media.
    pub outlet: Arc<Outlet>,
    /// Whether the sessions have to have H.264.
    pub needs_h264: watch::Receiver<bool>,
}

/// Streaming to TVs, on or off.
pub struct Tv {
    outlet: Arc<Outlet>,
    /// Started the first time it is switched on.
    cast: Option<Cast>,
    /// Whether the user wants it on, which only the user changes.
    wanted: bool,
    /// How it is doing, which only the thread of the [`Cast`] tells.
    state: State,
    /// What that thread told last, until the window has looked at it.
    news: Arc<Mutex<Option<State>>>,
    /// Why the TVs the user wanted to forget are still paired, if they are.
    unforgotten: Option<String>,
    /// Whether the TV that plays needs H.264.
    needs_h264: watch::Sender<bool>,
    proxy: EventLoopProxy<UserEvent>,
}

impl Tv {
    pub fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            outlet: Arc::default(),
            cast: None,
            wanted: false,
            state: State::Off,
            news: Arc::default(),
            unforgotten: None,
            needs_h264: watch::Sender::new(false),
            proxy,
        }
    }

    /// Returns what the connection has to do with the TVs.
    pub fn link(&self) -> Link {
        Link {
            outlet: Arc::clone(&self.outlet),
            needs_h264: self.needs_h264.subscribe(),
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// Whether its switch is on: the user wants it, and it has not failed since.
    ///
    /// After a failure, switching it on tries again.
    pub fn is_switched_on(&self) -> bool {
        self.wanted && !matches!(self.state, State::Failed(_))
    }

    pub fn switch(&mut self, on: bool) {
        self.wanted = on;
        if on && self.cast.is_none() {
            match self.start() {
                Ok(cast) => self.cast = Some(cast),
                Err(err) => self.state = failed(&err),
            }
        }
        if let Some(cast) = &self.cast {
            cast.switch(on);
        }
    }

    fn start(&self) -> eyre::Result<Cast> {
        let (news, proxy) = (Arc::clone(&self.news), self.proxy.clone());
        let folder = Folder::of_user()?;
        let kept = folder.open()?;
        let options = Options {
            name: NAME.into(),
            identity: kept.join(IDENTITY),
            pairings: kept.join(PAIRINGS),
        };
        let mut decoding = Decoding::default();
        let decode = move |packet, follows, rate| decoding.decode(&packet, follows, rate);
        let wake = move |event| {
            if proxy.send_event(event).is_err() {
                tracing::debug!("the window closed before the TV's stream");
            }
        };
        let (cast, feed) = Cast::start(options, decode, move |event| {
            let state = match event {
                Event::KeyframeWanted => return wake(UserEvent::TvNeedsKeyframe),
                Event::Forgot(outcome) => return wake(UserEvent::TvsForgotten(outcome)),
                Event::On(status) => State::On(status),
                Event::Waiting(err) => State::Waiting(err.to_string()),
                Event::Off => State::Off,
            };
            // One wake-up is enough for all the window has not looked at yet.
            if news.lock().replace(state).is_none() {
                wake(UserEvent::TvNews);
            }
        })?;
        if self.outlet.feed.set(feed).is_err() {
            tracing::error!("the media for the TVs already has a way there");
        }
        Ok(cast)
    }

    /// Looks at what the thread told last.
    pub fn take_news(&mut self) {
        if let Some(state) = self.news.lock().take() {
            let playing = match &state {
                State::On(status) => status.playing.as_ref(),
                State::Off | State::Waiting(_) | State::Failed(_) => None,
            };
            self.outlet.watched.send_replace(playing.is_some());
            let needed = playing.is_some_and(|playing| playing.needs_h264);
            self.needs_h264.send_replace(needed);
            self.state = state;
        }
    }

    /// Why the TVs the user wanted to forget are still paired, if they are.
    pub fn unforgotten(&self) -> Option<&str> {
        self.unforgotten.as_deref()
    }

    /// Notes whether the TVs are forgotten.
    pub fn on_forgotten(&mut self, outcome: Result<(), String>) {
        self.unforgotten = outcome.err();
    }

    pub fn play(&self, tv: Device) {
        if let Some(cast) = &self.cast {
            cast.play(tv);
        }
    }

    pub fn stop(&self) {
        if let Some(cast) = &self.cast {
            cast.stop();
        }
    }

    pub fn enter_pin(&self, request: PinRequest, pin: String) {
        if let Some(cast) = &self.cast {
            cast.enter_pin(request, pin);
        }
    }

    pub fn forget_tvs(&self) {
        if let Some(cast) = &self.cast {
            cast.forget_tvs();
        }
    }

    /// Ends the stream for good, and waits a moment for the TV to hear that.
    pub fn end(&mut self) {
        self.cast = None;
    }
}

fn failed(err: &eyre::Report) -> State {
    tracing::warn!("streaming to TVs failed: {err:#}");
    State::Failed(format!("{err:#}"))
}

/// Where the sessions' media goes on its way to the TVs, once there is a [`Cast`].
///
/// The sessions call it on the task that reads the network, so handing media over takes no lock that
/// another thread could hold.
#[derive(Debug, Default)]
pub struct Outlet {
    feed: OnceLock<Feed<EncodedAudio>>,
    /// Whether a TV plays the stream, or is about to.
    pub watched: watch::Sender<bool>,
}

impl Outlet {
    fn video(&self, unit: &EncodedFrame, contiguous: bool) {
        if let Some(feed) = self.feed.get() {
            feed.picture(Picture {
                codec: match unit.codec {
                    VideoCodec::H264 => Codec::H264,
                    VideoCodec::H265 => Codec::H265,
                },
                data: Arc::clone(&unit.data),
                keyframe: unit.keyframe,
                contiguous,
                received: unit.received,
            });
        }
    }

    fn audio(&self, packet: &EncodedAudio, contiguous: bool) {
        if let Some(feed) = self.feed.get() {
            feed.sound(EncodedAudio {
                contiguous,
                ..packet.clone()
            });
        }
    }
}

/// Hands the media of one session to the TVs while it is the one in use.
#[derive(Debug)]
pub struct SessionTap {
    outlet: Arc<Outlet>,
    in_use: AtomicBool,
    /// Whether this session has handed over a picture already.
    video_started: AtomicBool,
    /// Whether it has handed over sound already.
    audio_started: AtomicBool,
}

impl SessionTap {
    pub fn new(outlet: Arc<Outlet>) -> Self {
        Self {
            outlet,
            in_use: AtomicBool::new(false),
            video_started: AtomicBool::new(false),
            audio_started: AtomicBool::new(false),
        }
    }

    pub fn set_in_use(&self, in_use: bool) {
        self.in_use.store(in_use, Ordering::Relaxed);
    }

    /// Whether a TV plays the stream, or is about to.
    pub fn is_watched(&self) -> bool {
        *self.outlet.watched.borrow()
    }
}

impl Tap for SessionTap {
    fn video(&self, unit: &EncodedFrame, contiguous: bool) {
        if self.in_use.load(Ordering::Relaxed) {
            let follows = self.video_started.swap(true, Ordering::Relaxed);
            self.outlet.video(unit, contiguous && follows);
        }
    }

    fn audio(&self, packet: &EncodedAudio) {
        if self.in_use.load(Ordering::Relaxed) {
            let follows = self.audio_started.swap(true, Ordering::Relaxed);
            self.outlet.audio(packet, packet.contiguous && follows);
        }
    }
}

/// Decodes the sound for the TV.
#[derive(Default)]
struct Decoding {
    decoder: Option<Decoder>,
    resampler: Option<(Rates, Resampler)>,
}

/// The rate of the codec, and the one the TV takes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Rates {
    codec: u32,
    tv: u32,
}

impl Decoding {
    /// Decodes `packet` with the decoder of the one before, where it `follows` on that one for
    /// the TV as well as for the JetKVM, and with a new one otherwise.
    ///
    /// The samples have the `rate` the TV takes, if it takes only one.
    fn decode(&mut self, packet: &EncodedAudio, follows: bool, rate: Option<u32>) -> Sound {
        let codec = packet.codec;
        if !packet.contiguous || !follows {
            *self = Self::default();
        }
        self.decoder.take_if(|decoder| decoder.codec() != codec);
        let decoder = self.decoder.get_or_insert_with(|| Decoder::new(codec));
        let mut frames = Vec::new();
        decoder.decode(&packet.data, &mut frames);
        let own = codec.sample_rate();
        let Some(rate) = rate.filter(|&rate| rate != own) else {
            let samples = frames.into_iter().map(mono).collect();
            return Sound { samples, rate: own };
        };
        let rates = Rates {
            codec: own,
            tv: rate,
        };
        Sound {
            samples: self.resample(&frames, rates),
            rate,
        }
    }

    /// Converts `frames`, which are silence when there is no resampler for the `rates`.
    fn resample(&mut self, frames: &[[f32; 2]], rates: Rates) -> Vec<f32> {
        self.resampler.take_if(|(known, _)| *known != rates);
        if self.resampler.is_none() {
            self.resampler = Resampler::new(rates.codec, rates.tv)
                .inspect_err(|err| tracing::error!(%err, "the TV gets no sound"))
                .ok()
                .map(|resampler| (rates, resampler));
        }
        let mut converted = Vec::new();
        if let Some((_, resampler)) = &mut self.resampler {
            resampler.process(frames, |frame| converted.push(mono(frame)));
        }
        converted
    }
}

/// Both sides of `frame` in one channel.
fn mono([left, right]: [f32; 2]) -> f32 {
    f32::midpoint(left, right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use jetkvm_desktop_client::audio::AudioCodec;

    /// G.722 predicts each packet from the one before, so a packet the TV gets after others
    /// were left out is decoded as the first of a stream is.
    #[gtest]
    fn sound_starts_anew_after_what_the_tv_missed() {
        let packet = |fill: u8| EncodedAudio {
            codec: AudioCodec::G722,
            data: (0..160).map(|index| fill.wrapping_mul(index)).collect(),
            position: 0,
            contiguous: true,
            received: Instant::now(),
        };
        let (loud, next) = (packet(37), packet(3));
        let afresh = Decoding::default().decode(&next, false, None).samples;

        let mut decoding = Decoding::default();
        decoding.decode(&loud, false, None);
        expect_that!(decoding.decode(&next, true, None).samples, not(eq(&afresh)));
        decoding.decode(&loud, true, None);
        expect_that!(decoding.decode(&next, false, None).samples, eq(&afresh));
    }

    /// A TV that takes one rate only gets as much sound at that as there was at the codec's, and
    /// what the codec has if that is the same.
    #[gtest]
    fn sound_has_the_rate_the_tv_takes() {
        for (codec, bytes) in [(AudioCodec::G722, 160), (AudioCodec::Pcmu, 160)] {
            for rate in [44_100, 48_000] {
                let mut decoding = Decoding::default();
                let samples: usize = (0..50)
                    .map(|_| EncodedAudio {
                        codec,
                        data: (0..bytes).collect(),
                        position: 0,
                        contiguous: true,
                        received: Instant::now(),
                    })
                    .map(|packet| decoding.decode(&packet, true, Some(rate)).samples.len())
                    .sum();
                let expected = usize::try_from(rate).unwrap();
                expect_that!(samples.abs_diff(expected), lt(100));
            }

            let packet = EncodedAudio {
                codec,
                data: (0..bytes).collect(),
                position: 0,
                contiguous: true,
                received: Instant::now(),
            };
            let decode = |rate| Decoding::default().decode(&packet, true, rate).samples;
            expect_that!(decode(Some(codec.sample_rate())), eq(&decode(None)));
        }
    }
}
