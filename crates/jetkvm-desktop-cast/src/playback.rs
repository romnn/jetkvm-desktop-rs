//! Plays the streams one at a time, whichever way they go to their TV.

use tokio::sync::mpsc;

use crate::Tv;
use crate::moonlight::stream::{self, Launched};
use crate::pictures::Pictures;
use crate::receivers::{Found, Receivers};
use crate::report::Report;
use crate::sounds::Sounds;

/// What to play in place of any other stream.
pub(crate) enum Order {
    /// The stream a TV launched with Moonlight.
    Launched(Launched),
    /// The stream on a TV that was found.
    Found(Tv),
    /// Nothing.
    Stop,
}

/// Plays one stream after the other, until nobody is left to order one.
pub(crate) async fn serve<P>(
    report: &Report<'_>,
    found: &Found,
    receivers: &mut Receivers,
    mut orders: mpsc::UnboundedReceiver<Order>,
    pictures: &mut Pictures,
    sounds: &mut Sounds<P>,
) {
    let mut next = None;
    loop {
        let order = if let Some(order) = next.take() {
            order
        } else {
            tokio::select! {
                order = orders.recv() => match order {
                    Some(order) => order,
                    None => return,
                },
                // No TV plays, so what is fed is left out.
                _ = pictures.next() => continue,
                _ = sounds.fed() => continue,
            }
        };
        let orders = &mut orders;
        next = match order {
            Order::Launched(order) => stream::play(report, order, orders, pictures, sounds).await,
            Order::Found(tv) => {
                receivers
                    .play(tv, found, report, orders, pictures, sounds)
                    .await
            }
            Order::Stop => None,
        };
        report.change(|status| status.playing = None);
    }
}
