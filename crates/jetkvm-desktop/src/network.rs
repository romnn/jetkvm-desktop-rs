//! Follows which network a session goes over, for the side window.

use std::convert::Infallible;
use std::net::IpAddr;
use std::time::Duration;

use jetkvm_desktop_client::network::{self, Network, Road};
use jetkvm_desktop_client::session::Statistics;
use tokio::sync::watch::{self, error::RecvError};

/// How long an answer of Tailscale's program holds, which costs about 10 ms of processor time.
///
/// A way straight to the other computer rarely changes, so that is asked for about once in the time that
/// the graphs show.
const STRAIGHT: Duration = Duration::from_secs(30);

/// The same while the answer is a relay, or nothing: Tailscale usually finds the way straight there within
/// seconds, and the side window shall not show the one before for longer.
const NOT_STRAIGHT: Duration = Duration::from_secs(5);

/// How long the program has to answer.
const PATIENCE: Duration = Duration::from_secs(2);

/// Returns the network that the session with these `statistics` goes over, which is `None` until it has
/// found its way.
///
/// Which way Tailscale takes is asked for only while that is `seen`, and is unknown otherwise, so nothing
/// ever comes from an earlier time.
pub fn follow(
    runtime: &tokio::runtime::Handle,
    statistics: watch::Receiver<Option<Statistics>>,
    seen: watch::Receiver<bool>,
) -> watch::Receiver<Option<Network>> {
    let (found, network) = watch::channel(None);
    runtime.spawn(async move {
        // It ends with the session, or once nobody wants to know any more.
        tokio::select! {
            Err(_) = observe(statistics, seen, &found, network::road) => {}
            () = found.closed() => {}
        }
    });
    network
}

async fn observe(
    mut statistics: watch::Receiver<Option<Statistics>>,
    mut seen: watch::Receiver<bool>,
    network: &watch::Sender<Option<Network>>,
    road: impl AsyncFn(IpAddr) -> Option<Road>,
) -> Result<Infallible, RecvError> {
    let remote = |statistics: &Option<Statistics>| statistics.as_ref()?.remote;
    loop {
        let address = remote(&statistics.borrow_and_update());
        let found = address.map(Network::to);
        network.send_replace(found);
        let elsewhere = async {
            let moved = statistics.wait_for(|statistics| remote(statistics) != address);
            moved.await.map(|_| ())
        };
        match address {
            Some(address) if matches!(found, Some(Network::Tailscale(_))) => tokio::select! {
                moved = elsewhere => moved?,
                Err(ended) = follow_road(address, &mut seen, network, &road) => return Err(ended),
            },
            _ => elsewhere.await?,
        }
    }
}

/// Keeps asking for the `road` to `address` while that is `seen`.
async fn follow_road(
    address: IpAddr,
    seen: &mut watch::Receiver<bool>,
    network: &watch::Sender<Option<Network>>,
    road: &impl AsyncFn(IpAddr) -> Option<Road>,
) -> Result<Infallible, RecvError> {
    loop {
        seen.wait_for(|seen| *seen).await?;
        let answer = tokio::time::timeout(PATIENCE, road(address)).await;
        let road = answer.ok().flatten();
        network.send_replace(Some(Network::Tailscale(road)));
        let holds = match road {
            Some(Road::Local | Road::Internet) => STRAIGHT,
            Some(Road::Relay) | None => NOT_STRAIGHT,
        };
        if let Ok(hidden) = tokio::time::timeout(holds, seen.wait_for(|seen| !*seen)).await {
            hidden?;
            network.send_replace(Some(Network::Tailscale(None)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::cell::Cell;
    use tokio::time::sleep;

    const TAILNET: &str = "100.64.0.7";

    fn statistics(remote: &str) -> googletest::Result<Option<Statistics>> {
        Ok(Some(Statistics {
            remote: Some(remote.parse()?),
            ice_round_trip: None,
            network_hint: None,
            video: None,
        }))
    }

    /// The program is asked at once and then as often as the last answer says, and only while somebody can
    /// see it.
    #[tokio::test(start_paused = true)]
    async fn tailscale_is_asked_while_its_answer_is_seen() -> googletest::Result<()> {
        let (_session, statistics) = watch::channel(statistics(TAILNET)?);
        let (viewer, seen) = watch::channel(false);
        let (found, network) = watch::channel(None);
        let asked = Cell::new(0);
        let answer = Cell::new(Some(Road::Relay));
        let road = async |_| {
            asked.set(asked.get() + 1);
            answer.get()
        };
        let steps = async {
            let state = || (asked.get(), *network.borrow());
            let tailnet = |road| Some(Network::Tailscale(road));

            sleep(Duration::from_secs(60)).await;
            verify_that!(state(), eq((0, tailnet(None))))?;

            // A relay is looked at again soon, and a straight way later.
            viewer.send_replace(true);
            sleep(Duration::from_secs(1)).await;
            verify_that!(state(), eq((1, tailnet(Some(Road::Relay)))))?;
            answer.set(Some(Road::Internet));
            sleep(NOT_STRAIGHT).await;
            verify_that!(state(), eq((2, tailnet(Some(Road::Internet)))))?;
            sleep(STRAIGHT.saturating_sub(NOT_STRAIGHT)).await;
            verify_that!(state(), eq((2, tailnet(Some(Road::Internet)))))?;
            sleep(NOT_STRAIGHT).await;
            verify_that!(asked.get(), eq(3))?;

            // An answer from before is gone once nobody sees it.
            viewer.send_replace(false);
            sleep(Duration::from_secs(60)).await;
            verify_that!(state(), eq((3, tailnet(None))))
        };
        tokio::select! {
            Err(err) = observe(statistics, seen, &found, road) => verify_that!(err, anything())?,
            done = steps => done?,
        }
        Ok(())
    }

    /// Neither a session that found another address nor a program that hangs leaves the last answer there.
    #[tokio::test(start_paused = true)]
    async fn no_answer_outlives_what_it_was_about() -> googletest::Result<()> {
        let (session, receiver) = watch::channel(statistics(TAILNET)?);
        let (_viewer, seen) = watch::channel(true);
        let (found, network) = watch::channel(None);
        let hangs = Cell::new(false);
        let road = async |_| {
            if hangs.get() {
                sleep(Duration::from_secs(3600)).await;
            }
            Some(Road::Internet)
        };
        let steps = async {
            let tailnet = |road| Some(Network::Tailscale(road));
            sleep(Duration::from_secs(1)).await;
            verify_that!(*network.borrow(), eq(tailnet(Some(Road::Internet))))?;

            hangs.set(true);
            sleep(STRAIGHT + PATIENCE).await;
            verify_that!(*network.borrow(), eq(tailnet(None)))?;

            hangs.set(false);
            sleep(NOT_STRAIGHT + PATIENCE).await;
            verify_that!(*network.borrow(), eq(tailnet(Some(Road::Internet))))?;
            hangs.set(true);
            session.send_replace(statistics("100.64.0.8")?);
            sleep(Duration::from_millis(1)).await;
            verify_that!(*network.borrow(), eq(tailnet(None)))?;
            session.send_replace(statistics("127.0.0.1")?);
            sleep(Duration::from_millis(1)).await;
            verify_that!(*network.borrow(), eq(Some(Network::Local)))
        };
        tokio::select! {
            Err(err) = observe(receiver, seen, &found, road) => verify_that!(err, anything())?,
            done = steps => done?,
        }
        Ok(())
    }
}
