//! Linux delivers desktop shortcuts through the same window as ordinary keys.

mod lock;
mod wayland;
mod x11;

use std::cell::RefCell;
use std::time::Instant;

use jetkvm_desktop_client::hid::KeyUsage;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::PhysicalKey;
use winit::platform::scancode::PhysicalKeyExtScancode as _;
use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use winit::window::Window;

use crate::tasks::Tasks;
use crate::{WindowProxy, keymap};

/// Requests desktop shortcuts for one window.
pub enum Guard {
    X11(x11::Guard),
    Wayland(Box<wayland::Guard>),
    /// The shortcuts of the desktop stay here.
    Missing,
}

impl Guard {
    pub fn new(
        event_loop: &ActiveEventLoop,
        window: &Window,
        tasks: &mut Tasks,
        proxy: &WindowProxy,
    ) -> Self {
        let display = event_loop.owned_display_handle();
        let handle = window.window_handle().map(|handle| handle.as_raw());
        let guard = match handle {
            Ok(RawWindowHandle::Xlib(handle)) => {
                x11::Guard::new(display, handle.window, tasks, proxy).map(Self::X11)
            }
            Ok(RawWindowHandle::Wayland(handle)) => wayland::Guard::new(display, handle.surface)
                .map(Box::new)
                .map(Self::Wayland),
            _ => return Self::Missing,
        };
        guard.unwrap_or_else(|err| {
            tracing::warn!("the shortcuts of this desktop stay here: {err:#}");
            Self::Missing
        })
    }

    pub fn input(&mut self) {
        if let Self::X11(guard) = self {
            guard.input();
        }
    }

    pub fn idle_at(&self) -> Option<Instant> {
        match self {
            Self::X11(guard) => guard.idle_at(),
            _ => None,
        }
    }

    pub fn held_keys(&mut self) -> Vec<KeyUsage> {
        let scans = match self {
            Self::X11(guard) => guard.held_at_focus(),
            Self::Wayland(guard) => guard.held_at_focus(),
            Self::Missing => return Vec::new(),
        };
        scans
            .into_iter()
            .map(PhysicalKey::from_scancode)
            .filter_map(keymap::code)
            .filter_map(keymap::usage)
            .collect()
    }

    /// A desktop without shortcut capture can still deliver a bare Super tap.
    pub fn allows_super_tap(&mut self) -> bool {
        match self {
            Self::X11(guard) => guard.active(),
            Self::Wayland(guard) => guard.allows_super_tap(),
            Self::Missing => true,
        }
    }

    pub fn set(&mut self, on: bool, pointed_at: bool, lock: &ScreenLock) {
        match self {
            Self::X11(guard) => guard.set(on && pointed_at && !lock.pending()),
            // Inhibition can silence the desktop’s only binding for the locker.
            Self::Wayland(guard) => guard.set(lock.may_inhibit(on)),
            Self::Missing => {}
        }
    }
}

/// A lock request belongs to this login session across changes of target.
pub struct ScreenLock {
    state: RefCell<Status>,
    start: Box<dyn Fn() -> JoinHandle<()>>,
}

#[derive(Default)]
enum Status {
    #[default]
    Unconfirmed,
    Pending(JoinHandle<()>),
    Confirmed,
}

impl ScreenLock {
    pub fn new(runtime: &Handle, tell: impl FnOnce(bool) + Clone + Send + 'static) -> Self {
        let runtime = runtime.clone();
        Self {
            state: RefCell::default(),
            start: Box::new(move || {
                let tell = tell.clone();
                runtime.spawn(async move { tell(lock::request().await) })
            }),
        }
    }

    /// The desktop needs the keyboard back before it can lock.
    pub fn request(&self, guard: &mut Guard) {
        if self.pending() {
            return;
        }
        match guard {
            Guard::X11(guard) => guard.let_go(),
            Guard::Wayland(guard) => guard.set(false),
            Guard::Missing => {}
        }
        self.state.replace(Status::Pending((self.start)()));
    }

    pub fn finish(&self, confirmed: bool) {
        self.state.replace(if confirmed {
            Status::Confirmed
        } else {
            Status::Unconfirmed
        });
    }

    fn pending(&self) -> bool {
        matches!(*self.state.borrow(), Status::Pending(_))
    }

    pub fn needed(&self, guard: &Guard) -> bool {
        matches!(guard, Guard::Wayland(_)) && matches!(*self.state.borrow(), Status::Unconfirmed)
    }

    fn may_inhibit(&self, requested: bool) -> bool {
        requested && matches!(*self.state.borrow(), Status::Confirmed)
    }

    /// Quitting gives an outstanding lock request the rest of its three seconds.
    pub async fn settle(&self) {
        if let Status::Pending(task) = self.state.take()
            && let Err(err) = task.await
        {
            tracing::warn!(%err, "the screen lock request stopped");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[tokio::test]
    async fn changing_viewers_keeps_the_request_and_its_result() {
        let requests = Rc::new(Cell::new(0));
        let lock = Rc::new(ScreenLock {
            state: RefCell::default(),
            start: Box::new({
                let requests = Rc::clone(&requests);
                move || {
                    requests.set(requests.get() + 1);
                    tokio::spawn(async {})
                }
            }),
        });
        assert!(!lock.may_inhibit(true));
        Rc::clone(&lock).request(&mut Guard::Missing);

        // A second viewer cannot start another request while the first is outstanding.
        let next = Rc::clone(&lock);
        next.request(&mut Guard::Missing);
        assert_eq!(requests.get(), 1);
        assert!(!next.may_inhibit(true));
        lock.finish(true);
        assert!(!next.may_inhibit(false));
        assert!(next.may_inhibit(true));

        next.request(&mut Guard::Missing);
        assert!(!lock.may_inhibit(true));
        lock.finish(false);
        assert!(!next.pending());
        assert!(!next.may_inhibit(true));
        next.request(&mut Guard::Missing);
        lock.settle().await;
        assert_eq!(requests.get(), 3);
    }
}
