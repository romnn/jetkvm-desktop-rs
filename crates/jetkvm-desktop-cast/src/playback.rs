//! Plays the streams one at a time, whichever way they go to their TV.

use tokio::sync::mpsc::{self, error::TryRecvError};

use crate::moonlight::stream::{self, Launched};
use crate::pictures::Pictures;
use crate::receivers::{Found, Receiver, Receivers};
use crate::report::Report;
use crate::sounds::Sounds;

/// What to play in place of any other stream.
#[derive(Debug)]
pub(crate) enum Order {
    /// The stream a TV launched with Moonlight.
    Launched(Launched),
    /// The stream on a TV that was found.
    Found(Receiver),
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
        let Some(order) = last(order, orders) else {
            return;
        };
        next = match order {
            Order::Launched(order) => stream::play(report, order, orders, pictures, sounds).await,
            Order::Found(receiver) => {
                receivers
                    .play(receiver, found, report, orders, pictures, sounds)
                    .await
            }
            Order::Stop => None,
        };
        // A TV that takes over says so itself, so there is no moment in which none plays.
        if next.is_none() {
            report.change(|status| status.playing = None);
        }
    }
}

/// Returns the last order there is, `order` or one that came after it, or `None` when nobody is
/// left to order anything.
///
/// Only that one is begun: those before it would end at once, and none is to begin when all is
/// over.
fn last<T>(mut order: T, orders: &mut mpsc::UnboundedReceiver<T>) -> Option<T> {
    loop {
        match orders.try_recv() {
            Ok(later) => order = later,
            Err(TryRecvError::Empty) => return Some(order),
            Err(TryRecvError::Disconnected) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// Of the orders that wait, only the last one is begun, and none when all is over: nothing
    /// reaches for a TV or a port then.
    #[test]
    fn the_last_order_wins() -> googletest::Result<()> {
        let (orders, mut received) = mpsc::unbounded_channel();
        assert_that!(last(1, &mut received), some(eq(1)));
        orders.send(2)?;
        orders.send(3)?;
        assert_that!(last(1, &mut received), some(eq(3)));

        orders.send(4)?;
        std::mem::drop(orders);
        assert_that!(last(1, &mut received), none());
        Ok(())
    }
}
