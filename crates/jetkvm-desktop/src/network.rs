//! Asks which network leads to the other end of the session, for as long as somebody sees the answer.

use std::net::IpAddr;
use std::time::Duration;

use jetkvm_desktop_client::network::{self, Network, Road};
use tokio::sync::watch;

use crate::tasks::Tasks;
use crate::{UserEvent, WindowProxy};

/// How long an answer holds, which takes about 10 ms of processor time over Tailscale.
///
/// A way straight to the other computer rarely changes, so that is asked for about once in the time that
/// the graphs show.
const STRAIGHT: Duration = Duration::from_secs(30);

/// The same while Tailscale takes a relay or does not answer: it usually finds the way straight there within
/// seconds, and the side window shall not show the one before for longer.
const NOT_STRAIGHT: Duration = Duration::from_secs(5);

/// The one question that is asked at a time, if any.
pub struct Inquiry {
    window: WindowProxy,
    asking: Option<Asking>,
}

/// A question that is asked again and again until this is dropped, and the answer with it.
struct Asking {
    address: IpAddr,
    answer: watch::Receiver<Option<Network>>,
}

impl Inquiry {
    /// Returns one that asks nothing yet, and will tell the `window` of each new answer.
    pub fn new(window: WindowProxy) -> Self {
        Self {
            window,
            asking: None,
        }
    }

    /// Asks about `address` from now on, beginning without an answer unless it did so already.
    pub fn follow(&mut self, address: Option<IpAddr>, tasks: &mut Tasks) {
        self.follow_with(address, tasks, network::find);
    }

    fn follow_with<F>(
        &mut self,
        address: Option<IpAddr>,
        tasks: &mut Tasks,
        find: impl Fn(IpAddr) -> F + Send + Sync + 'static,
    ) where
        F: Future<Output = Option<Network>> + Send,
    {
        if self.asking.as_ref().map(|asking| asking.address) == address {
            return;
        }
        self.asking = address.map(|address| {
            let (found, answer) = watch::channel(None);
            let window = self.window.clone();
            tasks.spawn(async move {
                let ask = async {
                    loop {
                        let network = find(address).await;
                        if found.send_replace(network) != network {
                            window.tell(UserEvent::SideOutdated);
                        }
                        tokio::time::sleep(match network {
                            None | Some(Network::Tailscale(None | Some(Road::Relay))) => {
                                NOT_STRAIGHT
                            }
                            Some(_) => STRAIGHT,
                        })
                        .await;
                    }
                };
                tokio::select! {
                    () = ask => {}
                    () = found.closed() => {}
                }
            });
            Asking { address, answer }
        });
    }

    /// Returns the network to `address`, once that is known.
    pub fn answer(&self, address: IpAddr) -> Option<Network> {
        let asking = self.asking.as_ref()?;
        (asking.address == address)
            .then(|| *asking.answer.borrow())
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use tokio::runtime::Handle;
    use tokio::sync::mpsc;
    use tokio::time::sleep;

    const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, 7));
    const THERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, 8));
    const RELAY: Option<Network> = Some(Network::Tailscale(Some(Road::Relay)));
    const INTERNET: Option<Network> = Some(Network::Tailscale(Some(Road::Internet)));

    /// Returns one with the tasks that it runs in, and what the window is told.
    fn inquiry() -> (Inquiry, Tasks, mpsc::UnboundedReceiver<UserEvent>) {
        let (told, events) = mpsc::unbounded_channel();
        let window = WindowProxy::new(move |event| told.send(event).map_err(|_| crate::WindowGone));
        (Inquiry::new(window), Tasks::new(Handle::current()), events)
    }

    /// It is asked at once and then as often as the last answer says, and the window hears only of another
    /// answer.
    #[gtest]
    #[tokio::test(start_paused = true)]
    async fn an_answer_holds_as_long_as_it_is_likely_to() {
        let (mut inquiry, mut tasks, mut events) = inquiry();
        let asked = Arc::new(AtomicUsize::new(0));
        let find = {
            let asked = Arc::clone(&asked);
            move |_| {
                let before = asked.fetch_add(1, Ordering::Relaxed);
                async move { [None, RELAY].get(before).copied().unwrap_or(INTERNET) }
            }
        };
        let start = tokio::time::Instant::now();
        inquiry.follow_with(Some(HERE), &mut tasks, find);
        for (until, count, answer, told) in [
            (1, 1, None, 0),
            (4, 1, None, 0),
            (6, 2, RELAY, 1),
            (11, 3, INTERNET, 1),
            (39, 3, INTERNET, 0),
            (41, 4, INTERNET, 0),
        ] {
            tokio::time::sleep_until(start + Duration::from_secs(until)).await;
            expect_that!(asked.load(Ordering::Relaxed), eq(count), "{until} s");
            expect_that!(inquiry.answer(HERE), eq(answer), "{until} s");
            let heard = std::iter::from_fn(|| events.try_recv().ok()).count();
            expect_that!(heard, eq(told), "{until} s");
        }
    }

    /// Neither another address nor another look at the same one has the answer of the question before, also
    /// where that was on its way, and the program that it waited for ends.
    #[gtest]
    #[tokio::test(start_paused = true)]
    async fn an_answer_belongs_to_one_question() {
        /// Counts the calls that run.
        struct Running(Arc<AtomicU32>);
        impl Drop for Running {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        let (mut inquiry, mut tasks, _events) = inquiry();
        let running = Arc::new(AtomicU32::new(0));
        // Takes a second to answer.
        let slow = |network| {
            let running = Arc::clone(&running);
            move |_| {
                running.fetch_add(1, Ordering::Relaxed);
                let call = Running(Arc::clone(&running));
                async move {
                    sleep(Duration::from_secs(1)).await;
                    drop(call);
                    network
                }
            }
        };
        inquiry.follow_with(Some(HERE), &mut tasks, slow(INTERNET));
        sleep(Duration::from_millis(900)).await;
        inquiry.follow_with(Some(THERE), &mut tasks, slow(RELAY));
        sleep(Duration::from_millis(900)).await;
        expect_that!(inquiry.answer(HERE), none());
        expect_that!(inquiry.answer(THERE), none());
        expect_that!(running.load(Ordering::Relaxed), eq(1));
        sleep(Duration::from_millis(200)).await;
        expect_that!(inquiry.answer(HERE), none());
        expect_that!(inquiry.answer(THERE), eq(RELAY));

        // To another tab and back before anything else happens
        inquiry.follow(None, &mut tasks);
        inquiry.follow_with(Some(THERE), &mut tasks, slow(INTERNET));
        expect_that!(inquiry.answer(THERE), none());
        sleep(Duration::from_millis(900)).await;
        expect_that!(inquiry.answer(THERE), none());
        inquiry.follow(None, &mut tasks);
        sleep(Duration::from_millis(1)).await;
        expect_that!(running.load(Ordering::Relaxed), eq(0));
    }
}
