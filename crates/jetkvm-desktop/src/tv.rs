//! Shows the stream on a TV: hands the media of each session to a [`Cast`], while the user
//! wants one.

use std::sync::{Arc, OnceLock};

use color_eyre::eyre;
use etcetera::BaseStrategy as _;
use jetkvm_desktop_cast::{Cast, Codec, Event, Feed, Options, Picture, PinRequest, Sound, Status};
use jetkvm_desktop_client::audio::{AudioCodec, EncodedAudio};
use jetkvm_desktop_client::session::{EncodedFrame, Tap, VideoCodec};
use parking_lot::Mutex;
use winit::event_loop::EventLoopProxy;

use crate::UserEvent;
use crate::audio::codec::Decoder;

/// The name the TVs show.
const NAME: &str = "JetKVM";

/// This computer's identity to the TVs and the paired ones, in the folder the system has for
/// what programs keep.
const IDENTITY: &str = "jetkvm-desktop/tv.pem";

/// How streaming to TVs is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Off,
    /// It is on, and TVs can pair with it and play it.
    On(Status),
    /// It cannot run, and why.
    Failed(String),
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
            proxy,
        }
    }

    /// Returns what the sessions hand their media to.
    pub fn outlet(&self) -> Arc<Outlet> {
        Arc::clone(&self.outlet)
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
        let options = Options {
            name: NAME.into(),
            identity: etcetera::choose_base_strategy()?.data_dir().join(IDENTITY),
        };
        let mut decoder = None;
        let decode = move |packet, follows| decode(&mut decoder, &packet, follows);
        let wake = move |event| {
            if proxy.send_event(event).is_err() {
                tracing::debug!("the window closed before the TV's stream");
            }
        };
        let (cast, feed) = Cast::start(options, decode, move |event| {
            let state = match event {
                Event::KeyframeWanted => return wake(UserEvent::TvNeedsKeyframe),
                Event::On(status) => State::On(status),
                Event::Off => State::Off,
                Event::Failed(err) => failed(&err.into()),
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
            self.state = state;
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
/// The sessions call it on the task that reads the network, so it has no lock another thread
/// could hold.
#[derive(Debug, Default)]
pub struct Outlet {
    feed: OnceLock<Feed<EncodedAudio>>,
}

impl Tap for Outlet {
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

    fn audio(&self, packet: &EncodedAudio) {
        if let Some(feed) = self.feed.get() {
            feed.sound(packet.clone());
        }
    }
}

/// Decodes `packet` with the `decoder` of the one before, where it `follows` on that one for
/// the TV as well as for the JetKVM, and with a new one otherwise.
fn decode(decoder: &mut Option<Decoder>, packet: &EncodedAudio, follows: bool) -> Sound {
    decoder.take_if(|decoder| decoder.codec() != packet.codec || !packet.contiguous || !follows);
    let decoder = decoder.get_or_insert_with(|| Decoder::new(packet.codec));
    let mut samples = Vec::new();
    decoder.decode(&packet.data, &mut samples);
    Sound {
        samples,
        rate: match packet.codec {
            AudioCodec::G722 => 16_000,
            AudioCodec::Pcmu => 8_000,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::time::Instant;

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
        let afresh = decode(&mut None, &next, false).samples;

        let mut decoder = None;
        decode(&mut decoder, &loud, false);
        expect_that!(decode(&mut decoder, &next, true).samples, not(eq(&afresh)));
        decode(&mut decoder, &loud, true);
        expect_that!(decode(&mut decoder, &next, false).samples, eq(&afresh));
    }
}
