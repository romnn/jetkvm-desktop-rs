//! Shows the stream on a TV: hands the media of each session to a [`Cast`], while the user
//! wants one.

use std::path::PathBuf;
use std::sync::Arc;

use color_eyre::eyre;
use etcetera::BaseStrategy as _;
use jetkvm_desktop_cast::{Cast, Codec, Event, Feed, Options, Picture, Sound, Status};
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
    /// Dropping it ends the stream.
    cast: Option<Cast>,
    state: State,
    proxy: EventLoopProxy<UserEvent>,
}

impl Tv {
    pub fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            outlet: Arc::default(),
            cast: None,
            state: State::Off,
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

    pub fn switch(&mut self, on: bool) {
        *self.outlet.feed.lock() = None;
        self.cast = None;
        self.state = State::Off;
        if !on {
            return;
        }
        match self.start() {
            Ok(cast) => {
                *self.outlet.feed.lock() = Some(cast.feed());
                self.cast = Some(cast);
                self.state = State::On(Status::default());
            }
            Err(err) => self.fail(&err),
        }
    }

    fn start(&self) -> eyre::Result<Cast> {
        let identity: PathBuf = etcetera::choose_base_strategy()?.data_dir().join(IDENTITY);
        let proxy = self.proxy.clone();
        let options = Options {
            name: NAME.into(),
            identity,
        };
        let cast = Cast::start(options, move |event| {
            if proxy.send_event(UserEvent::Tv(event)).is_err() {
                tracing::debug!("the window closed before the TV's stream");
            }
        })?;
        Ok(cast)
    }

    /// Takes in what the stream reports; returns whether the TV needs a keyframe.
    pub fn on_event(&mut self, event: Event) -> bool {
        match event {
            Event::KeyframeWanted => return self.cast.is_some(),
            // A stream that was switched off may still report.
            Event::Status(status) if self.cast.is_some() => self.state = State::On(status),
            Event::Status(_) => {}
            Event::Failed(err) => {
                self.switch(false);
                self.fail(&err.into());
            }
        }
        false
    }

    fn fail(&mut self, err: &eyre::Report) {
        tracing::warn!("streaming to TVs failed: {err:#}");
        self.state = State::Failed(format!("{err:#}"));
    }

    pub fn enter_pin(&self, pin: String) {
        if let Some(cast) = &self.cast {
            cast.enter_pin(pin);
        }
    }

    pub fn forget_tvs(&self) {
        if let Some(cast) = &self.cast {
            cast.forget_tvs();
        }
    }
}

/// Where the sessions' media goes on its way to the TVs, whether or not there is a stream.
#[derive(Debug, Default)]
pub struct Outlet {
    feed: Mutex<Option<Feed>>,
    sound: Mutex<Option<Decoder>>,
}

impl Tap for Outlet {
    fn video(&self, unit: &EncodedFrame, contiguous: bool) {
        if let Some(feed) = &*self.feed.lock() {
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
        let feed = self.feed.lock();
        let Some(feed) = &*feed else {
            return;
        };
        let mut decoder = self.sound.lock();
        decoder.take_if(|decoder| decoder.codec() != packet.codec);
        let decoder = decoder.get_or_insert_with(|| Decoder::new(packet.codec));
        let mut samples = Vec::new();
        decoder.decode(&packet.data, &mut samples);
        feed.sound(Sound {
            samples,
            rate: match packet.codec {
                AudioCodec::G722 => 16_000,
                AudioCodec::Pcmu => 8_000,
            },
        });
    }
}
