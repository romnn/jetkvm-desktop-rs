//! The thread's work, from the first command to the last.

use std::cell::OnceCell;
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::claim::Claim;
use crate::moonlight::{self, IdentityFile};
use crate::pictures::Pictures;
use crate::playback::{self, Order};
use crate::receivers::{Found, Pairings, Receivers};
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{Command, Event};

pub(crate) struct Worker<P> {
    /// The name the TVs show.
    pub(crate) name: String,
    pub(crate) events: Box<dyn Fn(Event) + Send>,
    pub(crate) commands: mpsc::UnboundedReceiver<Command>,
    pub(crate) pictures: Pictures,
    pub(crate) sounds: Sounds<P>,
    /// Whether this copy of the program has the TVs, without which it touches nothing of theirs.
    pub(crate) claim: Claim,
    /// What is kept of the TVs paired with Moonlight.
    pub(crate) identity: IdentityFile,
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
                Command::Switch(true) => while self.serve_tvs().await {},
                Command::Switch(false) => {}
                Command::ForgetTvs => {
                    if self.claim.take() {
                        forget(&mut self.identity, &self.pairings);
                        self.claim.release();
                    }
                    continue;
                }
                // Nothing is there for them while it is switched off.
                Command::EnterPin { .. } | Command::Play(_) | Command::Stop => continue,
            }
            self.pairings.end_accesses();
            self.claim.release();
            (self.events)(Event::Off);
        }
    }

    /// Is there for the paired TVs, and those that pair, until it is switched off or the user
    /// forgets them; returns whether they did, which is done by then.
    async fn serve_tvs(&mut self) -> bool {
        let report = Report::new(&self.events);
        let found = Found::default();
        let advertised = OnceCell::new();
        let (orders, received) = mpsc::unbounded_channel();
        let codec = self.pictures.codec.subscribe();
        let (name, commands) = (self.name.as_str(), &mut self.commands);
        let (claim, identity, pairings) = (&mut self.claim, &mut self.identity, &self.pairings);
        let admit = async {
            let launches = orders.clone();
            let served = async {
                claim.wait(&report).await;
                let moonlight =
                    moonlight::serve(name, &mut *identity, codec, &report, launches, &advertised);
                tokio::select! {
                    never = moonlight => match never {},
                    never = found.search(pairings, &report) => match never {},
                }
            };
            // The first to end drops the other, and the orders, which ends the streams.
            let forgotten = tokio::select! {
                forgotten = follow(&report, &found, orders, commands) => forgotten,
                never = served => match never {},
            };
            if forgotten && claim.take() {
                // Before anything waits for a TV to hear of the end, so that it holds when the
                // program ends right after.
                forget(identity, pairings);
            }
            if let Some(daemon) = advertised.get() {
                moonlight::end_advertising(daemon).await;
            }
            forgotten
        };
        let streams = playback::serve(
            &report,
            &found,
            &mut self.receivers,
            received,
            &mut self.pictures,
            &mut self.sounds,
        );
        let (forgotten, ()) = tokio::join!(admit, streams);
        forgotten
    }
}

/// Forgets every paired TV, whichever way it plays the stream, at once.
fn forget(identity: &mut IdentityFile, pairings: &Pairings) {
    identity.forget();
    pairings.forget();
}

/// Follows the commands until the TVs are not to be served any more; returns whether that is
/// because the user forgets them.
async fn follow(
    report: &Report<'_>,
    found: &Found,
    orders: mpsc::UnboundedSender<Order>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> bool {
    loop {
        let order = match commands.recv().await {
            Some(Command::EnterPin { request, pin }) => {
                report.enter_pin(request, pin);
                continue;
            }
            Some(Command::Play(tv)) => {
                let Some(receiver) = found.get(&tv) else {
                    // It left the list just before the user picked it, which ends no stream.
                    tracing::debug!(tv = tv.name, "the TV to play on is not there any more");
                    continue;
                };
                Order::Found(receiver)
            }
            Some(Command::Stop) => Order::Stop,
            Some(Command::ForgetTvs) => return true,
            // It is on already.
            Some(Command::Switch(true)) => continue,
            Some(Command::Switch(false)) | None => return false,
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
        commands.send(Command::Play(gone)).or_fail()?;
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
}
