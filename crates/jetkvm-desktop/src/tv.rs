//! Shows the stream on a TV: hands the media of each session to a [`Cast`], while the user
//! wants one.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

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
    /// Started the first time it is switched on.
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
        if on && self.cast.is_none() {
            match self.start() {
                Ok(cast) => self.cast = Some(cast),
                Err(err) => return self.fail(&err),
            }
        }
        self.state = if on {
            State::On(Status::default())
        } else {
            State::Off
        };
        self.outlet.on.store(on, Ordering::Relaxed);
        if let Some(cast) = &self.cast {
            cast.switch(on);
        }
    }

    fn start(&self) -> eyre::Result<Cast> {
        let proxy = self.proxy.clone();
        let options = Options {
            name: NAME.into(),
            identity: etcetera::choose_base_strategy()?.data_dir().join(IDENTITY),
        };
        let cast = Cast::start(options, move |event| {
            if proxy.send_event(UserEvent::Tv(event)).is_err() {
                tracing::debug!("the window closed before the TV's stream");
            }
        })?;
        self.outlet.feed.get_or_init(|| cast.feed());
        Ok(cast)
    }

    /// Takes in what the stream reports; returns whether the TV needs a keyframe.
    pub fn on_event(&mut self, event: Event) -> bool {
        match event {
            Event::KeyframeWanted => return matches!(self.state, State::On(_)),
            Event::Status(status) => {
                // One that was just switched off may still report.
                if let State::On(shown) = &mut self.state {
                    *shown = status;
                }
            }
            Event::Failed(err) => self.fail(&err.into()),
        }
        false
    }

    fn fail(&mut self, err: &eyre::Report) {
        tracing::warn!("streaming to TVs failed: {err:#}");
        self.outlet.on.store(false, Ordering::Relaxed);
        self.state = State::Failed(format!("{err:#}"));
    }

    pub fn enter_pin(&self, tv: IpAddr, pin: String) {
        if let Some(cast) = &self.cast {
            cast.enter_pin(tv, pin);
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

/// Where the sessions' media goes on its way to the TVs, whether or not there is a stream.
///
/// The sessions call it on the task that reads the network, so it has no lock another thread
/// could hold.
#[derive(Debug, Default)]
pub struct Outlet {
    on: AtomicBool,
    feed: OnceLock<Feed>,
    /// Used by the thread of the [`Cast`] alone.
    sound: Arc<Mutex<Option<Decoder>>>,
}

impl Outlet {
    fn feed(&self) -> Option<&Feed> {
        self.feed.get().filter(|_| self.on.load(Ordering::Relaxed))
    }
}

impl Tap for Outlet {
    fn video(&self, unit: &EncodedFrame, contiguous: bool) {
        if let Some(feed) = self.feed() {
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
        if let Some(feed) = self.feed() {
            let (packet, decoder) = (packet.clone(), Arc::clone(&self.sound));
            feed.sound(move || decode(&packet, &mut decoder.lock()));
        }
    }
}

/// Decodes `packet` with the `decoder` of the one before.
fn decode(packet: &EncodedAudio, decoder: &mut Option<Decoder>) -> Sound {
    decoder.take_if(|decoder| decoder.codec() != packet.codec || !packet.contiguous);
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
