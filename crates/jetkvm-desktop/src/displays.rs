//! The display that the user wants to see of a computer that the viewer is connected straight to.
//!
//! See [ADR 65](../../../adr/0065-the-viewer-chooses-the-display.md).

use jetkvm_desktop_client::display::{self, GuestDisplay};
use jetkvm_desktop_client::pairing::PublicKey;
use jetkvm_desktop_client::session::{CallError, Session};
use tokio::sync::watch;

use crate::pairing::{ChosenDisplay, Keyring};

/// A reconnect can overtake the settings writer, so each computer keeps its choice in memory.
#[derive(Clone, Default)]
pub struct Remembered {
    /// None until the file has been read or the user has chosen a display.
    wanted: watch::Sender<Option<Choice>>,
}

#[derive(Debug, Default, Clone)]
struct Choice {
    revision: u32,
    display: Option<ChosenDisplay>,
}

impl Remembered {
    pub fn load(keyring: Keyring, key: PublicKey) -> Self {
        let remembered = Self::default();
        let loading = remembered.clone();
        tokio::spawn(async move {
            let display = keyring.display_of(key).await.unwrap_or_else(|err| {
                tracing::warn!("cannot read the saved display: {err:#}");
                None
            });
            loading.restore(display);
        });
        remembered
    }

    pub fn session(&self) -> Displays {
        // Count the remembered choice as the first one in this session.
        let before = self
            .wanted
            .borrow()
            .as_ref()
            .map_or(0, |choice| choice.revision.saturating_sub(1));
        Displays {
            wanted: self.wanted.clone(),
            before,
            presented: 0,
        }
    }

    /// A choice made while the file was being read takes precedence.
    fn restore(&self, display: Option<ChosenDisplay>) {
        self.wanted.send_if_modified(|choice| {
            if choice.is_some() {
                return false;
            }
            *choice = Some(Choice {
                revision: u32::from(display.is_some()),
                display,
            });
            true
        });
    }
}

/// Only the window knows when the first picture of a choice has been presented.
#[derive(Debug)]
pub struct Displays {
    wanted: watch::Sender<Option<Choice>>,
    before: u32,
    presented: u32,
}

impl Default for Displays {
    fn default() -> Self {
        Self {
            wanted: watch::Sender::new(Some(Choice::default())),
            before: 0,
            presented: 0,
        }
    }
}

impl Displays {
    pub fn choose(&mut self, display: ChosenDisplay) {
        self.wanted.send_modify(|current| {
            let choice = current.get_or_insert_default();
            choice.revision += 1;
            choice.display = Some(display);
        });
    }

    /// Only the picture on screen counts, even when a newer one has already been decoded.
    pub fn presented(&mut self, choice: Option<u32>) {
        if let Some(wanted) = self.wanted.borrow().as_ref()
            && Some(wanted.revision - self.before) == choice
        {
            self.presented = wanted.revision;
        }
    }

    /// Older computers stop listening when they do not recognize the call.
    pub fn pending(&self) -> bool {
        !self.wanted.is_closed()
            && self
                .wanted
                .borrow()
                .as_ref()
                .is_none_or(|choice| choice.revision != self.presented)
    }

    pub fn missing(&self, offered: &[GuestDisplay]) -> Option<String> {
        let wanted = self.wanted.borrow();
        let wanted = wanted.as_ref()?.display.as_ref()?;
        let is_there = |display: &GuestDisplay| display.wanted || display.id == wanted.id;
        (!offered.is_empty() && !offered.iter().any(is_there)).then(|| wanted.name.clone())
    }

    pub fn requests(&self) -> Requests {
        Requests {
            wanted: self.wanted.subscribe(),
            before: self.before,
        }
    }
}

/// The latest choice for this session, starting with the one the viewer remembers.
pub struct Requests {
    wanted: watch::Receiver<Option<Choice>>,
    before: u32,
}

impl Requests {
    pub async fn follow(self, session: &Session) {
        if session.computer().is_none() {
            return;
        }
        let Self {
            wanted: mut requests,
            before,
        } = self;
        loop {
            let ready = requests
                .wait_for(Option::is_some)
                .await
                .map(|choice| choice.clone());
            let Ok(Some(Choice { revision, display })) = ready else {
                return;
            };
            let number = revision - before;
            let id = display.as_ref().map(|display| display.id.as_str());
            // A later choice need not wait for the previous call to time out.
            let changed = tokio::select! {
                changed = requests.changed() => changed,
                result = display::show(session, id, number) => match result {
                    Ok(false) | Err(CallError::SessionClosed) => return,
                    Ok(true) => requests.changed().await,
                    Err(err) => {
                        tracing::warn!(%err, "the computer did not take the choice of a display");
                        tokio::time::sleep(crate::connection::FIRST_RETRY).await;
                        continue;
                    }
                }
            };
            if changed.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use googletest::prelude::*;

    #[gtest]
    fn a_late_read_cannot_replace_a_new_choice() {
        let remembered = Remembered::default();
        let mut displays = remembered.session();
        let _requests = displays.requests();
        displays.presented(None);
        expect_that!(displays.pending(), eq(true));
        displays.choose(ChosenDisplay {
            id: "2".into(),
            name: "Second".into(),
        });
        remembered.restore(None);
        expect_that!(displays.pending(), eq(true));
        displays.presented(Some(1));
        expect_that!(displays.pending(), eq(false));

        // With no choice the mouse works as soon as the read finishes.
        let another = Remembered::default();
        let displays = another.session();
        let _requests = displays.requests();
        expect_that!(displays.pending(), eq(true));
        another.restore(None);
        expect_that!(displays.pending(), eq(false));
    }

    /// OS Services can recognize a monitor under a new ID.
    #[gtest]
    fn a_display_is_missing_once_the_computer_has_others_alone() {
        let offered = |id: &str, wanted| GuestDisplay {
            id: id.into(),
            wanted,
            ..GuestDisplay::default()
        };
        let mut displays = Displays::default();
        expect_that!(displays.missing(&[offered("1", false)]), none());
        displays.choose(ChosenDisplay {
            id: "2".into(),
            name: "Studio".into(),
        });
        for (offers, missing) in [
            (vec![], None),
            (vec![offered("1", false)], Some("Studio")),
            (vec![offered("1", false), offered("2", false)], None),
            (vec![offered("1", false), offered("3", true)], None),
        ] {
            expect_that!(displays.missing(&offers).as_deref(), eq(missing));
        }
    }
}
