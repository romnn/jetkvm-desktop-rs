//! The two ways to a target, and which of them is in use.
//!
//! Straight to OS Services on the target is the fast way, and through the JetKVM the one that
//! always works.
//! One way carries the picture and all input at a time.
//! See [ADR 26](../../../adr/0026-one-way-to-the-target-is-in-use.md).

use std::sync::Arc;
use std::time::Duration;

use jetkvm_desktop_client::discovery::Kind;
use jetkvm_desktop_client::session::Session;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::audio::{AudioWorker, SessionAudio, Sound};
use crate::displays::Displays;
use crate::pipeline::{DecoderAttempt, DecoderOutput, DecoderWorker};
use crate::tv::SessionTap;
use crate::{UserEvent, WindowProxy};

/// How long the JetKVM's picture waits at the start for the direct way, which then need not
/// replace it a moment later.
const PATIENCE: Duration = Duration::from_secs(2);

/// A way to the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// To OS Services on the target, beside its JetKVM.
    Direct,
    /// Through the JetKVM, or to OS Services on a target without one, which speaks the same
    /// protocol.
    JetKvm,
}

impl Way {
    /// Whether to keep a session on this way: OS Services does no work for a user who chose the
    /// JetKVM.
    pub fn is_wanted(self, preference: Preference) -> bool {
        self == Self::JetKvm || preference == Preference::Automatic
    }
}

/// Which way the user wants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Preference {
    /// The direct way whenever it works.
    #[default]
    Automatic,
    /// The JetKVM, until the user changes it.
    JetKvm,
}

/// Something of each way.
#[derive(Debug, Clone, Copy, Default)]
pub struct ByWay<T> {
    pub direct: T,
    pub jetkvm: T,
}

impl<T> ByWay<T> {
    pub fn of(&self, way: Way) -> &T {
        match way {
            Way::Direct => &self.direct,
            Way::JetKvm => &self.jetkvm,
        }
    }

    pub fn of_mut(&mut self, way: Way) -> &mut T {
        match way {
            Way::Direct => &mut self.direct,
            Way::JetKvm => &mut self.jetkvm,
        }
    }
}

/// What a connection tells the [`Switch`].
pub enum News {
    /// The session of this way can be put in use.
    Ready(Way, Box<Standby>),
    /// The session of this way takes input from now on.
    InputReady(Way),
    /// An attempt at a session on this way ended, whether or not there was one.
    Ended(Way),
    /// There is no session on this way until the user has answered a question.
    Asking(Way),
    /// They have, and the connection goes on.
    Answered(Way),
}

/// A session that can be put in use, and what goes with it.
pub struct Standby {
    pub session: Session,
    /// Where its pictures go.
    pub output: Arc<DecoderOutput>,
    /// Its video and what is to decode it, unless that does already.
    pub video: Option<(Arc<DecoderWorker>, DecoderAttempt)>,
    /// Its sound, unless the app is to play none.
    pub sound: Option<Sound>,
    pub tap: Arc<SessionTap>,
    /// Which display it shows.
    pub displays: Displays,
    pub input_ready: bool,
}

/// Puts one session at a time in use: hands it and its pictures to the window, its sound to the
/// player, and both to the TVs.
///
/// A session that has to make room is closed first, and the next one waits for its end.
/// So the target has let go of every key and button before the next one takes input, and never do
/// two feed the TVs or the window.
pub struct Switch {
    /// `None` when the app is to play no sound.
    player: Option<AudioWorker>,
    window: WindowProxy,
    standby: ByWay<Option<Standby>>,
    active: Option<Active>,
    /// Tells the connections which way is in use.
    in_use: watch::Sender<Option<Way>>,
}

/// The session in use.
struct Active {
    way: Way,
    session: Session,
    tap: Arc<SessionTap>,
    /// What its audio player reports.
    audio: Arc<SessionAudio>,
    /// Whether it was closed to make room.
    leaving: bool,
}

impl Active {
    /// Lets nothing more of the session reach the `player` and the TVs.
    fn silence(&self, player: Option<&AudioWorker>) {
        self.tap.set_in_use(false);
        if let Some(player) = player {
            player.end(&self.audio);
        }
    }
}

impl Switch {
    pub fn new(
        player: Option<AudioWorker>,
        window: WindowProxy,
        in_use: watch::Sender<Option<Way>>,
    ) -> Self {
        Self {
            player,
            window,
            standby: ByWay::default(),
            active: None,
            in_use,
        }
    }

    /// Follows the connections' `news` and the user's `preference` until the user leaves the computer, by when
    /// nothing of it reaches the player and the TVs; with `both` ways, it is patient at the start.
    pub async fn run(
        mut self,
        mut news: mpsc::UnboundedReceiver<News>,
        mut preference: watch::Receiver<Preference>,
        both: bool,
    ) {
        let patience = tokio::time::sleep(PATIENCE);
        tokio::pin!(patience);
        let mut patient = both;
        // Without a way in use, the JetKVM's waits as long as a question is there, or else two people would
        // control the target at once.
        let mut asking = false;
        loop {
            self.settle(*preference.borrow_and_update(), patient || asking);
            // The first way in use, whichever it is, ends the wait for the direct one.
            patient &= self.active.is_none();
            tokio::select! {
                news = news.recv() => match news {
                    Some(News::Ready(way, standby)) => {
                        *self.standby.of_mut(way) = Some(*standby);
                    }
                    Some(News::Asking(way)) => {
                        asking = way == Way::Direct && self.active.is_none();
                    }
                    Some(News::Answered(way)) => {
                        asking &= way != Way::Direct;
                        // The direct one has as long as at the start.
                        patient = both && self.active.is_none();
                        patience.as_mut().reset(Instant::now() + PATIENCE);
                    }
                    Some(News::InputReady(way)) => self.input_ready(way),
                    Some(News::Ended(way)) => {
                        // A direct way that failed is not worth waiting for.
                        patient &= way != Way::Direct;
                        asking &= way != Way::Direct;
                        self.ended(way);
                    }
                    None => return,
                },
                changed = preference.changed() => if changed.is_err() {
                    if let Some(active) = &self.active {
                        active.silence(self.player.as_ref());
                    }
                    return;
                },
                () = &mut patience, if patient => patient = false,
            }
        }
    }

    /// Goes one step towards the way that should be in use.
    fn settle(&mut self, preference: Preference, patient: bool) {
        let up = |way| {
            let active = self.active.as_ref();
            self.standby.of(way).is_some()
                || active.is_some_and(|active| active.way == way && !active.leaving)
        };
        let up = ByWay {
            direct: up(Way::Direct),
            jetkvm: up(Way::JetKvm),
        };
        let wanted = choose(up, preference, patient);
        if let Some(active) = &mut self.active {
            if wanted != Some(active.way) && !active.leaving {
                active.leaving = true;
                active.session.close();
                active.silence(self.player.as_ref());
            }
        } else if let Some(way) = wanted
            && let Some(standby) = self.standby.of_mut(way).take()
        {
            self.put_in_use(way, standby);
        }
    }

    fn put_in_use(&mut self, way: Way, standby: Standby) {
        // Without a JetKVM, the computer has that way.
        tracing::info!(to = ?standby.session.kind(), "the way to the target is in use");
        let Standby {
            session,
            output,
            video,
            sound,
            tap,
            displays,
            input_ready,
        } = standby;
        let audio = sound
            .as_ref()
            .map(|sound| Arc::clone(&sound.shared))
            .unwrap_or_default();
        if self.player.is_some() && sound.is_some() {
            audio.enable_playback();
        }
        if session.kind() == Kind::Computer && (sound.is_some() || session.voice_codec().is_some())
        {
            audio.awaits_claim();
            let (session, audio, window) =
                (session.clone(), Arc::clone(&audio), self.window.clone());
            tokio::spawn(async move { audio.own(&session, &window).await });
        }
        self.window.tell(UserEvent::Session {
            way,
            session: session.clone(),
            input_ready,
            output,
            audio: Arc::clone(&audio),
            displays,
        });
        if let (Some(player), Some(sound)) = (&self.player, sound) {
            player.play(sound);
        }
        tap.set_in_use(true);
        match video {
            Some((decoder, video)) => decoder.attach(video),
            // Its decoder has asked for the keyframe it began with, which no TV got.
            None if tap.is_watched() => session.request_keyframe(),
            None => {}
        }
        self.in_use.send_replace(Some(way));
        self.active = Some(Active {
            way,
            session,
            tap,
            audio,
            leaving: false,
        });
    }

    fn input_ready(&mut self, way: Way) {
        if let Some(standby) = self.standby.of_mut(way) {
            standby.input_ready = true;
        } else if self.active.as_ref().is_some_and(|it| it.way == way) {
            self.window.tell(UserEvent::InputReady);
        }
    }

    fn ended(&mut self, way: Way) {
        *self.standby.of_mut(way) = None;
        if let Some(active) = self.active.take_if(|active| active.way == way) {
            active.silence(self.player.as_ref());
            self.in_use.send_replace(None);
            self.window.tell(UserEvent::SessionEnded);
        }
    }
}

/// Returns the way to use, of those that are `up`: the direct one unless the user prefers the
/// JetKVM, which is held back while `patient`.
fn choose(up: ByWay<bool>, preference: Preference, patient: bool) -> Option<Way> {
    let automatic = preference == Preference::Automatic;
    if up.direct && automatic {
        Some(Way::Direct)
    } else if up.jetkvm && !(patient && automatic) {
        Some(Way::JetKvm)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A way in use is always up, and the direct one is only used while the user leaves the
    /// choice to the app.
    #[gtest]
    fn the_way_in_use_is_up_and_wanted() {
        use Preference::{Automatic, JetKvm};
        let both = ByWay {
            direct: true,
            jetkvm: true,
        };
        let direct = ByWay {
            jetkvm: false,
            ..both
        };
        let jetkvm = ByWay {
            direct: false,
            ..both
        };
        let none = ByWay::default();
        for (up, preference, patient, way) in [
            (both, Automatic, false, Some(Way::Direct)),
            (direct, Automatic, false, Some(Way::Direct)),
            (jetkvm, Automatic, false, Some(Way::JetKvm)),
            (none, Automatic, false, None),
            (both, JetKvm, false, Some(Way::JetKvm)),
            (direct, JetKvm, false, None),
            // Only the JetKVM waits at the start, and not for a way the user does not want.
            (both, Automatic, true, Some(Way::Direct)),
            (jetkvm, Automatic, true, None),
            (jetkvm, JetKvm, true, Some(Way::JetKvm)),
        ] {
            expect_that!(
                choose(up, preference, patient),
                eq(way),
                "{up:?} {preference:?} {patient}"
            );
        }
    }
}
