//! Plays the streams one at a time, whichever way they go to their TV.
//!
//! One task owns a stream from its beginning to its end, so nothing of an earlier stream is left
//! when the next one starts.
//! From outside, only the next order ends one, and the end of the orders.

use tokio::sync::mpsc;

use crate::moonlight::Host;
use crate::moonlight::stream::{self, Launched};
use crate::pictures::Pictures;
use crate::receivers::{Receivers, Tv};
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
    host: &Host<'_>,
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
        next = match order {
            Order::Launched(order) => {
                stream::play(host, order, &mut orders, pictures, sounds).await
            }
            Order::Found(tv) => {
                let report = host.report;
                receivers
                    .play(tv, report, &mut orders, pictures, sounds)
                    .await
            }
            Order::Stop => None,
        };
        host.report.change(|status| status.playing = None);
    }
}
