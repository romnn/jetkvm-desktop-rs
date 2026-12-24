//! The thread's work, from the first command to the last.

use tokio::sync::mpsc;

use crate::moonlight::{self, Host, Ports};
use crate::pictures::Pictures;
use crate::playback::{self, Order};
use crate::receivers::{Found, Receivers};
use crate::report::Report;
use crate::sounds::Sounds;
use crate::{CastError, Command, Event, Failure, Options, TvError};

/// What the thread works with.
pub(crate) struct Worker<P> {
    pub(crate) options: Options,
    pub(crate) events: Box<dyn Fn(Event) + Send>,
    pub(crate) commands: mpsc::UnboundedReceiver<Command>,
    pub(crate) pictures: Pictures,
    pub(crate) sounds: Sounds<P>,
    pub(crate) receivers: Receivers,
    /// Whether the user has forgotten the TVs and the files do not say so yet.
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
                    self.forgetting = true;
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

    /// Is there for the TVs until it is switched off.
    async fn serve_tvs(&mut self) -> Result<(), CastError> {
        // The ports first: whoever has them is the one to read and write the identity.
        let ports = Ports::open().await?;
        // Forgetting the TVs ends everything there is of them, and begins anew without them.
        while self.serve_paired(&ports).await? {
            self.forgetting = true;
        }
        Ok(())
    }

    /// Is there for the paired TVs, and those that pair, until it is switched off or the user
    /// forgets them; returns whether they did.
    ///
    /// All that belongs to the TVs ends with this, before anything else is reported.
    async fn serve_paired(&mut self, ports: &Ports) -> Result<bool, CastError> {
        let Options { name, identity, .. } = &self.options;
        if self.forgetting {
            let forgotten = self.receivers.forget_all().await;
            forgotten.map_err(CastError::Pairings)?;
        }
        let identity = moonlight::open_identity(identity, &mut self.forgetting)?;
        let tls = moonlight::tls(&identity).map_err(CastError::Certificate)?;
        let report = Report::new(&self.events);
        let host = Host::new(name, identity, self.pictures.codec.subscribe(), &report);
        let daemon = moonlight::advertise(&host);
        let found = Found::default();

        let (orders, received) = mpsc::unbounded_channel();
        let launches = orders.clone();
        let options = self.receivers.options();
        let commands = &mut self.commands;
        let admit = async {
            // The first to end drops the others, and the orders, which ends the streams.
            let forgotten = tokio::select! {
                forgotten = follow(&report, &found, orders, commands) => forgotten,
                never = moonlight::serve(&host, ports, tls, launches) => match never {},
                never = found.search(options, &report) => match never {},
            };
            if let Some(daemon) = daemon {
                moonlight::end_advertising(&daemon).await;
            }
            forgotten
        };
        let (receivers, pictures) = (&mut self.receivers, &mut self.pictures);
        let streams = playback::serve(&host, receivers, received, pictures, &mut self.sounds);
        let (forgotten, ()) = tokio::join!(admit, streams);
        Ok(forgotten)
    }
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
                if let Some(tv) = found.get(&tv) {
                    Order::Found(tv)
                } else {
                    let reason = TvError::Gone;
                    report.change(|status| status.failure = Some(Failure { tv, reason }));
                    continue;
                }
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
