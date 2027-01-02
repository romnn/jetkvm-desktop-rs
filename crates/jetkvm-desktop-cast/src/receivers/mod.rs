//! TVs that take the stream without an app, over AirPlay or Google Cast.
//!
//! Here this computer finds the TV and connects to it, which is the other way round than with
//! Moonlight.
//! [tvpipe](https://github.com/mitsuhiko/tvpipe) speaks both protocols, on threads of its own.
//! What of it can block for seconds, such as the end of a stream, runs beside the thread the
//! streams are played on.

mod attempt;
mod pairings;
mod times;

use std::cell::RefCell;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use jetkvm_desktop_cast_calibration::SoundLag;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, timeout};
use tvpipe::{Device, ErrorKind};

use crate::pictures::Pictures;
use crate::playback::Order;
use crate::receivers::attempt::Attempt;
use crate::refresh::Refresh;
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{FAREWELL, Failure, Show, Tv, TvError};

pub(crate) use pairings::Pairings;

/// How long the TVs have to answer each time they are looked for, and the pause after that.
///
/// The user may turn one on while they look at the list, so it has to appear soon.
const SEARCH: Duration = Duration::from_secs(2);
const SEARCH_PAUSE: Duration = Duration::from_secs(1);
/// How long a TV stays on the list after it answered last, as an answer can get lost.
const REMEMBERED: Duration = Duration::from_secs(30);

/// How far ahead tvpipe schedules the picture and the sound on a TV.
///
/// Left to itself, it schedules the picture 70 ms before the sound with AirPlay, except on an LG TV.
/// The shorter lead is the one it gives the sound of an Apple TV, and the longer one what an LG TV and
/// Google Cast get for both; any other TV gets that too, as tvpipe does not tell which ones are from LG.
const APPLE_TV_DELAY: Duration = Duration::from_millis(170);
const DELAY: Duration = Duration::from_millis(300);

/// The rate of the sound each protocol takes.
const AIRPLAY_RATE: u32 = 44_100;
const CAST_RATE: u32 = 48_000;

/// A TV that was found, and how to play on it.
#[derive(Debug, Clone)]
pub(crate) struct Receiver {
    pub(crate) tv: Tv,
    /// What names it to tvpipe as the one to play on.
    target: String,
    /// The rate of the sound it takes.
    rate: u32,
    delay: Duration,
    /// What it is to play.
    pub(crate) show: Show,
    /// Whether it wants a PIN before anything else: it shows one, and is not paired.
    wants_pin: bool,
}

impl Receiver {
    /// Reads what tvpipe found of a TV, or returns `None` for one that plays no video.
    fn new(device: &Device) -> Option<Self> {
        let name = device.name.clone();
        // Google Cast goes before AirPlay, and its address before its name, which several may
        // have.
        let cast = device.cast.as_ref().filter(|cast| cast.video);
        if let Some(cast) = cast
            && let Ok(address) = cast.endpoint.address.parse::<IpAddr>()
        {
            let address = SocketAddr::new(address, cast.endpoint.port);
            return Some(Self {
                tv: Tv {
                    id: cast.endpoint.instance.clone(),
                    name,
                },
                target: format!("cast:{address}"),
                rate: CAST_RATE,
                delay: DELAY,
                show: Show::Stream {
                    sound_lag: SoundLag::default(),
                },
                wants_pin: false,
            });
        }
        // Those with AirPlay have no name twice, and prove by their pairing who they are.
        let airplay = device.airplay.as_ref();
        let airplay = airplay.filter(|airplay| airplay.mirroring)?;
        let model = airplay.model.as_deref();
        let is_apple_tv = model.is_some_and(|model| model.starts_with("AppleTV"));
        Some(Self {
            target: format!("airplay:{name}"),
            tv: Tv {
                id: airplay.endpoint.instance.clone(),
                name,
            },
            rate: AIRPLAY_RATE,
            delay: if is_apple_tv { APPLE_TV_DELAY } else { DELAY },
            show: Show::Stream {
                sound_lag: SoundLag::default(),
            },
            wants_pin: airplay.pin && airplay.paired != Some(true),
        })
    }
}

/// A TV on the list, and when it answered last.
struct Listed {
    answered: Instant,
    receiver: Receiver,
}

/// The TVs that were found.
#[derive(Default)]
pub(crate) struct Found(RefCell<Vec<Listed>>);

impl Found {
    /// Returns how to play on `tv`, while it is on the list.
    pub(crate) fn get(&self, tv: &Tv) -> Option<Receiver> {
        let list = self.0.borrow();
        let listed = list.iter().find(|listed| listed.receiver.tv.id == tv.id)?;
        Some(listed.receiver.clone())
    }

    /// Looks for TVs again and again, and reports those there are.
    pub(crate) async fn search(&self, pairings: &Arc<Pairings>, report: &Report<'_>) -> Infallible {
        loop {
            let options = options(pairings);
            let answers = spawn_blocking(move || tvpipe::discover_with(&options, SEARCH)).await;
            let answers = match answers {
                Ok(Ok(answers)) => answers,
                Ok(Err(err)) => {
                    tracing::warn!(%err, "looking for TVs failed");
                    Vec::new()
                }
                Err(err) => {
                    tracing::error!(%err, "looking for TVs broke");
                    Vec::new()
                }
            };
            let tvs = self.take_in(&answers);
            report.change(|status| status.found = tvs);
            tokio::time::sleep(SEARCH_PAUSE).await;
        }
    }

    /// Puts those that answered on the list, takes off those that have not for a while, and
    /// returns who is on it.
    fn take_in(&self, answers: &[Device]) -> Vec<Tv> {
        let now = Instant::now();
        let mut list = self.0.borrow_mut();
        list.retain(|listed| now - listed.answered < REMEMBERED);
        for receiver in answers.iter().filter_map(Receiver::new) {
            list.retain(|listed| listed.receiver.tv.id != receiver.tv.id);
            list.push(Listed {
                answered: now,
                receiver,
            });
        }
        list.sort_by(|one, other| {
            let (one, other) = (&one.receiver.tv, &other.receiver.tv);
            (&one.name, &one.id).cmp(&(&other.name, &other.id))
        });
        let tvs = list.iter().map(|listed| listed.receiver.tv.clone());
        tvs.collect()
    }

    #[cfg(test)]
    pub(crate) fn add_for_test(&self, name: &str) -> Tv {
        let tv = Tv {
            id: name.into(),
            name: name.into(),
        };
        self.0.borrow_mut().push(Listed {
            answered: Instant::now(),
            receiver: Receiver {
                tv: tv.clone(),
                target: format!("airplay:{name}"),
                rate: AIRPLAY_RATE,
                delay: DELAY,
                show: Show::Stream {
                    sound_lag: SoundLag::default(),
                },
                wants_pin: false,
            },
        });
        tv
    }

    /// Notes that `tv` is paired, which the next search finds out too.
    fn note_paired(&self, tv: &Tv) {
        let mut list = self.0.borrow_mut();
        let listed = list
            .iter_mut()
            .find(|listed| listed.receiver.tv.id == tv.id);
        if let Some(listed) = listed {
            listed.receiver.wants_pin = false;
        }
    }
}

/// What tvpipe needs to know for one call, with the pairings as they are until the user forgets
/// the TVs.
fn options(pairings: &Arc<Pairings>) -> tvpipe::Options {
    tvpipe::Options::new()
        .storage(pairings.storage())
        .reconnect(Duration::ZERO)
}

/// How what ran beside the thread ended, unless it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    Done,
    /// A stream got pictures of another format than it began with, which need a new one.
    NewFormat,
}

/// What plays the stream on the TVs that were found.
pub(crate) struct Receivers {
    pairings: Arc<Pairings>,
    stream: Option<tvpipe::Stream>,
    /// The pairing, or the end of a stream, that runs beside this thread.
    ///
    /// The next one waits for it, so that no two write the pairings or are on the TV at once.
    work: Option<JoinHandle<Result<Ended, TvError>>>,
}

impl Receivers {
    pub(crate) fn new(pairings: Arc<Pairings>) -> Self {
        Self {
            pairings,
            stream: None,
            work: None,
        }
    }

    /// Plays the stream on the TV of `receiver` to its end, and returns the order that ended
    /// it, if one did.
    pub(crate) async fn play<P>(
        &mut self,
        receiver: Receiver,
        found: &Found,
        report: &Report<'_>,
        orders: &mut mpsc::UnboundedReceiver<Order>,
        pictures: &mut Pictures,
        sounds: &mut Sounds<P>,
    ) -> Option<Order> {
        report.connect(&receiver.tv, matches!(receiver.show, Show::Test { .. }));
        let mut attempt = Attempt {
            receivers: self,
            receiver: &receiver,
            found,
            report,
            refresh: Refresh::new(),
        };
        let order = tokio::select! {
            // First, so that nothing goes on for a TV when all is over.
            biased;
            order = orders.recv() => order,
            ended = attempt.run(pictures, sounds) => {
                if let Err(reason) = ended {
                    let tv = receiver.tv.name.clone();
                    tracing::warn!(tv, %reason, "the TV does not play the stream");
                    report.fail(Failure { tv, reason });
                }
                None
            }
        };
        self.end_stream();
        // Whichever TV plays next has the pictures to itself from here on, and a slow one hears
        // of its end beside that.
        timeout(FAREWELL, self.finish_work()).await.ok();
        order
    }

    /// Ends the stream beside this thread, as that takes as long as the TV needs to answer.
    fn end_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            self.work = Some(spawn_blocking(move || {
                let played = stream.started().is_some();
                let Err(err) = stream.stop() else {
                    return Ok(Ended::Done);
                };
                match err.kind() {
                    // Before it plays, this is about what the TV takes.
                    ErrorKind::Unsupported if played => Ok(Ended::NewFormat),
                    // tvpipe ends with this whichever way it lost a TV that played.
                    ErrorKind::Protocol if played => Err(TvError::Gone),
                    _ => Err(TvError::new(&err)),
                }
            }));
        }
    }

    /// Waits until nothing runs beside this thread any more, and returns how it ended.
    async fn finish_work(&mut self) -> Result<Ended, TvError> {
        let Some(work) = &mut self.work else {
            return Ok(Ended::Done);
        };
        let ended = work.await;
        self.work = None;
        ended.unwrap_or_else(|err| Err(TvError::Other(err.to_string())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use indoc::indoc;

    /// A TV with Google Cast is named to tvpipe by its address, also when that is one of IPv6,
    /// and one with AirPlay by its name.
    #[test]
    fn a_tv_is_named_by_what_tells_it_from_the_others() -> googletest::Result<()> {
        let cast = Device::from_json(indoc! {r#"
            {
                "name": "Kitchen",
                "addresses": ["2001:db8::7"],
                "cast": {
                    "instance": "Chromecast-1234._googlecast._tcp.local",
                    "host": "kitchen.local",
                    "port": 8009,
                    "address": "2001:db8::7",
                    "video": true
                },
                "airplay": {
                    "instance": "Kitchen._airplay._tcp.local",
                    "host": "kitchen.local",
                    "port": 7000,
                    "address": "192.0.2.7",
                    "mirroring": true,
                    "pin": true
                }
            }
        "#})?;
        let receiver = Receiver::new(&cast).or_fail()?;
        assert_that!(receiver.target, eq("cast:[2001:db8::7]:8009"));
        assert_that!(receiver.tv.id, eq("Chromecast-1234._googlecast._tcp.local"));
        assert_that!(receiver.wants_pin, eq(false));
        assert_that!(receiver.delay, eq(DELAY));

        let airplay = |paired: &str| {
            Device::from_json(
                &indoc! {r#"
                {
                    "name": "Living Room",
                    "addresses": ["192.0.2.8"],
                    "cast": {
                        "instance": "Speaker-5678._googlecast._tcp.local",
                        "host": "living-room.local",
                        "port": 8009,
                        "address": "192.0.2.8",
                        "video": false
                    },
                    "airplay": {
                        "instance": "Living Room._airplay._tcp.local",
                        "host": "living-room.local",
                        "port": 7000,
                        "address": "192.0.2.8",
                        "model": "AppleTV14,1",
                        "mirroring": true,
                        "pin": true,
                        "paired": PAIRED
                    }
                }
            "#}
                .replace("PAIRED", paired),
            )
        };
        let receiver = Receiver::new(&airplay("false")?).or_fail()?;
        assert_that!(receiver.target, eq("airplay:Living Room"));
        assert_that!(receiver.tv.id, eq("Living Room._airplay._tcp.local"));
        assert_that!(receiver.wants_pin, eq(true));
        assert_that!(receiver.delay, eq(APPLE_TV_DELAY));
        let receiver = Receiver::new(&airplay("true")?).or_fail()?;
        assert_that!(receiver.wants_pin, eq(false));
        Ok(())
    }

    /// A TV that was paired a moment ago is not asked for a PIN again, though the search that
    /// knows of the pairing has not run yet; and one that only plays sound is not on the list.
    #[tokio::test(start_paused = true)]
    async fn the_list_knows_a_tv_that_was_just_paired() -> googletest::Result<()> {
        let tv = Device::from_json(indoc! {r#"
            {
                "name": "Living Room",
                "addresses": ["192.0.2.8"],
                "airplay": {
                    "instance": "Living Room._airplay._tcp.local",
                    "host": "living-room.local",
                    "port": 7000,
                    "address": "192.0.2.8",
                    "mirroring": true,
                    "pin": true,
                    "paired": false
                }
            }
        "#})?;
        let speaker = Device::from_json(indoc! {r#"
            {
                "name": "Speaker",
                "addresses": ["192.0.2.9"],
                "airplay": {
                    "instance": "Speaker._airplay._tcp.local",
                    "host": "speaker.local",
                    "port": 7000,
                    "address": "192.0.2.9",
                    "mirroring": false
                }
            }
        "#})?;
        let found = Found::default();
        let tvs = found.take_in(&[speaker, tv]);
        let [tv] = tvs.as_slice() else {
            return fail!("{tvs:?} is not the one TV");
        };
        assert_that!(found.get(tv).or_fail()?.wants_pin, eq(true));
        found.note_paired(tv);
        assert_that!(found.get(tv).or_fail()?.wants_pin, eq(false));

        // It leaves the list when it has not answered for a while.
        tokio::time::advance(REMEMBERED).await;
        assert_that!(found.take_in(&[]), is_empty());
        assert_that!(found.get(tv).is_none(), eq(true));
        Ok(())
    }
}
