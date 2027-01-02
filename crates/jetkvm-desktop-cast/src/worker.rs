//! The thread's work, from the first command to the last.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::claim::Claim;
use crate::pictures::Pictures;
use crate::playback::{self, Order};
use crate::receivers::{Found, Pairings, Receiver, Receivers};
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{Command, Event, Show, moonlight};

pub(crate) struct Worker<P> {
    /// The name the TVs show.
    pub(crate) name: String,
    pub(crate) events: Box<dyn Fn(Event) + Send>,
    pub(crate) commands: mpsc::UnboundedReceiver<Command>,
    pub(crate) pictures: Pictures,
    pub(crate) sounds: Sounds<P>,
    /// Whether this copy of the program has the TVs, without which it touches nothing of theirs.
    pub(crate) claim: Claim,
    /// The file with this computer's identity and the TVs paired with Moonlight.
    pub(crate) identity: PathBuf,
    /// What is kept of the paired TVs that need no app, which `receivers` plays on.
    pub(crate) pairings: Arc<Pairings>,
    pub(crate) receivers: Receivers,
}

impl<P> Worker<P> {
    /// Follows the commands until nobody is left to give one.
    pub(crate) async fn run(mut self) {
        while let Some(command) = self.commands.recv().await {
            match command {
                // Forgetting the TVs ends everything there is of them, and begins anew without
                // them.
                Command::Look(true) => while self.serve_tvs().await {},
                Command::Look(false) => {}
                // Nothing was there for them any more just before.
                Command::ForgetTvs => {
                    let forgotten = forget(&mut self.claim, &self.identity, &self.pairings);
                    (self.events)(Event::Forgot(forgotten));
                }
                // Nothing is there for them while nobody looks.
                Command::EnterPin { .. } | Command::Play { .. } | Command::Stop => continue,
            }
            self.pairings.end_accesses();
            self.claim.release();
            (self.events)(Event::Off);
        }
    }

    /// Is there for the paired TVs, and those that pair, until nobody looks and none plays, or the
    /// user forgets them; returns whether they did, which is done by then.
    async fn serve_tvs(&mut self) -> bool {
        let events = &self.events;
        let report = Report::new(events);
        let found = Found::default();
        let advertised = OnceCell::new();
        let (orders, received) = mpsc::unbounded_channel();
        let codec = self.pictures.codec.subscribe();
        let (name, commands) = (self.name.as_str(), &mut self.commands);
        let (claim, identity, pairings) = (&mut self.claim, &self.identity, &self.pairings);
        let admit = async {
            let launches = orders.clone();
            let served = async {
                claim.wait(events).await;
                // Says that it is on, before there is anything to say of a TV.
                report.change(|_| ());
                let moonlight =
                    moonlight::serve(name, identity, codec, &report, launches, &advertised);
                tokio::select! {
                    never = moonlight => match never {},
                    never = found.search(pairings, &report) => match never {},
                }
            };
            // The first to end drops the other, and the orders, which ends the streams.
            let is_to_forget = tokio::select! {
                is_to_forget = follow(&report, &found, orders, commands) => is_to_forget,
                never = served => match never {},
            };
            if is_to_forget {
                // Before anything waits for a TV to hear of the end, so that it holds when the
                // program ends right after.
                events(Event::Forgot(forget(claim, identity, pairings)));
            }
            if let Some(daemon) = advertised.get() {
                moonlight::end_advertising(daemon).await;
            }
            is_to_forget
        };
        let streams = playback::serve(
            &report,
            &found,
            &mut self.receivers,
            received,
            &mut self.pictures,
            &mut self.sounds,
        );
        let (is_to_forget, ()) = tokio::join!(admit, streams);
        is_to_forget
    }
}

/// Forgets every paired TV, whichever way it plays the stream, or returns why they are not all
/// forgotten.
fn forget(claim: &mut Claim, identity: &Path, pairings: &Pairings) -> Result<(), String> {
    claim.take().map_err(|err| err.to_string())?;
    // Those of the one way also when that fails for the other.
    let others = pairings.forget().map_err(|err| err.to_string());
    moonlight::forget(identity).and(others)
}

/// Follows the commands until the TVs are not to be served any more, as nobody looks at them and they are
/// idle; returns whether it is because the user forgets them.
async fn follow(
    report: &Report<'_>,
    found: &Found,
    orders: mpsc::UnboundedSender<Order>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> bool {
    let mut looks = true;
    // The TV that was picked last.
    let mut current: Option<Receiver> = None;
    loop {
        let command = tokio::select! {
            // First, so that a TV the user picked just before is not left out.
            biased;
            command = commands.recv() => command,
            () = report.idle(), if !looks => return false,
        };
        let order = match command {
            Some(Command::EnterPin { request, pin }) => {
                report.enter_pin(request, pin);
                continue;
            }
            Some(Command::Play { tv, show }) => {
                // The one that plays may have left the list meanwhile.
                let known = current.clone().filter(|current| current.tv == tv);
                let Some(mut receiver) = found.get(&tv).or(known) else {
                    // It left the list just before the user picked it, which ends no stream.
                    tracing::debug!(tv = tv.name, "the TV to play on is not there any more");
                    continue;
                };
                // From here on, so that nothing takes it for idle until the stream begins.
                report.connect(&tv, matches!(show, Show::Test { .. }));
                receiver.show = show;
                current = Some(receiver.clone());
                Order::Found(receiver)
            }
            Some(Command::Stop) => Order::Stop,
            Some(Command::ForgetTvs) => return true,
            Some(Command::Look(now)) => {
                looks = now;
                if !looks {
                    report.dismiss_pin();
                }
                continue;
            }
            None => return false,
        };
        if orders.send(order).is_err() {
            tracing::error!("nothing plays the streams any more");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tv;
    use googletest::prelude::*;
    use jetkvm_desktop_cast_calibration::SoundLag;

    fn play(tv: Tv) -> Command {
        let sound_lag = SoundLag::default();
        Command::Play {
            tv,
            show: Show::Stream { sound_lag },
        }
    }

    /// A TV that is not on the list is not played on, and picking it ends nothing that plays.
    #[tokio::test]
    async fn picking_a_tv_that_left_orders_nothing() -> googletest::Result<()> {
        let events = |_| ();
        let report = Report::new(&events);
        let found = Found::default();
        let (orders, mut ordered) = mpsc::unbounded_channel();
        let (commands, mut received) = mpsc::unbounded_channel();
        let gone = Tv {
            id: "Kitchen._airplay._tcp.local".into(),
            name: "Kitchen".into(),
        };
        commands.send(play(gone)).or_fail()?;
        commands.send(Command::Stop).or_fail()?;
        commands.send(Command::ForgetTvs).or_fail()?;

        assert_that!(
            follow(&report, &found, orders, &mut received).await,
            eq(true)
        );
        assert_that!(ordered.recv().await, some(pat!(Order::Stop)));
        assert_that!(ordered.recv().await, none());
        Ok(())
    }

    /// Whoever picks a TV and looks away at once still gets the stream there, which goes on until it ends.
    #[tokio::test]
    async fn a_picked_tv_plays_on_when_nobody_looks() -> googletest::Result<()> {
        use std::future::Future as _;
        use std::task::{Context, Poll, Waker};

        let events = |_| ();
        let report = Report::new(&events);
        let found = Found::default();
        let tv = found.add_for_test("Kitchen");
        let (orders, mut ordered) = mpsc::unbounded_channel();
        let (commands, mut received) = mpsc::unbounded_channel();
        commands.send(play(tv)).or_fail()?;
        commands.send(Command::Look(false)).or_fail()?;

        let mut following = std::pin::pin!(follow(&report, &found, orders, &mut received));
        let mut context = Context::from_waker(Waker::noop());
        assert_that!(following.as_mut().poll(&mut context), eq(Poll::Pending));
        assert_that!(ordered.recv().await, some(pat!(Order::Found(_))));
        report.change(|status| status.playing = None);
        assert_that!(
            following.as_mut().poll(&mut context),
            eq(Poll::Ready(false))
        );
        Ok(())
    }

    /// Whoever closes the panel instead of entering the PIN is done with that TV.
    #[tokio::test]
    async fn looking_away_dismisses_the_pin() -> googletest::Result<()> {
        let events = |_| ();
        let report = Report::new(&events);
        let found = Found::default();
        let (orders, _ordered) = mpsc::unbounded_channel();
        let (commands, mut received) = mpsc::unbounded_channel();
        let (is_to_forget, pin) =
            tokio::join!(follow(&report, &found, orders, &mut received), async {
                let look_away = async {
                    // Once the question is there
                    tokio::task::yield_now().await;
                    commands.send(Command::Look(false)).ok();
                };
                tokio::join!(biased; report.ask_pin(), look_away).0
            });
        assert_that!((is_to_forget, pin), eq(&(false, None)));
        Ok(())
    }
}
