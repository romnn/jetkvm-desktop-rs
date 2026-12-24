//! The thread's work, from the first command to the last.

use std::cell::OnceCell;

use tokio::sync::mpsc;

use crate::pictures::Pictures;
use crate::playback::{self, Order};
use crate::receivers::{Found, Receivers};
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{CastError, Command, Event, Options, moonlight};

pub(crate) struct Worker<P> {
    pub(crate) options: Options,
    pub(crate) events: Box<dyn Fn(Event) + Send>,
    pub(crate) commands: mpsc::UnboundedReceiver<Command>,
    pub(crate) pictures: Pictures,
    pub(crate) sounds: Sounds<P>,
    pub(crate) receivers: Receivers,
    /// Whether the user has forgotten the TVs with Moonlight and the identity's file does not
    /// say so yet.
    pub(crate) forgetting: bool,
}

impl<P> Worker<P> {
    /// Follows the commands until nobody is left to give one.
    pub(crate) async fn run(mut self) {
        while let Some(command) = self.commands.recv().await {
            let ended = match command {
                Command::Switch(true) => self.serve_tvs().await,
                Command::Switch(false) => Ok(()),
                // It was switched off or failed just before; the next time begins without them.
                Command::ForgetTvs => {
                    self.forget();
                    continue;
                }
                // Nothing is there for them any more.
                Command::EnterPin { .. } | Command::Play(_) | Command::Stop => continue,
            };
            (self.events)(match ended {
                Ok(()) => Event::Off,
                Err(err) => Event::Failed(err),
            });
        }
    }

    fn forget(&mut self) {
        self.forgetting = true;
        self.receivers.forgetting = true;
    }

    /// Is there for the TVs until it is switched off.
    async fn serve_tvs(&mut self) -> Result<(), CastError> {
        // Forgetting the TVs ends everything there is of them, and begins anew without them.
        while self.serve_paired().await? {
            self.forget();
        }
        Ok(())
    }

    /// Is there for the paired TVs, and those that pair, until it is switched off or the user
    /// forgets them; returns whether they did.
    async fn serve_paired(&mut self) -> Result<bool, CastError> {
        self.receivers.forget().await.map_err(CastError::Pairings)?;
        let report = Report::new(&self.events);
        let has_pairings = self.receivers.has_pairings();
        report.change(|status| status.has_pairings = has_pairings);

        let found = Found::default();
        let advertised = OnceCell::new();
        let (orders, received) = mpsc::unbounded_channel();
        let moonlight = moonlight::serve(
            &self.options,
            &mut self.forgetting,
            self.pictures.codec.subscribe(),
            &report,
            orders.clone(),
            &advertised,
        );
        let search = found.search(self.receivers.options(), &report);
        let commands = &mut self.commands;
        let admit = async {
            // The first to end drops the others, and the orders, which ends the streams.
            let ended = tokio::select! {
                forgotten = follow(&report, orders, commands) => Ok(forgotten),
                failed = moonlight => failed.map(|never| match never {}),
                never = search => match never {},
            };
            if let Some(daemon) = advertised.get() {
                moonlight::end_advertising(daemon).await;
            }
            ended
        };
        let streams = playback::serve(
            &report,
            &found,
            &mut self.receivers,
            received,
            &mut self.pictures,
            &mut self.sounds,
        );
        let (ended, ()) = tokio::join!(admit, streams);
        ended
    }
}

/// Follows the commands until the TVs are not to be served any more; returns whether that is
/// because the user forgets them.
async fn follow(
    report: &Report<'_>,
    orders: mpsc::UnboundedSender<Order>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> bool {
    loop {
        let order = match commands.recv().await {
            Some(Command::EnterPin { request, pin }) => {
                report.enter_pin(request, pin);
                continue;
            }
            Some(Command::Play(tv)) => Order::Found(tv),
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
