//! Confirm that the desktop acted on a lock request before relying on it for shortcuts.
//!
//! GNOME gives up at once on a lock while a program holds the keyboard, and leaves the screen open.
//! GNOME and the viewer hear the same signal, so the first attempt may already have failed.
//! A [delay inhibitor][inhibitor] gives the desktop time to lock before sleep.
//!
//! [inhibitor]: https://systemd.io/INHIBITOR_LOCKS/

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use zbus::{OwnedFd, OwnedObjectPath};

use super::x11::Keyboard;
use crate::{UserEvent, WindowProxy};

/// Leave two seconds of logind's usual five for other work before sleep.
const PATIENCE: Duration = Duration::from_secs(3);

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Manager {
    fn get_session(&self, id: &str) -> zbus::Result<OwnedObjectPath>;

    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<OwnedFd>;

    #[zbus(property(emits_changed_signal = "false"))]
    fn preparing_for_sleep(&self) -> zbus::Result<bool>;

    #[zbus(signal)]
    fn prepare_for_sleep(&self, begins: bool) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1"
)]
trait Session {
    #[zbus(name = "Lock")]
    fn ask_for_lock(&self) -> zbus::Result<()>;

    #[zbus(signal, name = "Lock")]
    fn lock_asked_for(&self) -> zbus::Result<()>;

    #[zbus(property)]
    fn locked_hint(&self) -> zbus::Result<bool>;
}

/// One deadline includes finding the session and waiting for the desktop to lock it.
pub async fn request() -> bool {
    let result = within_deadline(request_session_lock()).await;
    if let Err(err) = &result {
        tracing::warn!(%err, "could not confirm the screen lock");
    }
    result.is_ok()
}

async fn request_session_lock() -> zbus::Result<()> {
    let bus = zbus::Connection::system().await?;
    let manager = ManagerProxy::new(&bus).await?;
    let session = SessionProxy::new(&bus, manager.get_session("auto").await?).await?;
    // A stale true hint cannot establish that the desktop acted on this request.
    let before = session.locked_hint().await;
    lock(&session).await?;
    if before? {
        return Err(zbus::Error::Failure(
            "the session already reported a lock".into(),
        ));
    }
    Ok(())
}

/// A restarted logind needs new subscriptions and a new delay.
pub async fn watch(keyboard: Arc<Keyboard>, window: WindowProxy) {
    loop {
        if let Err(err) = watch_session(&keyboard, &window).await {
            tracing::warn!(%err, "desktop shortcuts stay here until logind can delay sleep");
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn watch_session(keyboard: &Keyboard, window: &WindowProxy) -> zbus::Result<()> {
    let bus = zbus::Connection::system().await?;
    let manager = ManagerProxy::new(&bus).await?;
    let mut owner = manager.inner().receive_owner_changed().await?;
    let session = SessionProxy::new(&bus, manager.get_session("auto").await?).await?;
    let mut sleeps = manager.receive_prepare_for_sleep().await?;
    let mut locks = session.receive_lock_asked_for().await?;
    let protect = async || {
        let why = "Release the keyboard before the screen locks";
        let delay = manager.inhibit("sleep", crate::NAME, why, "delay").await?;
        // Sleep may have begun before we subscribed or acquired the delay.
        if manager.preparing_for_sleep().await? {
            return zbus::Result::Ok(None);
        }
        let protection = keyboard.protect(delay);
        window.tell(UserEvent::ShortcutsReady);
        Ok(Some(protection))
    };
    let mut protection = protect().await?;
    loop {
        let sleeping = tokio::select! {
            _ = owner.next() => return Ok(()),
            sleep = sleeps.next() => {
                let Some(sleep) = sleep else { return Ok(()) };
                if !sleep.args()?.begins {
                    if protection.is_none() {
                        protection = protect().await?;
                    }
                    continue;
                }
                true
            }
            request = locks.next() => {
                if request.is_none() {
                    return Ok(());
                }
                false
            }
        };
        // Retry only if our grab could have blocked the locker, since a retry signals us too.
        if keyboard.let_go() {
            within_deadline(lock(&session)).await?;
        }
        if sleeping {
            // Release the delay only after giving the locker its turn.
            protection = None;
        }
    }
}

async fn lock(session: &SessionProxy<'_>) -> zbus::Result<()> {
    session.ask_for_lock().await?;
    // The stream starts with the current value, including a lock that already succeeded.
    let mut hints = session.receive_locked_hint_changed().await;
    while let Some(hint) = hints.next().await {
        if hint.get().await? {
            return Ok(());
        }
    }
    Err(zbus::Error::Failure("the lock listener stopped".into()))
}

async fn within_deadline(ask: impl Future<Output = zbus::Result<()>>) -> zbus::Result<()> {
    tokio::time::timeout(PATIENCE, ask)
        .await
        .map_err(|_| zbus::Error::Failure("the desktop did not confirm the lock".into()))?
}
