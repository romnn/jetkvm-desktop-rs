//! The two ways to a target, and which of them is in use.
//!
//! Straight to OS Services on the target is the fast way, and through the JetKVM the one that
//! always works.
//! One way carries the picture and all input at a time.
//! See [ADR 26](../../../adr/0026-one-way-to-the-target-is-in-use.md).

use std::time::Duration;

use tokio::sync::watch;

/// How long the JetKVM's picture waits at the start for the direct way, which then need not
/// replace it a moment later.
const PATIENCE: Duration = Duration::from_secs(2);

/// A way to the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// To OS Services on the target, beside its JetKVM.
    Direct,
    /// Through the JetKVM, or to OS Services on a target without one, which speaks the same
    /// protocol.
    JetKvm,
}

/// Which way the user wants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Preference {
    /// The direct way whenever it works.
    #[default]
    Automatic,
    /// The JetKVM, until the user changes it.
    JetKvm,
}

/// Something of each way.
#[derive(Debug, Clone, Copy, Default)]
pub struct ByWay<T> {
    pub direct: T,
    pub jetkvm: T,
}

impl<T> ByWay<T> {
    pub fn of(&self, way: Way) -> &T {
        match way {
            Way::Direct => &self.direct,
            Way::JetKvm => &self.jetkvm,
        }
    }

    pub fn of_mut(&mut self, way: Way) -> &mut T {
        match way {
            Way::Direct => &mut self.direct,
            Way::JetKvm => &mut self.jetkvm,
        }
    }
}

/// Keeps `in_use` at the way to use, of those that are `up`, until nobody can change them any
/// more.
pub async fn switch(
    mut up: watch::Receiver<ByWay<bool>>,
    mut preference: watch::Receiver<Preference>,
    in_use: &watch::Sender<Option<Way>>,
) {
    let patience = tokio::time::sleep(PATIENCE);
    tokio::pin!(patience);
    let mut patient = true;
    loop {
        let way = choose(
            *up.borrow_and_update(),
            *preference.borrow_and_update(),
            patient,
        );
        // The first way in use, whichever it is, ends the wait for the direct one.
        patient &= way.is_none();
        in_use.send_if_modified(|current| {
            let changed = *current != way;
            if changed {
                tracing::info!(from = ?current, to = ?way, "changing the way to the target");
                *current = way;
            }
            changed
        });
        let changed = tokio::select! {
            changed = up.changed() => changed,
            changed = preference.changed() => changed,
            () = &mut patience, if patient => {
                patient = false;
                Ok(())
            }
        };
        if changed.is_err() {
            return;
        }
    }
}

/// Returns the way to use, of those that are `up`: the direct one unless the user prefers the
/// JetKVM, which is held back while `patient`.
fn choose(up: ByWay<bool>, preference: Preference, patient: bool) -> Option<Way> {
    let automatic = preference == Preference::Automatic;
    if up.direct && automatic {
        Some(Way::Direct)
    } else if up.jetkvm && !(patient && automatic) {
        Some(Way::JetKvm)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    /// A way in use is always up, and the direct one is only used while the user leaves the
    /// choice to the app.
    #[gtest]
    fn the_way_in_use_is_up_and_wanted() {
        use Preference::{Automatic, JetKvm};
        let both = ByWay {
            direct: true,
            jetkvm: true,
        };
        let direct = ByWay {
            jetkvm: false,
            ..both
        };
        let jetkvm = ByWay {
            direct: false,
            ..both
        };
        let none = ByWay::default();
        for (up, preference, patient, way) in [
            (both, Automatic, false, Some(Way::Direct)),
            (direct, Automatic, false, Some(Way::Direct)),
            (jetkvm, Automatic, false, Some(Way::JetKvm)),
            (none, Automatic, false, None),
            (both, JetKvm, false, Some(Way::JetKvm)),
            (direct, JetKvm, false, None),
            // Only the JetKVM waits at the start, and not for a way the user does not want.
            (both, Automatic, true, Some(Way::Direct)),
            (jetkvm, Automatic, true, None),
            (jetkvm, JetKvm, true, Some(Way::JetKvm)),
        ] {
            expect_that!(
                choose(up, preference, patient),
                eq(way),
                "{up:?} {preference:?} {patient}"
            );
        }
    }
}
